// SPDX-License-Identifier: GPL-3.0-or-later

//! The update check: asks GitHub which release is the latest, at most once a
//! day and only while the user leaves "Check for updates" on.
//!
//! It sends one `HEAD` request for the latest-release page and reads the tag
//! from the redirect, so no JSON API, token or rate limit is involved. The
//! request carries nothing but the app's version in its user agent.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

/// Where releases are published.
pub const RELEASES: &str = "https://github.com/Snoozyman/kastio/releases";
const HOST: &str = "github.com";
const LATEST_PATH: &str = "/Snoozyman/kastio/releases/latest";
/// How long between two checks.
pub const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// A check that takes longer is given up.
const TIMEOUT: Duration = Duration::from_secs(15);
/// The response head is a few hundred bytes; more means something else answered.
const MAX_HEAD: usize = 16 * 1024;

/// A release version, `major.minor.patch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    /// Parses `1.2.3` or `v1.2.3`; anything else, pre-releases included, is `None`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts = text.split('.').map(|p| {
            (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
                .then(|| p.parse().ok())
                .flatten()
        });
        let version = Self(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }

    /// This app's version.
    #[must_use]
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Self(0, 0, 0))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Why a check found nothing.
#[derive(Debug, thiserror::Error)]
pub enum CheckError {
    #[error("network: {0}")]
    Io(#[from] std::io::Error),
    #[error("no trusted certificates on this system")]
    NoRoots,
    #[error("timed out")]
    Timeout,
    #[error("unexpected answer: {0}")]
    Answer(String),
}

/// The page to open for `version`.
#[must_use]
pub fn release_page(version: Version) -> String {
    format!("{RELEASES}/tag/v{version}")
}

/// Whether a check is due, given when the last one ran (Unix seconds).
#[must_use]
pub fn due(last: Option<u64>, now: u64) -> bool {
    last.is_none_or(|last| now.saturating_sub(last) >= CHECK_EVERY.as_secs() || last > now)
}

/// Seconds since the Unix epoch.
#[must_use]
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The latest published release.
///
/// # Errors
///
/// When GitHub cannot be reached or answers with something other than a
/// redirect to a release tag.
pub async fn latest() -> Result<Version, CheckError> {
    tokio::time::timeout(TIMEOUT, ask(LATEST_PATH))
        .await
        .map_err(|_| CheckError::Timeout)?
}

/// Asks GitHub where `path`, a latest-release page, redirects to.
async fn ask(path: &str) -> Result<Version, CheckError> {
    let mut roots = RootCertStore::empty();
    let found = rustls_native_certs::load_native_certs();
    let (added, _) = roots.add_parsable_certificates(found.certs);
    if added == 0 {
        return Err(CheckError::NoRoots);
    }
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from(HOST).map_err(|e| CheckError::Answer(e.to_string()))?;
    let tcp = TcpStream::connect((HOST, 443)).await?;
    let mut tls = TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await?;
    let request = format!(
        "HEAD {path} HTTP/1.1\r\nHost: {HOST}\r\nUser-Agent: kastio/{}\r\nConnection: close\r\n\r\n",
        env!("CARGO_PKG_VERSION")
    );
    tls.write_all(request.as_bytes()).await?;
    let mut head = Vec::new();
    let mut buf = [0_u8; 2048];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = tls.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
        if head.len() > MAX_HEAD {
            return Err(CheckError::Answer("response head too large".into()));
        }
    }
    let head = String::from_utf8_lossy(&head);
    latest_from_head(&head)
        .ok_or_else(|| CheckError::Answer(head.lines().next().unwrap_or_default().to_owned()))
}

/// The release a redirect from the latest-release page points to.
fn latest_from_head(head: &str) -> Option<Version> {
    let mut lines = head.lines();
    let status = lines.next()?.split_whitespace().nth(1)?;
    if !matches!(status, "301" | "302" | "303" | "307" | "308") {
        return None;
    }
    let location = lines.find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("location")
            .then(|| value.trim())
    })?;
    let tag = location.split_once("/releases/tag/")?.1;
    Version::parse(tag.split(['?', '#', '/']).next()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_with_or_without_v() {
        assert_eq!(Version::parse("v1.2.3"), Some(Version(1, 2, 3)));
        assert_eq!(Version::parse("0.10.0"), Some(Version(0, 10, 0)));
        for bad in [
            "",
            "1.2",
            "1.2.3.4",
            "1.2.3-rc1",
            "x1.2.3",
            "1..3",
            "1.2.+3",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn versions_order_by_number_not_text() {
        assert!(Version(0, 10, 0) > Version(0, 9, 9));
        assert!(Version(1, 0, 0) > Version(0, 99, 99));
    }

    #[test]
    fn the_redirect_names_the_latest_release() {
        let head = "HTTP/1.1 302 Found\r\nServer: github.com\r\nLocation: https://github.com/Snoozyman/kastio/releases/tag/v0.2.0\r\n\r\n";
        assert_eq!(latest_from_head(head), Some(Version(0, 2, 0)));
        let lower =
            "HTTP/1.1 302 Found\r\nlocation:https://github.com/a/b/releases/tag/v1.0.1?x=1\r\n\r\n";
        assert_eq!(latest_from_head(lower), Some(Version(1, 0, 1)));
    }

    #[test]
    fn no_release_yet_or_other_answers_name_none() {
        // Without releases GitHub redirects to the releases list.
        let list =
            "HTTP/1.1 302 Found\r\nLocation: https://github.com/Snoozyman/kastio/releases\r\n\r\n";
        assert_eq!(latest_from_head(list), None);
        assert_eq!(latest_from_head("HTTP/1.1 404 Not Found\r\n\r\n"), None);
        assert_eq!(
            latest_from_head("HTTP/1.1 200 OK\r\nLocation: /releases/tag/v1.0.0\r\n\r\n"),
            None
        );
        assert_eq!(latest_from_head(""), None);
    }

    #[test]
    fn a_check_is_due_daily() {
        let day = CHECK_EVERY.as_secs();
        assert!(due(None, 1000));
        assert!(!due(Some(1000), 1000 + day - 1));
        assert!(due(Some(1000), 1000 + day));
        // A clock set back must not stop checks for good.
        assert!(due(Some(5000), 1000));
    }

    #[test]
    fn the_release_page_is_the_tag() {
        assert_eq!(
            release_page(Version(0, 2, 0)),
            "https://github.com/Snoozyman/kastio/releases/tag/v0.2.0"
        );
    }

    /// Needs the internet; asks about a repository that has releases.
    #[tokio::test]
    #[ignore = "reaches github.com"]
    async fn a_real_latest_release_is_found() {
        let found = tokio::time::timeout(TIMEOUT, ask("/Snoozyman/quefy/releases/latest")).await;
        assert!(
            matches!(found, Ok(Ok(v)) if v >= Version(0, 1, 0)),
            "{found:?}"
        );
    }
}
