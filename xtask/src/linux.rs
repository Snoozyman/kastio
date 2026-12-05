// SPDX-License-Identifier: MIT OR Apache-2.0

//! `cargo xtask linux`: the desktop app as a tarball, and as an AppImage
//! when `appimagetool` is given, in `dist/`.
//!
//! The bundle carries `kastio` and the libraries it links that a distribution
//! may not have in the same version, FFmpeg above all; the binary finds them
//! through its run path. Libraries that must match the running system stay
//! out: the C runtime, the sound server, VA-API and the graphics stack. The
//! release builds against a small FFmpeg of its own (`.github/ffmpeg.sh`,
//! found through `PKG_CONFIG_PATH`), so the bundle stays small.
//!
//! Needs `ldd` and `patchelf`. For the AppImage, set `KASTIO_APPIMAGETOOL`
//! to `appimagetool`, and optionally `KASTIO_APPIMAGE_RUNTIME` to the runtime
//! it embeds.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Result, cargo, root, run, version};

/// Libraries taken from the running system, by file-name prefix.
const SYSTEM: &[&str] = &[
    // The C runtime.
    "ld-linux",
    "libc.so",
    "libm.so",
    "libmvec.so",
    "libdl.so",
    "libpthread.so",
    "librt.so",
    "libgcc_s.so",
    "libstdc++.so",
    // Sound, which must talk to the running server.
    "libasound.so",
    "libpipewire-",
    "libpulse",
    // VA-API and the GPU drivers it loads.
    "libva.so",
    "libva-",
    "libdrm",
    // The display and graphics stack.
    "libX",
    "libxcb",
    "libwayland-",
    "libGL",
    "libEGL",
    "libvulkan",
    // Session services.
    "libdbus-",
    "libsystemd",
    "libudev",
    "libz.so",
];

pub fn linux() -> Result {
    if !cfg!(target_os = "linux") {
        return Err("cargo xtask linux runs on Linux".into());
    }
    cargo(&["build", "--release", "--locked", "-p", "kastio-desktop"])?;
    let version = version::current()?;
    let binary = target_dir().join("release/kastio");
    let name = format!("kastio-{version}-linux-x86_64");
    let dist = root().join("dist/linux");
    let bundle = dist.join(&name);
    if bundle.exists() {
        fs::remove_dir_all(&bundle)?;
    }
    let lib = bundle.join("lib");
    fs::create_dir_all(&lib)?;

    let kastio = bundle.join("kastio");
    copy_writable(&binary, &kastio)?;
    for (soname, path) in bundled_libraries(&binary)? {
        let to = lib.join(&soname);
        copy_writable(&path, &to)?;
        // The libraries find each other in their own folder.
        run(Command::new("patchelf")
            .args(["--set-rpath", "$ORIGIN"])
            .arg(&to))?;
    }
    run(Command::new("patchelf")
        .args(["--set-rpath", "$ORIGIN/lib"])
        .arg(&kastio))?;
    let apps = root().join("apps");
    fs::copy(apps.join("LICENSE"), bundle.join("LICENSE"))?;
    // The protocol and core libraries' licences, and the name and icon terms.
    for file in ["LICENSE-MIT", "LICENSE-APACHE", "TRADEMARKS.md"] {
        fs::copy(root().join(file), bundle.join(file))?;
    }
    fs::copy(
        apps.join("desktop/linux/kastio.desktop"),
        bundle.join("kastio.desktop"),
    )?;
    fs::copy(apps.join("assets/icon.svg"), bundle.join("kastio.svg"))?;

    let tarball = root().join(format!("dist/{name}.tar.gz"));
    run(Command::new("tar")
        .arg("-C")
        .arg(&dist)
        .arg("-czf")
        .arg(&tarball)
        .arg(&name))?;
    eprintln!("{}", tarball.display());

    if let Some(tool) = std::env::var_os("KASTIO_APPIMAGETOOL") {
        let image = root().join(format!("dist/Kastio-{version}-x86_64.AppImage"));
        appimage(&bundle, &dist.join("Kastio.AppDir"), &image, &tool)?;
        eprintln!("{}", image.display());
    }
    Ok(())
}

/// Lays the bundle out as an AppDir and packs it.
fn appimage(bundle: &Path, app_dir: &Path, image: &Path, tool: &std::ffi::OsStr) -> Result {
    if app_dir.exists() {
        fs::remove_dir_all(app_dir)?;
    }
    run(Command::new("cp").arg("-R").arg(bundle).arg(app_dir))?;
    // The AppImage runs `AppRun`; the run path resolves through the link.
    crate::symlink("kastio", &app_dir.join("AppRun"))?;
    crate::symlink("kastio.svg", &app_dir.join(".DirIcon"))?;
    let mut cmd = Command::new(tool);
    if let Some(runtime) = std::env::var_os("KASTIO_APPIMAGE_RUNTIME") {
        cmd.arg("--runtime-file").arg(runtime);
    }
    run(cmd
        .arg(app_dir)
        .arg(image)
        .env("ARCH", "x86_64")
        // appimagetool is itself an AppImage; this runs it without FUSE.
        .env("APPIMAGE_EXTRACT_AND_RUN", "1"))
}

/// The libraries `binary` loads, directly or through another, that the
/// bundle carries: soname to the file it resolves to.
fn bundled_libraries(binary: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut ldd = Command::new("ldd");
    // FFmpeg may sit outside the loader's path (the release's own build);
    // find it where the build did.
    let libdir = Command::new("pkg-config")
        .args(["--variable=libdir", "libavcodec"])
        .output()?;
    let libdir = String::from_utf8_lossy(&libdir.stdout).trim().to_owned();
    if !libdir.is_empty() {
        let path = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
        ldd.env("LD_LIBRARY_PATH", format!("{libdir}:{path}"));
    }
    let out = ldd.arg(binary).output()?;
    if !out.status.success() {
        return Err(format!("ldd {} failed", binary.display()).into());
    }
    let listing = String::from_utf8_lossy(&out.stdout);
    let mut found = BTreeMap::new();
    for (soname, path) in parse_ldd(&listing)? {
        if !is_system(&soname) {
            found.insert(soname, fs::canonicalize(path)?);
        }
    }
    Ok(found)
}

/// `soname => path` pairs from `ldd` output; an unresolved library is an
/// error, as the bundle would not start.
fn parse_ldd(listing: &str) -> Result<Vec<(String, PathBuf)>> {
    let mut libraries = Vec::new();
    for line in listing.lines() {
        let Some((soname, rest)) = line.trim().split_once(" => ") else {
            continue;
        };
        let path = rest.split(" (").next().unwrap_or_default().trim();
        if path == "not found" {
            return Err(format!("{soname} is not found").into());
        }
        // Some distributions list the loader by path (`/usr/lib64/ld-…`).
        let soname = soname.rsplit('/').next().unwrap_or(soname);
        if !path.is_empty() {
            libraries.push((soname.to_owned(), PathBuf::from(path)));
        }
    }
    Ok(libraries)
}

/// Copies `from` to `to` with owner write permission, for `patchelf`; an
/// error names the file.
fn copy_writable(from: &Path, to: &Path) -> Result {
    fs::copy(from, to).map_err(|e| format!("cannot copy {}: {e}", from.display()))?;
    // The bundle is built on Linux only; elsewhere this only has to compile.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(to)?.permissions();
        perms.set_mode(perms.mode() | 0o200);
        fs::set_permissions(to, perms)?;
    }
    Ok(())
}

fn is_system(soname: &str) -> bool {
    SYSTEM.iter().any(|prefix| soname.starts_with(prefix))
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root().join("target"), PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LDD: &str = "\
\tlinux-vdso.so.1 (0x00007ffd)
\tlibavcodec.so.62 => /opt/ffmpeg/lib/libavcodec.so.62 (0x00007f01)
\tlibx264.so.164 => /lib/x86_64-linux-gnu/libx264.so.164 (0x00007f02)
\tlibva.so.2 => /lib/x86_64-linux-gnu/libva.so.2 (0x00007f03)
\tlibc.so.6 => /lib/x86_64-linux-gnu/libc.so.6 (0x00007f04)
\t/lib64/ld-linux-x86-64.so.2 (0x00007f05)
";

    #[test]
    fn ldd_pairs_skip_lines_without_a_path() {
        let pairs = parse_ldd(LDD).unwrap_or_default();
        let names: Vec<&str> = pairs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "libavcodec.so.62",
                "libx264.so.164",
                "libva.so.2",
                "libc.so.6"
            ]
        );
        assert_eq!(
            pairs[0].1,
            PathBuf::from("/opt/ffmpeg/lib/libavcodec.so.62")
        );
    }

    #[test]
    fn a_loader_listed_by_path_is_named_by_its_file() {
        let arch = "\t/usr/lib64/ld-linux-x86-64.so.2 => /usr/lib/ld-linux-x86-64.so.2 (0x7f)\n";
        let pairs = parse_ldd(arch).unwrap_or_default();
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, "ld-linux-x86-64.so.2");
        assert!(is_system(&pairs[0].0));
    }

    #[test]
    fn a_missing_library_is_an_error() {
        assert!(parse_ldd("\tlibfoo.so.1 => not found\n").is_err());
    }

    #[test]
    fn ffmpeg_and_codecs_are_bundled_and_the_system_stays_out() {
        for bundled in ["libavcodec.so.62", "libswscale.so.9", "libx264.so.164"] {
            assert!(!is_system(bundled), "{bundled}");
        }
        for system in [
            "libc.so.6",
            "libva.so.2",
            "libva-drm.so.2",
            "libpipewire-0.3.so.0",
            "libasound.so.2",
            "libgcc_s.so.1",
            "ld-linux-x86-64.so.2",
        ] {
            assert!(is_system(system), "{system}");
        }
    }
}
