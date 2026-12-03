// SPDX-License-Identifier: MIT OR Apache-2.0

//! `cargo xtask macos`: `Kastio.app` and a `.dmg` in `dist/macos`, on a Mac.
//!
//! The app holds `kastio`, the `kastio-capture` helper and the FFmpeg
//! libraries `kastio` links from Homebrew, with every Homebrew path rewritten
//! to the bundle's `Frameworks` folder, so installing needs no Homebrew.
//! Everything is signed with the first "Apple Development" identity in the
//! keychain (`KASTIO_SIGN_IDENTITY` picks another, `-` signs ad hoc): a
//! stable signature keeps the Screen Recording permission across rebuilds.
//! There is no notarisation, so another Mac asks before the first open.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Result, cargo, root, run};

/// The bundle identifier, after the Android (`app.kastio.sender`) and webOS
/// (`app.kastio.receiver`) ids.
const BUNDLE_ID: &str = "app.kastio.desktop";
/// ScreenCaptureKit's system sound needs macOS 13; `build.rs` targets it too.
const MIN_MACOS: &str = "13.0";
const HELPER: &str = "kastio-capture";
const SIGN_VAR: &str = "KASTIO_SIGN_IDENTITY";
/// Library paths that are copied into the bundle.
const HOMEBREW: &str = "/opt/homebrew/";
/// Where the binaries find the copied libraries.
const FRAMEWORKS_REF: &str = "@executable_path/../Frameworks";

pub fn macos() -> Result {
    if !cfg!(target_os = "macos") {
        return Err("cargo xtask macos runs on a Mac".into());
    }
    cargo(&["build", "--release", "-p", "kastio-desktop"])?;
    let version = desktop_version()?;
    let release = target_dir().join("release");
    let dist = root().join("dist/macos");
    let app = dist.join("Kastio.app");
    if app.exists() {
        fs::remove_dir_all(&app)?;
    }
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    let frameworks = contents.join("Frameworks");
    let resources = contents.join("Resources");
    for dir in [&macos, &frameworks, &resources] {
        fs::create_dir_all(dir)?;
    }
    fs::write(contents.join("Info.plist"), info_plist(&version))?;
    fs::copy(
        root().join("apps/desktop/macos/Kastio.icns"),
        resources.join("Kastio.icns"),
    )?;
    let kastio = macos.join("kastio");
    copy_writable(&release.join("kastio"), &kastio)?;
    let helper = newest_helper(&release.join("build"))?;
    copy_writable(&helper, &macos.join(HELPER))?;

    let libraries = homebrew_closure(&kastio)?;
    eprintln!("bundling {} libraries", libraries.len());
    for (name, source) in &libraries {
        let copy = frameworks.join(name);
        copy_writable(source, &copy)?;
        quiet(
            Command::new("install_name_tool")
                .arg("-id")
                .arg(format!("@rpath/{name}"))
                .arg(&copy),
        )?;
        relink(&copy)?;
    }
    relink(&kastio)?;

    let identity = signing_identity()?;
    eprintln!("signing with {identity}");
    let mut signed: Vec<PathBuf> = libraries.keys().map(|n| frameworks.join(n)).collect();
    signed.extend([macos.join(HELPER), kastio, app.clone()]);
    for path in &signed {
        run(Command::new("codesign")
            .args(["--force", "--timestamp=none", "--sign", &identity])
            .arg(path))?;
    }
    run(Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&app))?;

    let dmg = dist.join(format!("Kastio-{version}.dmg"));
    make_dmg(&app, &dmg)?;
    eprintln!("{}\n{}", app.display(), dmg.display());
    Ok(())
}

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root().join("target"), PathBuf::from)
}

/// The `kastio-desktop` package version, from `cargo metadata`.
fn desktop_version() -> Result<String> {
    let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(root())
        .output()?;
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    meta["packages"]
        .as_array()
        .and_then(|packages| {
            packages
                .iter()
                .find(|p| p["name"] == "kastio-desktop")
                .and_then(|p| p["version"].as_str())
        })
        .map(str::to_owned)
        .ok_or_else(|| "no kastio-desktop version in cargo metadata".into())
}

fn info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleDisplayName</key>
	<string>Kastio</string>
	<key>CFBundleExecutable</key>
	<string>kastio</string>
	<key>CFBundleIconFile</key>
	<string>Kastio</string>
	<key>CFBundleIdentifier</key>
	<string>{BUNDLE_ID}</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>Kastio</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>{version}</string>
	<key>CFBundleVersion</key>
	<string>{version}</string>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.utilities</string>
	<key>LSMinimumSystemVersion</key>
	<string>{MIN_MACOS}</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSLocalNetworkUsageDescription</key>
	<string>Kastio finds TVs and phones on your network and streams to them.</string>
</dict>
</plist>
"#
    )
}

/// Copies a file, following links, and makes the copy writable for
/// `install_name_tool` (Homebrew's libraries are read-only).
fn copy_writable(from: &Path, to: &Path) -> Result {
    fs::copy(from, to).map_err(|e| format!("cannot copy {}: {e}", from.display()))?;
    let mut perms = fs::metadata(to)?.permissions();
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "the copy is ours, only the owner writes it"
    )]
    perms.set_readonly(false);
    fs::set_permissions(to, perms)?;
    Ok(())
}

/// The newest `kastio-capture` that `build.rs` left under `build/`.
fn newest_helper(build: &Path) -> Result<PathBuf> {
    let mut found = Vec::new();
    find_named(build, HELPER, 4, &mut found);
    found
        .into_iter()
        .filter_map(|p| Some((fs::metadata(&p).ok()?.modified().ok()?, p)))
        .max()
        .map(|(_, p)| p)
        .ok_or_else(|| format!("no {HELPER} under {}", build.display()).into())
}

fn find_named(dir: &Path, name: &str, depth: u32, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                find_named(&path, name, depth - 1, found);
            }
        } else if entry.file_name() == name {
            found.push(path);
        }
    }
}

/// The libraries a Mach-O file loads, from `otool -L` output.
fn linked_libraries(otool: &str) -> Vec<String> {
    otool
        .lines()
        .skip(1)
        .filter_map(|line| line.trim().split(" (").next())
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect()
}

fn otool(path: &Path) -> Result<Vec<String>> {
    let out = Command::new("otool").arg("-L").arg(path).output()?;
    if !out.status.success() {
        return Err(format!("otool -L {} failed", path.display()).into());
    }
    Ok(linked_libraries(&String::from_utf8_lossy(&out.stdout)))
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// Every Homebrew library `binary` needs, directly or through another, by
/// file name. One library can be reached by two paths (`opt` and `Cellar`).
fn homebrew_closure(binary: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut found = BTreeMap::new();
    let mut todo: Vec<String> = otool(binary)?;
    while let Some(lib) = todo.pop() {
        if !lib.starts_with(HOMEBREW) || found.contains_key(&file_name(&lib)) {
            continue;
        }
        let path = PathBuf::from(&lib);
        todo.extend(otool(&path)?);
        found.insert(file_name(&lib), path);
    }
    Ok(found)
}

/// Runs `cmd`, showing its output only if it fails: `install_name_tool`
/// warns on every file that its signature goes, which signing then fixes.
fn quiet(cmd: &mut Command) -> Result {
    let out = cmd
        .output()
        .map_err(|e| format!("cannot start {:?}: {e}", cmd.get_program()))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "{cmd:?} failed with {}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    )
    .into())
}

/// Points every Homebrew reference in `file` at the bundle's copies.
fn relink(file: &Path) -> Result {
    let mut cmd = Command::new("install_name_tool");
    let mut changed = false;
    for lib in otool(file)?.iter().filter(|l| l.starts_with(HOMEBREW)) {
        cmd.arg("-change")
            .arg(lib)
            .arg(format!("{FRAMEWORKS_REF}/{}", file_name(lib)));
        changed = true;
    }
    if changed {
        quiet(cmd.arg(file))?;
    }
    Ok(())
}

/// `$KASTIO_SIGN_IDENTITY`, else the first Apple Development identity by
/// its hash (two certificates can share a name), else ad hoc.
fn signing_identity() -> Result<String> {
    if let Ok(identity) = std::env::var(SIGN_VAR) {
        return Ok(identity);
    }
    let out = Command::new("security")
        .args(["find-identity", "-v", "-p", "codesigning"])
        .output()?;
    Ok(
        first_identity(&String::from_utf8_lossy(&out.stdout), "Apple Development").unwrap_or_else(
            || {
                eprintln!("no Apple Development identity; signing ad hoc");
                "-".into()
            },
        ),
    )
}

/// The hash of the first identity whose name starts with `kind`, from
/// `security find-identity` output (`  1) <hash> "<name>"`).
fn first_identity(listing: &str, kind: &str) -> Option<String> {
    listing.lines().find_map(|line| {
        let (_, rest) = line.trim().split_once(") ")?;
        let (hash, name) = rest.split_once(' ')?;
        name.trim_matches('"')
            .starts_with(kind)
            .then(|| hash.to_owned())
    })
}

/// A compressed disk image with the app and a link to /Applications.
fn make_dmg(app: &Path, dmg: &Path) -> Result {
    let stage = dmg.with_extension("staging");
    if stage.exists() {
        fs::remove_dir_all(&stage)?;
    }
    fs::create_dir_all(&stage)?;
    run(Command::new("ditto").arg(app).arg(stage.join("Kastio.app")))?;
    std::os::unix::fs::symlink("/Applications", stage.join("Applications"))?;
    if dmg.exists() {
        fs::remove_file(dmg)?;
    }
    let made = run(Command::new("hdiutil")
        .args([
            "create",
            "-volname",
            "Kastio",
            "-format",
            "UDZO",
            "-srcfolder",
        ])
        .arg(&stage)
        .arg(dmg));
    fs::remove_dir_all(&stage)?;
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_libraries_reads_otool_output() {
        let otool = "/x/kastio:\n\t/opt/homebrew/opt/ffmpeg/lib/libavutil.61.dylib (compatibility version 61.0.0, current version 61.19.100)\n\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)\n";
        assert_eq!(
            linked_libraries(otool),
            vec![
                "/opt/homebrew/opt/ffmpeg/lib/libavutil.61.dylib",
                "/usr/lib/libSystem.B.dylib"
            ]
        );
    }

    #[test]
    fn first_identity_takes_the_hash_of_the_first_match() {
        let listing = "  1) F9E3D27E \"Apple Development: someone (9W3N)\"\n  2) FBDBD9D4 \"Apple Development: someone (9W3N)\"\n     2 valid identities found\n";
        assert_eq!(
            first_identity(listing, "Apple Development"),
            Some("F9E3D27E".into())
        );
    }

    #[test]
    fn first_identity_is_none_without_a_match() {
        assert_eq!(
            first_identity("     0 valid identities found\n", "Apple Development"),
            None
        );
    }

    #[test]
    fn info_plist_names_the_executable_and_version() {
        let plist = info_plist("1.2.3");
        assert!(plist.contains("<string>kastio</string>"));
        assert!(plist.contains("<string>1.2.3</string>"));
        assert!(plist.contains(BUNDLE_ID));
    }
}
