// SPDX-License-Identifier: MIT OR Apache-2.0

//! `cargo xtask windows`: the desktop app as a zip in `dist/`, unsigned.
//!
//! The zip holds a folder with `kastio.exe`, the FFmpeg DLLs it links and
//! the licences. FFmpeg comes from `FFMPEG_DIR`, the shared build the app
//! compiled against (BtbN's in CI); all its DLLs are taken, as that build
//! links its codecs in statically.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Result, cargo, root, run, version};

pub fn windows() -> Result {
    if !cfg!(windows) {
        return Err("cargo xtask windows runs on Windows".into());
    }
    let ffmpeg = std::env::var_os("FFMPEG_DIR")
        .map(PathBuf::from)
        .ok_or("set FFMPEG_DIR to a shared FFmpeg build")?;
    cargo(&["build", "--release", "--locked", "-p", "kastio-desktop"])?;
    let version = version::current()?;
    let name = format!("Kastio-{version}-windows-x86_64");
    let dist = root().join("dist/windows");
    let bundle = dist.join(&name);
    if bundle.exists() {
        fs::remove_dir_all(&bundle)?;
    }
    fs::create_dir_all(&bundle)?;

    let target =
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root().join("target"), PathBuf::from);
    copy(
        &target.join("release/kastio.exe"),
        &bundle.join("kastio.exe"),
    )?;
    let dlls = dlls(&ffmpeg.join("bin"))?;
    if dlls.is_empty() {
        return Err(format!("no DLLs in {}", ffmpeg.join("bin").display()).into());
    }
    for dll in dlls {
        let file = dll.file_name().ok_or("a DLL without a name")?;
        copy(&dll, &bundle.join(file))?;
    }
    copy(&root().join("apps/LICENSE"), &bundle.join("LICENSE.txt"))?;
    for (from, to) in [
        ("LICENSE-MIT", "LICENSE-MIT.txt"),
        ("LICENSE-APACHE", "LICENSE-APACHE.txt"),
        ("TRADEMARKS.md", "TRADEMARKS.md"),
    ] {
        copy(&root().join(from), &bundle.join(to))?;
    }
    // FFmpeg's own licence, where the build ships one.
    let ffmpeg_licence = ffmpeg.join("LICENSE.txt");
    if ffmpeg_licence.exists() {
        copy(&ffmpeg_licence, &bundle.join("FFMPEG-LICENSE.txt"))?;
    }

    let zip = root().join(format!("dist/{name}.zip"));
    if zip.exists() {
        fs::remove_file(&zip)?;
    }
    // PowerShell's archiver; the `tar` first on PATH may be GNU tar, which
    // cannot write zips.
    run(Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!(
            "Compress-Archive -Path '{}' -DestinationPath '{}'",
            bundle.display(),
            zip.display()
        )))?;
    eprintln!("{}", zip.display());
    Ok(())
}

/// The `.dll` files in `dir`, sorted.
fn dlls(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry?.path();
        if is_dll(&path) {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

fn is_dll(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
}

/// Copies `from` to `to`; an error names the file.
fn copy(from: &Path, to: &Path) -> Result {
    fs::copy(from, to).map_err(|e| format!("cannot copy {}: {e}", from.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dlls_are_found_by_extension_in_any_case() {
        assert!(is_dll(Path::new("avcodec-62.dll")));
        assert!(is_dll(Path::new("SWSCALE-9.DLL")));
        assert!(!is_dll(Path::new("ffmpeg.exe")));
        assert!(!is_dll(Path::new("avcodec.lib")));
    }
}
