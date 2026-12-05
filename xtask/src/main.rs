// SPDX-License-Identifier: MIT OR Apache-2.0

//! `cargo xtask`: the single build entry point for the Kastio repository.

#![forbid(unsafe_code)]

mod ios;
mod linux;
mod macos;
mod version;
mod webos_repo;
mod windows;

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{env, fs};

use wasmparser::{Validator, WasmFeatures};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const USAGE: &str = "\
usage: cargo xtask <task>

tasks:
  check     fmt, clippy and tests for the whole workspace, header and licence checks
  android   native libraries for all Android ABIs, the AAR and the debug APK
  android-release
            as android, plus the signed foss release APK in dist/ (KASTIO_KEYSTORE…)
  webos     WebAssembly module plus the .ipk
  tizen     WebAssembly module plus the unsigned Samsung .wgt in dist/
  webos-native  native receiver for webOS TVs plus its .ipk (needs the webOS toolchain)
  webos-repo <base-url> [--source-url URL] [--allow-http]
            both receivers plus a Homebrew Channel repository in dist/webos-repo,
            for hosting at <base-url>
  macos     Kastio.app and a .dmg in dist/macos (on a Mac with Homebrew FFmpeg)
  linux     the desktop app with its FFmpeg as a tarball in dist/, and an AppImage
            with KASTIO_APPIMAGETOOL set (needs patchelf)
  ios       the iPad receiver (.ipa) in dist/ios, with xtool on Linux or a Mac
  windows   the desktop app with its FFmpeg DLLs as a zip in dist/ (on Windows,
            with FFMPEG_DIR set)
  version [<x.y.z> | --check <tag>]
            print, check or set the one version every app carries
  header    regenerate crates/kastio-ffi/include/kastio.h with cbindgen
  vectors   regenerate golden vectors (requires an approved spec change)
  valgrind  run the C smoke test under valgrind";

/// Android ABIs the native library is built for.
const ANDROID_ABIS: [&str; 3] = ["arm64-v8a", "armeabi-v7a", "x86_64"];

/// Minimum Android API level (Android 10).
const ANDROID_API: &str = "29";

const WASM_TARGET: &str = "wasm32-unknown-unknown";

fn main() -> ExitCode {
    let task = env::args().nth(1);
    let result = match task.as_deref() {
        Some("check") => check(),
        Some("android") => android(),
        Some("android-release") => android_release(),
        Some("webos") => webos(),
        Some("tizen") => tizen(),
        Some("version") => version::version(&env::args().skip(2).collect::<Vec<_>>()),
        Some("webos-native") => webos_native(),
        Some("webos-repo") => webos_repo_task(&env::args().skip(2).collect::<Vec<_>>()),
        Some("macos") => macos::macos(),
        Some("linux") => linux::linux(),
        Some("ios") => ios::ios(),
        Some("windows") => windows::windows(),
        Some("header") => header(),
        Some("vectors") => vectors(),
        // A "possible" leak is std's main-thread handle, kept for the
        // process's life behind an offset pointer; real leaks are definite.
        Some("valgrind") => c_smoke(&[
            "valgrind",
            "--error-exitcode=9",
            "--leak-check=full",
            "--errors-for-leak-kinds=definite,indirect",
        ]),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

fn check() -> Result {
    cargo(&["fmt", "--all", "--check"])?;
    cargo(&[
        "clippy",
        "--workspace",
        "--all-targets",
        "--locked",
        "--",
        "-D",
        "warnings",
    ])?;
    cargo(&["test", "--workspace", "--locked"])?;
    // The core and its WebAssembly build must also compile for the browser.
    cargo(&[
        "clippy",
        "--locked",
        "--target",
        WASM_TARGET,
        "-p",
        "kastio-proto",
        "-p",
        "kastio-wasm",
        "-p",
        "kastio-media",
        "--",
        "-D",
        "warnings",
    ])?;
    check_header()?;
    c_smoke(&[])?;
    run(Command::new("cargo-deny")
        .args(["check", "licenses"])
        .current_dir(root()))
}

fn android() -> Result {
    let bindings = root().join("bindings/android");
    let out = bindings.join("jniLibs");
    // Start clean so a library from an older layout cannot be packaged.
    if out.exists() {
        fs::remove_dir_all(&out)?;
    }
    let mut cmd = Command::new("cargo");
    cmd.arg("ndk").args(["--platform", ANDROID_API]);
    for abi in ANDROID_ABIS {
        cmd.args(["-t", abi]);
    }
    cmd.arg("-o").arg(&out);
    cmd.args(["build", "--release", "--locked", "-p", "kastio-jni"]);
    run(cmd.current_dir(root()))?;
    keep_only_jni_library(&out)?;
    gradle(
        &bindings,
        &[":kastio:testDebugUnitTest", ":kastio:assembleRelease"],
    )?;
    let app = root().join("apps/android-sender");
    gradle(
        &app,
        &[
            ":app:testPlayDebugUnitTest",
            ":app:testFossDebugUnitTest",
            ":app:lintPlayDebug",
            ":app:lintFossDebug",
            ":app:assemblePlayDebug",
            ":app:assembleFossDebug",
        ],
    )?;
    let foss_deps = gradle_output(
        &app,
        &[
            ":app:dependencies",
            "--configuration",
            "fossReleaseRuntimeClasspath",
        ],
    )?;
    if let Some(line) = billing_dependency(&foss_deps) {
        return Err(format!("the foss build depends on Play Billing: {line}").into());
    }
    println!(
        "AAR in {}",
        bindings.join("kastio/build/outputs/aar").display()
    );
    println!(
        "debug APKs in {}",
        app.join("app/build/outputs/apk").display()
    );
    Ok(())
}

/// Builds everything `android` does, then the signed `foss` release APK into
/// `dist/Kastio-<version>-android.apk`. The signing key comes from
/// `KASTIO_KEYSTORE` (a path), `KASTIO_KEYSTORE_PASSWORD`, `KASTIO_KEY_ALIAS`
/// and optionally `KASTIO_KEY_PASSWORD`.
fn android_release() -> Result {
    if env::var_os("KASTIO_KEYSTORE").is_none() {
        return Err("set KASTIO_KEYSTORE and its passwords to sign the release APK".into());
    }
    android()?;
    let app = root().join("apps/android-sender");
    gradle(&app, &[":app:assembleFossRelease"])?;
    let built = app.join("app/build/outputs/apk/foss/release/app-foss-release.apk");
    if !built.exists() {
        return Err(format!("no signed APK at {}", built.display()).into());
    }
    let dist = root().join("dist");
    fs::create_dir_all(&dist)?;
    let out = dist.join(format!("Kastio-{}-android.apk", version::current()?));
    fs::copy(&built, &out)?;
    println!("{}", out.display());
    Ok(())
}

/// The first line of a Gradle dependency report that names the Play Billing
/// library, which must never reach the `foss` flavour.
fn billing_dependency(report: &str) -> Option<&str> {
    report
        .lines()
        .find(|line| line.contains("com.android.billingclient"))
        .map(str::trim)
}

/// Cargo also builds kastio-ffi's own cdylib as a dependency, and cargo-ndk
/// copies every shared library; only `libkastio.so` belongs in the AAR.
fn keep_only_jni_library(jni_libs: &Path) -> Result {
    for abi in fs::read_dir(jni_libs)? {
        for file in fs::read_dir(abi?.path())? {
            let path = file?.path();
            if path.file_name().is_some_and(|n| n != "libkastio.so") {
                fs::remove_file(path)?;
            }
        }
    }
    Ok(())
}

/// Runs the Gradle wrapper of the build in `dir`.
fn gradle(dir: &Path, tasks: &[&str]) -> Result {
    let wrapper = if cfg!(windows) {
        "gradlew.bat"
    } else {
        "gradlew"
    };
    run(Command::new(dir.join(wrapper))
        .args(["--no-daemon", "--console=plain"])
        .args(tasks)
        .current_dir(dir))
}

/// Runs the Gradle wrapper in `dir` and returns what it printed.
fn gradle_output(dir: &Path, tasks: &[&str]) -> Result<String> {
    let wrapper = if cfg!(windows) {
        "gradlew.bat"
    } else {
        "gradlew"
    };
    let output = Command::new(dir.join(wrapper))
        .args(["--no-daemon", "--console=plain", "-q"])
        .args(tasks)
        .current_dir(dir)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "gradle {} failed: {}",
            tasks.join(" "),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// What Homebrew Channel shows for each receiver.
const WEB_DESCRIPTION: &str = "Kastio receiver for LG webOS TVs (webOS 22 and later): shows the screen and sound cast from the Kastio Android app. Runs in the TV's browser engine on every supported TV, about one second behind the phone. Install the native receiver too for much lower latency; the phone picks it when present.";
const NATIVE_DESCRIPTION: &str = "Low-latency Kastio receiver for LG webOS TVs (webOS 22 and later): plays casts from the Kastio Android app through the TV's own hardware decoder, about a tenth of a second behind the phone. The phone uses it when it is installed and falls back to the web receiver otherwise.";

/// Builds both receivers and writes a Homebrew Channel repository for
/// `args[0]` into `dist/webos-repo`.
fn webos_repo_task(args: &[String]) -> Result {
    let mut base = None;
    let mut source_url = None;
    let mut allow_http = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--source-url" => {
                source_url = Some(it.next().ok_or("--source-url needs a URL")?.clone())
            }
            "--allow-http" => allow_http = true,
            other if base.is_none() && !other.starts_with("--") => base = Some(other.to_owned()),
            other => return Err(format!("unexpected argument {other}").into()),
        }
    }
    let base = webos_repo::base_url(
        base.as_deref()
            .ok_or("usage: cargo xtask webos-repo <base-url>")?,
        allow_http,
    )?;

    webos()?;
    webos_native()?;

    let root = root();
    let out = root.join("dist/webos-repo");
    if out.exists() {
        fs::remove_dir_all(&out)?;
    }
    fs::create_dir_all(&out)?;
    let receivers = [
        (
            "apps/webos-receiver/static",
            "all",
            "Kastio receiver",
            WEB_DESCRIPTION,
        ),
        (
            "apps/webos-native-receiver/package",
            "arm",
            "Kastio receiver (native)",
            NATIVE_DESCRIPTION,
        ),
    ];
    let mut apps = Vec::new();
    for (dir, arch, title, description) in receivers {
        let info: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join(dir).join("appinfo.json"))?)?;
        let field = |key: &str| -> Result<String> {
            Ok(info[key]
                .as_str()
                .ok_or(format!("{dir}/appinfo.json lacks {key}"))?
                .to_owned())
        };
        let (id, version) = (field("id")?, field("version")?);
        let ipk_file = format!("{id}_{version}_{arch}.ipk");
        let ipk = fs::read(root.join("dist").join(&ipk_file))?;
        fs::write(out.join(&ipk_file), &ipk)?;
        let icon_file = format!("{id}.png");
        fs::copy(root.join(dir).join("largeIcon.png"), out.join(&icon_file))?;
        apps.push(webos_repo::App {
            kind: field("type")?,
            id,
            version,
            title: title.into(),
            description: description.into(),
            ipk_size: u64::try_from(ipk.len())?,
            ipk_sha256: webos_repo::sha256_hex(&ipk),
            ipk_file,
            icon_file,
        });
    }
    for app in &apps {
        let manifest = webos_repo::manifest(app, &base, source_url.as_deref());
        fs::write(
            out.join(webos_repo::manifest_file(app)),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
    }
    let repository = webos_repo::repository(&apps, &base, source_url.as_deref());
    fs::write(
        out.join("apps.json"),
        serde_json::to_vec_pretty(&repository)?,
    )?;
    println!(
        "repository in {}; upload its files to {base} and add {base}apps.json in Homebrew Channel",
        out.display()
    );
    Ok(())
}

/// Builds the WebAssembly core, checks it end to end and builds the web
/// receiver's dependencies, returning the receiver's directory.
fn web_receiver() -> Result<PathBuf> {
    let root = root();
    cargo(&[
        "build",
        "--release",
        "--locked",
        "--target",
        WASM_TARGET,
        "-p",
        "kastio-wasm",
    ])?;

    let pkg = root.join("bindings/web/pkg");
    // Start clean so a stale module can never pass validation.
    if pkg.exists() {
        fs::remove_dir_all(&pkg)?;
    }
    let release = root.join("target").join(WASM_TARGET).join("release");
    let built = fs::read(release.join("kastio_wasm.wasm"))?;
    let stripped_dir = release.join("chromium87");
    fs::create_dir_all(&stripped_dir)?;
    let wasm = stripped_dir.join("kastio_wasm.wasm");
    fs::write(&wasm, strip_target_features(&built)?)?;
    run(Command::new("wasm-bindgen")
        .args(["--target", "web", "--out-dir"])
        .arg(&pkg)
        .arg(&wasm))?;

    let module = pkg.join("kastio_wasm_bg.wasm");
    validate_for_chromium_87(&module)?;
    println!("{} validates for Chromium 87", module.display());
    // This stub types the module's raw exports. Nothing imports them from
    // TypeScript, and it would shadow the bundler's `*.wasm` byte import.
    fs::remove_file(pkg.join("kastio_wasm_bg.wasm.d.ts"))?;

    // The sink, driven from Node.js, against the real test source.
    cargo(&["build", "--release", "--locked", "-p", "kastio-test-source"])?;
    run(Command::new("node")
        .args(["--test", "bindings/web/test/e2e.test.mjs"])
        .current_dir(&root))?;

    let app = root.join("apps/webos-receiver");
    run(Command::new("npm")
        .args(["ci", "--no-audit", "--no-fund"])
        .current_dir(&app))?;
    run(Command::new("npm").args(["test"]).current_dir(&app))?;
    Ok(app)
}

/// Builds the web receiver and packages it for webOS.
fn webos() -> Result {
    let app = web_receiver()?;
    run(Command::new("npm")
        .args(["run", "package"])
        .current_dir(&app))
}

/// Builds the web receiver and packages it, unsigned, for Samsung Tizen.
fn tizen() -> Result {
    let app = web_receiver()?;
    run(Command::new("npm")
        .args(["run", "package:tizen"])
        .current_dir(&app))
}

/// Rust target of the TVs' 32-bit ARM soft-float userland.
const WEBOS_TARGET: &str = "armv7-unknown-linux-gnueabi";

/// Builds the native receiver and packages it.
///
/// Needs the webOS Homebrew toolchain (buildroot-nc4,
/// arm-webos-linux-gnueabi) in `KASTIO_WEBOS_TOOLCHAIN`, and the TV's own
/// glibc in `KASTIO_WEBOS_SYSROOT_LIB`: the toolchain's glibc 2.12 is older
/// than Rust's standard library needs (2.17), while webOS 22 ships 2.31. See
/// apps/webos-native-receiver/README.md.
fn webos_native() -> Result {
    let root = root();
    let cache = env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(".cache/kastio");
    let toolchain = env::var_os("KASTIO_WEBOS_TOOLCHAIN").map_or_else(
        || cache.join("webos-toolchain/arm-webos-linux-gnueabi_sdk-buildroot"),
        PathBuf::from,
    );
    let libs = env::var_os("KASTIO_WEBOS_SYSROOT_LIB")
        .map_or_else(|| cache.join("webos-sysroot/lib"), PathBuf::from);
    let gcc = toolchain.join("bin/arm-webos-linux-gnueabi-gcc");
    if !gcc.exists() {
        return Err(format!("webOS toolchain not found at {}", toolchain.display()).into());
    }
    if !libs.join("libc.so").exists() {
        return Err(format!("TV glibc link folder not found at {}", libs.display()).into());
    }
    let flags = format!(
        "-C link-arg=-L{0} -C link-arg=-Wl,-rpath-link,{0}",
        libs.display()
    );
    run(
        Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args([
                "build",
                "--release",
                "--locked",
                "--target",
                WEBOS_TARGET,
                "-p",
                "kastio-webos-native-receiver",
            ])
            .env("CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABI_LINKER", &gcc)
            .env("CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABI_RUSTFLAGS", flags)
            .current_dir(&root),
    )?;

    let app = root.join("target/webos-native/app");
    if app.exists() {
        fs::remove_dir_all(&app)?;
    }
    fs::create_dir_all(app.join("bin"))?;
    for entry in fs::read_dir(root.join("apps/webos-native-receiver/package"))? {
        let path = entry?.path();
        if let Some(name) = path.file_name() {
            fs::copy(&path, app.join(name))?;
        }
    }
    let binary = root
        .join("target")
        .join(WEBOS_TARGET)
        .join("release/kastio-receiver");
    fs::copy(binary, app.join("bin/kastio-receiver"))?;
    // ares-package comes with the web receiver's npm dev dependencies.
    let web = root.join("apps/webos-receiver");
    if !web.join("node_modules").exists() {
        run(Command::new("npm")
            .args(["ci", "--no-audit", "--no-fund"])
            .current_dir(&web))?;
    }
    run(Command::new("npx")
        .args(["ares-package"])
        .arg(&app)
        .arg("--outdir")
        .arg(root.join("dist"))
        .current_dir(&web))
}

fn header() -> Result {
    let path = header_path();
    generate_header(&path)?;
    println!("wrote {}", path.display());
    Ok(())
}

fn vectors() -> Result {
    let out = root().join("spec/vectors/vectors.json");
    run(
        Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(["run", "--quiet", "--locked", "-p", "kastio-vectors", "--"])
            .arg(&out)
            .current_dir(root()),
    )?;
    println!(
        "wrote {}; commit it together with the approved spec change",
        out.display()
    );
    Ok(())
}

/// Builds the C smoke test against `kastio.h` and the debug library with
/// AddressSanitizer and UBSan, and runs it. With `wrapper` (for example
/// `valgrind`) it builds without sanitizers and runs under the wrapper.
fn c_smoke(wrapper: &[&str]) -> Result {
    let root = root();
    cargo(&["build", "--locked", "-p", "kastio-ffi"])?;
    let lib_dir = root.join("target/debug");
    let exe = root.join("target/kastio-smoke");
    let mut cc = Command::new(env::var("CC").unwrap_or_else(|_| "cc".into()));
    cc.args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-g"]);
    if wrapper.is_empty() {
        cc.arg("-fsanitize=address,undefined");
    }
    cc.arg("-I")
        .arg(root.join("crates/kastio-ffi/include"))
        .arg(root.join("crates/kastio-ffi/tests/c/smoke.c"))
        .arg("-L")
        .arg(&lib_dir)
        .args(["-lkastio_ffi", "-lpthread"])
        .arg(format!("-Wl,-rpath,{}", lib_dir.display()))
        .arg("-o")
        .arg(&exe);
    run(&mut cc)?;
    match wrapper.split_first() {
        Some((program, args)) => run(Command::new(program).args(args).arg(&exe)),
        None => run(Command::new(&exe).env("ASAN_OPTIONS", "detect_leaks=1")),
    }
}

/// Fails if the checked-in `kastio.h` differs from what cbindgen generates.
fn check_header() -> Result {
    let fresh = root().join("target/kastio.h");
    generate_header(&fresh)?;
    let checked_in = header_path();
    let expected = fs::read(&fresh)?;
    let actual = fs::read(&checked_in).map_err(|e| format!("{}: {e}", checked_in.display()))?;
    if expected != actual {
        return Err(format!(
            "{} is out of date; run `cargo xtask header`",
            checked_in.display()
        )
        .into());
    }
    Ok(())
}

fn generate_header(out: &Path) -> Result {
    let ffi = root().join("crates/kastio-ffi");
    run(Command::new("cbindgen")
        .arg("--config")
        .arg(ffi.join("cbindgen.toml"))
        .arg("--output")
        .arg(out)
        .arg(&ffi))
}

/// Rejects WebAssembly that uses features Chromium 87 (webOS TV 22) lacks,
/// such as reference types, SIMD or overlong `call_indirect` encodings.
fn validate_for_chromium_87(path: &Path) -> Result {
    let bytes = fs::read(path)?;
    let features = WasmFeatures::MUTABLE_GLOBAL
        | WasmFeatures::SATURATING_FLOAT_TO_INT
        | WasmFeatures::SIGN_EXTENSION
        | WasmFeatures::MULTI_VALUE
        | WasmFeatures::BULK_MEMORY
        | WasmFeatures::FLOATS;
    Validator::new_with_features(features)
        .validate_all(&bytes)
        .map_err(|e| format!("{} will not load on Chromium 87: {e}", path.display()))?;
    Ok(())
}

/// Removes the `target_features` custom section from a WebAssembly module.
///
/// The precompiled standard library is built with reference types, and the
/// linker records that in `target_features` even when our own code is built
/// for the MVP baseline. wasm-bindgen reads the section and would then emit
/// an externref table that Chromium 87 cannot load. Removing the section makes
/// it use its plain-heap mode; [`validate_for_chromium_87`] afterwards proves
/// that no instruction from a missing feature remains.
fn strip_target_features(module: &[u8]) -> Result<Vec<u8>> {
    const PREAMBLE: usize = 8;
    const CUSTOM: u8 = 0;
    let malformed = || "malformed WebAssembly module";
    let preamble = module.get(..PREAMBLE).ok_or_else(malformed)?;
    let mut out = preamble.to_vec();
    let mut pos = PREAMBLE;
    while pos < module.len() {
        let start = pos;
        let id = *module.get(pos).ok_or_else(malformed)?;
        let (size, body) = read_leb_u32(module, pos + 1).ok_or_else(malformed)?;
        let end = body.checked_add(size as usize).ok_or_else(malformed)?;
        let section = module.get(start..end).ok_or_else(malformed)?;
        let is_target_features = id == CUSTOM
            && read_leb_u32(module, body)
                .and_then(|(len, name)| module.get(name..name + len as usize))
                == Some(b"target_features".as_slice());
        if !is_target_features {
            out.extend_from_slice(section);
        }
        pos = end;
    }
    Ok(out)
}

/// Reads an unsigned LEB128 `u32` at `pos`, returning it and the next offset.
fn read_leb_u32(bytes: &[u8], mut pos: usize) -> Option<(u32, usize)> {
    let mut value: u32 = 0;
    for shift in (0..35).step_by(7) {
        let byte = *bytes.get(pos)?;
        pos += 1;
        value |= u32::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some((value, pos));
        }
    }
    None
}

fn header_path() -> PathBuf {
    root().join("crates/kastio-ffi/include/kastio.h")
}

fn cargo(args: &[&str]) -> Result {
    run(
        Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(args)
            .current_dir(root()),
    )
}

fn run(cmd: &mut Command) -> Result {
    eprintln!("$ {cmd:?}");
    let status = cmd
        .status()
        .map_err(|e| format!("cannot start {:?}: {e}", cmd.get_program()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{:?} failed with {status}", cmd.get_program()).into())
    }
}

/// A symbolic link at `link` to `target`. The AppImage and the `.dmg` need
/// them, and both are built on Unix only.
fn symlink(target: &str, link: &Path) -> Result {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(())
    }
    #[cfg(not(unix))]
    Err(format!(
        "cannot link {} to {target}: needs a Unix host",
        link.display()
    )
    .into())
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREAMBLE: &[u8] = b"\0asm\x01\0\0\0";

    fn custom_section(name: &str, payload: &[u8]) -> Vec<u8> {
        let mut body = vec![u8::try_from(name.len()).unwrap()];
        body.extend_from_slice(name.as_bytes());
        body.extend_from_slice(payload);
        let mut section = vec![0, u8::try_from(body.len()).unwrap()];
        section.extend(body);
        section
    }

    fn module(sections: &[Vec<u8>]) -> Vec<u8> {
        let mut m = PREAMBLE.to_vec();
        sections.iter().for_each(|s| m.extend_from_slice(s));
        m
    }

    #[test]
    fn strip_should_remove_only_target_features() {
        let keep = custom_section("producers", b"x");
        let input = module(&[custom_section("target_features", b"+abc"), keep.clone()]);
        assert_eq!(strip_target_features(&input).unwrap(), module(&[keep]));
    }

    #[test]
    fn strip_should_keep_module_without_target_features() {
        let input = module(&[custom_section("name", b"n")]);
        assert_eq!(strip_target_features(&input).unwrap(), input);
    }

    #[test]
    fn strip_should_reject_truncated_section() {
        let mut input = module(&[custom_section("name", b"abc")]);
        input.pop();
        assert!(strip_target_features(&input).is_err());
    }

    #[test]
    fn strip_should_reject_missing_preamble() {
        assert!(strip_target_features(b"\0asm").is_err());
    }

    #[test]
    fn leb_should_decode_multi_byte_value() {
        assert_eq!(read_leb_u32(&[0xe5, 0x8e, 0x26], 0), Some((624_485, 3)));
    }

    #[test]
    fn leb_should_reject_unterminated_value() {
        assert_eq!(read_leb_u32(&[0x80, 0x80], 0), None);
    }

    #[test]
    fn billing_dependency_should_find_billing_line() {
        let report = "+--- androidx.core:core-ktx:1.19.1\n|    +--- com.android.billingclient:billing:9.1.0\n";
        assert_eq!(
            billing_dependency(report),
            Some("|    +--- com.android.billingclient:billing:9.1.0")
        );
    }

    #[test]
    fn billing_dependency_should_accept_report_without_billing() {
        assert_eq!(
            billing_dependency("+--- androidx.core:core-ktx:1.19.1\n"),
            None
        );
    }
}
