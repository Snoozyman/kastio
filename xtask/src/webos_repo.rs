// SPDX-License-Identifier: MIT OR Apache-2.0

//! A Homebrew Channel repository for the TV receivers, laid out for static
//! hosting: `apps.json`, one manifest per app, the `.ipk` files and icons.
//!
//! The layout follows what Homebrew Channel reads (checked against its source
//! on 2026-11-17): it fetches the repository URL as given and reads
//! `packages`; then each `manifestUrl`, resolved against the repository URL;
//! then `ipkUrl`, resolved against the manifest URL, checked against
//! `ipkHash.sha256`. Every URL written here is absolute, because a relative
//! `manifestUrl` would leave the `ipkUrl` without a usable base.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// One receiver as it appears in the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// webOS app id from `appinfo.json`.
    pub id: String,
    /// Version from `appinfo.json`.
    pub version: String,
    /// `web` or `native`, from `appinfo.json`.
    pub kind: String,
    /// Name shown in Homebrew Channel.
    pub title: String,
    /// One-paragraph description.
    pub description: String,
    /// File name of the `.ipk` beside `apps.json`.
    pub ipk_file: String,
    /// File name of the icon beside `apps.json`.
    pub icon_file: String,
    /// Size of the `.ipk` in bytes.
    pub ipk_size: u64,
    /// Lowercase hex SHA-256 of the `.ipk`.
    pub ipk_sha256: String,
}

/// The oldest webOS the receivers support: webOS TV 22 is webOS 7.
const WEBOS_RELEASE: &str = ">=7.0";

/// Checks the hosting URL and makes sure it ends with `/`.
///
/// # Errors
///
/// Returns an error unless the URL is `https://` (Homebrew Channel fetches
/// over the TV's network; plain HTTP is accepted only for a local test).
pub fn base_url(url: &str, allow_http: bool) -> Result<String, String> {
    let ok = url.starts_with("https://") || (allow_http && url.starts_with("http://"));
    if !ok {
        return Err(format!("the base URL must start with https:// (got {url})"));
    }
    Ok(if url.ends_with('/') {
        url.to_owned()
    } else {
        format!("{url}/")
    })
}

/// Lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The manifest file name for an app.
#[must_use]
pub fn manifest_file(app: &App) -> String {
    format!("{}.manifest.json", app.id)
}

/// The per-app manifest Homebrew Channel installs from.
#[must_use]
pub fn manifest(app: &App, base: &str, source_url: Option<&str>) -> Value {
    let mut m = json!({
        "id": app.id,
        "version": app.version,
        "type": app.kind,
        "title": app.title,
        "appDescription": app.description,
        "iconUri": format!("{base}{}", app.icon_file),
        "rootRequired": false,
        "ipkUrl": format!("{base}{}", app.ipk_file),
        "ipkHash": { "sha256": app.ipk_sha256 },
        "ipkSize": app.ipk_size,
    });
    if let (Some(url), Some(map)) = (source_url, m.as_object_mut()) {
        map.insert("sourceUrl".into(), json!(url));
    }
    m
}

/// `apps.json`: every app on one page, with its manifest inline as the
/// official repository does.
#[must_use]
pub fn repository(apps: &[App], base: &str, source_url: Option<&str>) -> Value {
    let packages: Vec<Value> = apps
        .iter()
        .map(|app| {
            json!({
                "id": app.id,
                "title": app.title,
                "iconUri": format!("{base}{}", app.icon_file),
                "manifestUrl": format!("{base}{}", manifest_file(app)),
                "manifest": manifest(app, base, source_url),
                "pool": "main",
                "requirements": { "webosRelease": WEBOS_RELEASE },
                "shortDescription": app.description,
            })
        })
        .collect();
    json!({
        "paging": {
            "page": 1,
            "count": packages.len(),
            "maxPage": 1,
            "itemsTotal": packages.len(),
            "prevUrl": null,
            "nextUrl": null,
        },
        "packages": packages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "https://example.org/kastio/";

    fn native() -> App {
        App {
            id: "app.kastio.receiver.native".into(),
            version: "0.1.0".into(),
            kind: "native".into(),
            title: "Kastio receiver (native)".into(),
            description: "Low latency.".into(),
            ipk_file: "app.kastio.receiver.native_0.1.0_arm.ipk".into(),
            icon_file: "app.kastio.receiver.native.png".into(),
            ipk_size: 571_856,
            ipk_sha256: "ab".repeat(32),
        }
    }

    #[test]
    fn base_url_should_add_trailing_slash() {
        assert_eq!(
            base_url("https://example.org/kastio", false),
            Ok(BASE.into())
        );
    }

    #[test]
    fn base_url_should_reject_plain_http() {
        assert!(base_url("http://example.org/", false).is_err());
    }

    #[test]
    fn base_url_should_allow_plain_http_for_local_tests() {
        assert!(base_url("http://192.168.0.113:8000/", true).is_ok());
    }

    #[test]
    fn sha256_hex_should_match_known_digest() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn manifest_should_use_absolute_ipk_url() {
        assert_eq!(
            manifest(&native(), BASE, None)["ipkUrl"],
            "https://example.org/kastio/app.kastio.receiver.native_0.1.0_arm.ipk"
        );
    }

    #[test]
    fn manifest_should_nest_sha256() {
        assert_eq!(
            manifest(&native(), BASE, None)["ipkHash"]["sha256"],
            "ab".repeat(32)
        );
    }

    #[test]
    fn manifest_should_omit_missing_source_url() {
        assert!(manifest(&native(), BASE, None).get("sourceUrl").is_none());
    }

    #[test]
    fn repository_should_point_at_absolute_manifest() {
        let repo = repository(&[native()], BASE, Some("https://example.org/src"));
        assert_eq!(
            repo["packages"][0]["manifestUrl"],
            "https://example.org/kastio/app.kastio.receiver.native.manifest.json"
        );
    }

    #[test]
    fn repository_should_count_packages() {
        assert_eq!(
            repository(&[native(), native()], BASE, None)["paging"]["itemsTotal"],
            2
        );
    }
}
