// SPDX-License-Identifier: MIT OR Apache-2.0

//! `cargo xtask version`: one version for every app Kastio ships.
//!
//! The desktop app, the Android app, both webOS receivers, the Samsung
//! receiver and the iPad receiver carry the same `major.minor.patch`. The libraries under `crates/`
//! are not shipped on their own and keep the workspace version.

use std::fs;
use std::process::Command;

use crate::{Result, root, run};

/// A file holding the version, and how to read and write it there.
struct Field {
    path: &'static str,
    kind: Kind,
}

#[derive(Clone, Copy)]
enum Kind {
    /// `version = "…"` in a Cargo manifest's `[package]`.
    Cargo,
    /// The first `"version": "…"` in a JSON manifest.
    Json,
    /// `versionName = "…"` and `versionCode = …` in a Gradle script.
    Gradle,
    /// `CFBundleShortVersionString` and `CFBundleVersion` (the build number,
    /// as Android's `versionCode`) in an Info.plist.
    Plist,
}

const FIELDS: [Field; 6] = [
    Field {
        path: "apps/desktop/Cargo.toml",
        kind: Kind::Cargo,
    },
    Field {
        path: "apps/webos-native-receiver/Cargo.toml",
        kind: Kind::Cargo,
    },
    Field {
        path: "apps/webos-native-receiver/package/appinfo.json",
        kind: Kind::Json,
    },
    Field {
        path: "apps/webos-receiver/static/appinfo.json",
        kind: Kind::Json,
    },
    Field {
        path: "apps/android-sender/app/build.gradle.kts",
        kind: Kind::Gradle,
    },
    Field {
        path: "apps/ios-receiver/Info.plist",
        kind: Kind::Plist,
    },
];

/// The web receiver's `package.json` and lock file, set through npm.
const NPM_PACKAGE: &str = "apps/webos-receiver";

/// `cargo xtask version`: prints the version, or with `--check <tag>` fails
/// unless every app carries the tag's version, or with `<x.y.z>` sets it.
pub fn version(args: &[String]) -> Result {
    match args {
        [] => {
            println!("{}", current()?);
            Ok(())
        }
        [flag, tag] if flag == "--check" => {
            let wanted = tag.strip_prefix('v').unwrap_or(tag);
            let have = current()?;
            if have == wanted {
                Ok(())
            } else {
                Err(format!("tag {tag} does not match the apps' version {have}").into())
            }
        }
        [new] => set(new),
        _ => Err("usage: cargo xtask version [<x.y.z> | --check <tag>]".into()),
    }
}

/// The apps' version; an error if any two disagree.
pub fn current() -> Result<String> {
    let root = root();
    let mut found: Vec<(String, &str)> = Vec::new();
    for field in &FIELDS {
        let text = fs::read_to_string(root.join(field.path))?;
        let version = read(&text, field.kind).ok_or(format!("no version in {}", field.path))?;
        found.push((version, field.path));
    }
    let package = fs::read_to_string(root.join(NPM_PACKAGE).join("package.json"))?;
    let package_version =
        read(&package, Kind::Json).ok_or(format!("no version in {NPM_PACKAGE}/package.json"))?;
    found.push((package_version, "apps/webos-receiver/package.json"));
    let first = found[0].0.clone();
    if let Some((other, path)) = found.iter().find(|(v, _)| *v != first) {
        return Err(format!(
            "{path} says {other}, {} says {first}; run cargo xtask version <x.y.z>",
            FIELDS[0].path
        )
        .into());
    }
    Ok(first)
}

fn set(new: &str) -> Result {
    let code = version_code(new).ok_or(format!(
        "{new} is not major.minor.patch with minor and patch under 100"
    ))?;
    let root = root();
    for field in &FIELDS {
        let path = root.join(field.path);
        let text = fs::read_to_string(&path)?;
        let updated =
            write(&text, field.kind, new, code).ok_or(format!("no version in {}", field.path))?;
        fs::write(&path, updated)?;
    }
    run(Command::new("npm")
        .args([
            "version",
            new,
            "--no-git-tag-version",
            "--allow-same-version",
        ])
        .current_dir(root.join(NPM_PACKAGE)))?;
    // The lock file records the workspace members' versions.
    crate::cargo(&["update", "--workspace", "--offline"])?;
    println!("every app is now {new} (Android versionCode {code})");
    Ok(())
}

/// Android's `versionCode`, which must grow with every release:
/// `major * 10000 + minor * 100 + patch`.
fn version_code(version: &str) -> Option<u32> {
    let mut parts = version.split('.').map(|p| {
        p.parse::<u32>()
            .ok()
            .filter(|_| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    });
    let (major, minor, patch) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() || minor >= 100 || patch >= 100 {
        return None;
    }
    major.checked_mul(10_000)?.checked_add(minor * 100 + patch)
}

/// The quoted value after `key` on the first line that starts with it.
fn quoted_after<'a>(text: &'a str, key: &str) -> Option<(usize, &'a str)> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix(key) {
            let open = rest.find('"')?;
            let value = &rest[open + 1..];
            let close = value.find('"')?;
            let start = offset + (line.len() - trimmed.len()) + key.len() + open + 1;
            return Some((start, &value[..close]));
        }
        offset += line.len();
    }
    None
}

fn key(kind: Kind) -> &'static str {
    match kind {
        Kind::Cargo => "version = ",
        Kind::Json => "\"version\":",
        Kind::Gradle => "versionName = ",
        Kind::Plist => "<key>CFBundleShortVersionString</key>",
    }
}

/// The `<string>` value that follows `<key>name</key>` in a plist.
fn plist_string<'a>(text: &'a str, name: &str) -> Option<(usize, &'a str)> {
    let key = format!("<key>{name}</key>");
    let after = text.find(&key)? + key.len();
    let open = after + text[after..].find("<string>")? + "<string>".len();
    let close = text[open..].find("</string>")?;
    // Only the value right after the key, not one further down.
    text[after..open - "<string>".len()]
        .trim()
        .is_empty()
        .then(|| (open, &text[open..open + close]))
}

fn read(text: &str, kind: Kind) -> Option<String> {
    match kind {
        Kind::Plist => plist_string(text, "CFBundleShortVersionString").map(|(_, v)| v.to_owned()),
        _ => quoted_after(text, key(kind)).map(|(_, v)| v.to_owned()),
    }
}

fn write(text: &str, kind: Kind, new: &str, code: u32) -> Option<String> {
    if let Kind::Plist = kind {
        let (start, old) = plist_string(text, "CFBundleShortVersionString")?;
        let out = format!("{}{new}{}", &text[..start], &text[start + old.len()..]);
        let (start, old) = plist_string(&out, "CFBundleVersion")?;
        return Some(format!(
            "{}{code}{}",
            &out[..start],
            &out[start + old.len()..]
        ));
    }
    let (start, old) = quoted_after(text, key(kind))?;
    let mut out = format!("{}{new}{}", &text[..start], &text[start + old.len()..]);
    if let Kind::Gradle = kind {
        let mut lines = Vec::new();
        let mut done = false;
        for line in out.split_inclusive('\n') {
            let trimmed = line.trim_start();
            if !done && trimmed.starts_with("versionCode = ") {
                let indent = &line[..line.len() - trimmed.len()];
                let end = if line.ends_with('\n') { "\n" } else { "" };
                lines.push(format!("{indent}versionCode = {code}{end}"));
                done = true;
            } else {
                lines.push(line.to_owned());
            }
        }
        if !done {
            return None;
        }
        out = lines.concat();
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_code_grows_with_each_part() {
        assert_eq!(version_code("0.1.0"), Some(100));
        assert_eq!(version_code("1.2.3"), Some(10_203));
        assert!(version_code("0.2.0") > version_code("0.1.99"));
    }

    #[test]
    fn version_code_rejects_what_it_cannot_order() {
        for bad in [
            "1.2", "1.2.3.4", "1.100.0", "1.0.100", "v1.0.0", "1.-1.0", "1..0", "",
        ] {
            assert_eq!(version_code(bad), None, "{bad}");
        }
    }

    #[test]
    fn cargo_version_is_the_package_line_not_a_dependency() {
        let text = "[package]\nname = \"kastio\"\nversion = \"0.1.0\"\n\n[dependencies]\nfoo = { version = \"2\" }\n";
        assert_eq!(read(text, Kind::Cargo).as_deref(), Some("0.1.0"));
        let out = write(text, Kind::Cargo, "0.2.0", 200).unwrap_or_default();
        assert_eq!(out, text.replace("\"0.1.0\"", "\"0.2.0\""));
    }

    #[test]
    fn json_version_is_replaced_in_place() {
        let text = "{\n  \"id\": \"app\",\n  \"version\": \"0.1.0\",\n  \"type\": \"web\"\n}\n";
        let out = write(text, Kind::Json, "1.0.0", 10_000).unwrap_or_default();
        assert_eq!(out, text.replace("0.1.0", "1.0.0"));
    }

    #[test]
    fn gradle_gets_name_and_code() {
        let text = "    defaultConfig {\n        versionCode = 1\n        versionName = \"0.1.0\"\n    }\n";
        let out = write(text, Kind::Gradle, "0.2.1", 201).unwrap_or_default();
        assert_eq!(
            out,
            "    defaultConfig {\n        versionCode = 201\n        versionName = \"0.2.1\"\n    }\n"
        );
        assert_eq!(read(&out, Kind::Gradle).as_deref(), Some("0.2.1"));
    }

    #[test]
    fn plist_gets_version_and_build_number() {
        let text = "<dict>\n    <key>CFBundleShortVersionString</key>\n    <string>0.1.0</string>\n    <key>CFBundleVersion</key>\n    <string>100</string>\n</dict>\n";
        assert_eq!(read(text, Kind::Plist).as_deref(), Some("0.1.0"));
        let out = write(text, Kind::Plist, "0.2.1", 201).unwrap_or_default();
        assert_eq!(
            out,
            text.replace("0.1.0", "0.2.1").replace(">100<", ">201<")
        );
    }

    #[test]
    fn plist_without_the_key_has_no_version() {
        let text = "<dict>\n    <key>CFBundleName</key>\n    <string>Kastio</string>\n</dict>\n";
        assert_eq!(read(text, Kind::Plist), None);
    }
}
