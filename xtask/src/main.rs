// SPDX-License-Identifier: MIT OR Apache-2.0

//! `cargo xtask`: the single build entry point for the Kastio repository.

#![forbid(unsafe_code)]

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
  android   native libraries for all Android ABIs
  webos     WebAssembly module plus the .ipk
  header    regenerate crates/kastio-ffi/include/kastio.h with cbindgen
  vectors   regenerate golden vectors (requires an approved spec change)";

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
        Some("webos") => webos(),
        Some("header") => header(),
        Some("vectors") => vectors(),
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
        "--",
        "-D",
        "warnings",
    ])?;
    check_header()?;
    run(Command::new("cargo-deny")
        .args(["check", "licenses"])
        .current_dir(root()))
}

fn android() -> Result {
    let out = root().join("bindings/android/jniLibs");
    let mut cmd = Command::new("cargo");
    cmd.arg("ndk").args(["--platform", ANDROID_API]);
    for abi in ANDROID_ABIS {
        cmd.args(["-t", abi]);
    }
    cmd.arg("-o").arg(&out);
    cmd.args(["build", "--release", "--locked", "-p", "kastio-ffi"]);
    run(cmd.current_dir(root()))?;
    println!("native libraries in {}", out.display());
    println!("note: the AAR is built once bindings/android has its Gradle project");
    Ok(())
}

fn webos() -> Result {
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
    let wasm = root
        .join("target")
        .join(WASM_TARGET)
        .join("release/kastio_wasm.wasm");
    run(Command::new("wasm-bindgen")
        .args(["--target", "web", "--out-dir"])
        .arg(&pkg)
        .arg(&wasm))?;

    let module = pkg.join("kastio_wasm_bg.wasm");
    validate_for_chromium_87(&module)?;
    println!("{} validates for Chromium 87", module.display());

    let app = root.join("apps/webos-receiver");
    run(Command::new("npm")
        .args(["ci", "--no-audit", "--no-fund"])
        .current_dir(&app))?;
    run(Command::new("npm")
        .args(["run", "package"])
        .current_dir(&app))
}

fn header() -> Result {
    let path = header_path();
    generate_header(&path)?;
    println!("wrote {}", path.display());
    Ok(())
}

fn vectors() -> Result {
    Err(
        "no vector generator yet: it arrives in the protocol core phase, \
         and runs only after a spec change is approved"
            .into(),
    )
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

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}
