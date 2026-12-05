// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finds cast targets on the local network with SSDP: LG TVs through their
//! built-in second-screen service, and Kastio sinks that announce themselves
//! (see [`crate::announce`]). The sender side of discovery, ported from the
//! Android app's `Discovery.kt` and `Ssdp.kt`.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::Instant;

use crate::announce::{SEARCH_TARGET as KASTIO_SINK_TARGET, SSDP_GROUP, SSDP_PORT};
use crate::{Error, Result};

/// The search target of an LG TV's second-screen service.
pub const LG_TV_TARGET: &str = "urn:lge-com:service:webos-second-screen:1";

/// A search is repeated this often; one lost UDP packet must not hide a TV.
const RESEND: Duration = Duration::from_secs(1);
/// How long devices may wait before answering, in seconds.
const MX: u8 = 1;
/// Upper bound for a description document; LG's is about 2 KB.
const MAX_DESCRIPTION_BYTES: usize = 64 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_NAME: usize = 64;

/// What a discovered device is, which decides how the sender launches its receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    /// An LG webOS TV, launched over SSAP.
    LgTv,
    /// A Kastio sink that announces itself, launched by HTTP POST.
    KastioSink,
    /// An iPad on a USB cable, found through usbmuxd rather than SSDP. It
    /// listens with the USB profile (spec: "USB profile") and the sender dials
    /// it through a port forward.
    UsbIpad,
}

impl DeviceKind {
    /// Every kind found over SSDP, in the order searches are sent.
    pub const ALL: [Self; 2] = [Self::LgTv, Self::KastioSink];

    /// The SSDP search target for this kind; none for a USB device.
    #[must_use]
    pub const fn search_target(self) -> Option<&'static str> {
        match self {
            Self::LgTv => Some(LG_TV_TARGET),
            Self::KastioSink => Some(KASTIO_SINK_TARGET),
            Self::UsbIpad => None,
        }
    }

    fn of(search_target: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|k| k.search_target() == Some(search_target))
    }
}

/// A device found on the local network. `id` stays the same when its address changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// The `uuid:` part of the USN.
    pub id: String,
    /// How to launch the receiver on it.
    pub kind: DeviceKind,
    /// Its friendly name.
    pub name: String,
    /// Its model number or name, when it gives one.
    pub model: Option<String>,
    /// The address that answered the search.
    pub host: IpAddr,
    /// The URL of its description document.
    pub location: String,
}

/// One search reply, before its description has been fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The `uuid:` part of the USN.
    pub id: String,
    /// The kind the reply's ST names.
    pub kind: DeviceKind,
    /// The description URL.
    pub location: String,
}

/// The `M-SEARCH` for one kind; none for a kind not found over SSDP.
#[must_use]
pub fn search_message(kind: DeviceKind) -> Option<String> {
    let target = kind.search_target()?;
    Some(format!(
        "M-SEARCH * HTTP/1.1\r\n\
         HOST: {SSDP_GROUP}:{SSDP_PORT}\r\n\
         MAN: \"ssdp:discover\"\r\n\
         MX: {MX}\r\n\
         ST: {target}\r\n\r\n"
    ))
}

/// Reads a search reply sent from `source`. Returns `None` for anything that
/// is not a reply for a kind we search for, and for replies whose description
/// lives on another host than the one that answered.
#[must_use]
pub fn parse_reply(packet: &[u8], source: IpAddr) -> Option<Reply> {
    let text = std::str::from_utf8(packet).ok()?;
    let mut lines = text.split('\n').map(|l| l.trim_end_matches('\r'));
    let status = lines.next()?.trim();
    if !status
        .get(..12)
        .is_some_and(|s| s.eq_ignore_ascii_case("HTTP/1.1 200"))
    {
        return None;
    }
    let (mut st, mut usn, mut location) = (None, None, None);
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "st" => st = Some(value),
            "usn" => usn = Some(value),
            "location" => location = Some(value),
            _ => {}
        }
    }
    let kind = DeviceKind::of(st?)?;
    let id = usn?.split("::").next()?;
    if !id.starts_with("uuid:") {
        return None;
    }
    let location = location?;
    let (host, _) = split_http_url(location)?;
    if host.parse::<IpAddr>().ok()? != source {
        return None;
    }
    Some(Reply {
        id: id.to_owned(),
        kind,
        location: location.to_owned(),
    })
}

/// Fields read from a UPnP device description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Description {
    /// `friendlyName`.
    pub name: String,
    /// `modelNumber`, or else `modelName`.
    pub model: Option<String>,
}

/// Reads the first `friendlyName` and `modelNumber` (or `modelName`). A full
/// XML parser is not needed for flat elements, and avoiding one keeps entity
/// expansion out of reach of other devices on the network.
#[must_use]
pub fn parse_description(xml: &str) -> Option<Description> {
    let name = element(xml, "friendlyName").filter(|n| !n.trim().is_empty())?;
    let model = element(xml, "modelNumber").or_else(|| element(xml, "modelName"));
    Some(Description {
        name: truncate(&name),
        model: model.map(|m| truncate(&m)),
    })
}

fn truncate(text: &str) -> String {
    text.chars().take(MAX_NAME).collect()
}

fn element(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = start + xml[start..].find(&close)?;
    Some(unescape(xml[start..end].trim()))
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Splits `http://host[:port]/path` into `host[:port]` and `/path`.
fn split_http_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = match authority.rsplit_once(':') {
        Some((h, port)) if port.parse::<u16>().is_ok() => h,
        _ => authority,
    };
    Some((host, if path.is_empty() { "/" } else { path }))
}

/// The `host:port` and path of a description URL, with port 80 filled in.
fn http_target(url: &str) -> Option<(SocketAddr, &str)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let addr = authority
        .parse::<SocketAddr>()
        .ok()
        .or_else(|| Some(SocketAddr::new(authority.parse().ok()?, 80)))?;
    Some((addr, if path.is_empty() { "/" } else { path }))
}

/// A bounded HTTP/1.0 request to a device on the local network; returns the
/// body of a 200 reply.
pub(crate) async fn http_request(url: &str, method: &str, body: Option<&[u8]>) -> Result<Vec<u8>> {
    let (addr, path) = http_target(url).ok_or(Error::BadRequest("not an http url"))?;
    let exchange = async {
        let mut stream = TcpStream::connect(addr).await?;
        let mut request =
            format!("{method} {path} HTTP/1.0\r\nHost: {addr}\r\nConnection: close\r\n");
        if let Some(body) = body {
            request.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            ));
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await?;
        if let Some(body) = body {
            stream.write_all(body).await?;
        }
        let mut reply = Vec::new();
        (&mut stream)
            .take(MAX_DESCRIPTION_BYTES as u64 + 4096)
            .read_to_end(&mut reply)
            .await?;
        Ok::<_, Error>(reply)
    };
    let reply = tokio::time::timeout(HTTP_TIMEOUT, exchange)
        .await
        .map_err(|_| Error::Timeout)??;
    let split = reply
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or(Error::BadReply("no end of headers"))?;
    let status = reply[..split]
        .split(|&b| b == b'\n')
        .next()
        .unwrap_or_default();
    let code = std::str::from_utf8(status)
        .ok()
        .and_then(|s| s.split_whitespace().nth(1));
    if code != Some("200") {
        return Err(Error::Refused(
            String::from_utf8_lossy(status).trim().to_owned(),
        ));
    }
    Ok(reply[split + 4..].to_vec())
}

async fn describe(reply: Reply, host: IpAddr) -> Option<Device> {
    let body = match http_request(&reply.location, "GET", None).await {
        Ok(body) => body,
        Err(e) => {
            log::warn!("discovery: no description from {host}: {e}");
            return None;
        }
    };
    let description = parse_description(std::str::from_utf8(&body).ok()?)?;
    Some(Device {
        id: reply.id,
        kind: reply.kind,
        name: description.name,
        model: description.model,
        host,
        location: reply.location,
    })
}

/// Searches for `duration` and returns every device that answered and served
/// a readable description, each once, in the order they answered.
pub async fn scan(duration: Duration) -> Result<Vec<Device>> {
    scan_to(SocketAddr::new(IpAddr::V4(SSDP_GROUP), SSDP_PORT), duration).await
}

/// [`scan`] against any address, so tests can search a local announcer.
pub async fn scan_to(target: SocketAddr, duration: Duration) -> Result<Vec<Device>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    let deadline = Instant::now() + duration;
    let mut next_search = Instant::now();
    let mut seen = HashSet::new();
    let mut pending = tokio::task::JoinSet::new();
    let mut packet = [0u8; 2048];
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        if now >= next_search {
            for message in DeviceKind::ALL.into_iter().filter_map(search_message) {
                socket.send_to(message.as_bytes(), target).await?;
            }
            next_search += RESEND;
        }
        let wait = next_search.min(deadline) - now;
        let Ok(received) = tokio::time::timeout(wait, socket.recv_from(&mut packet)).await else {
            continue;
        };
        let (n, peer) = received?;
        let Some(reply) = parse_reply(&packet[..n], peer.ip()) else {
            continue;
        };
        if seen.insert(reply.id.clone()) {
            let order = seen.len();
            pending.spawn(async move { (order, describe(reply, peer.ip()).await) });
        }
    }
    let mut found: Vec<_> = pending
        .join_all()
        .await
        .into_iter()
        .filter_map(|(order, device)| Some((order, device?)))
        .collect();
    found.sort_by_key(|(order, _)| *order);
    Ok(found.into_iter().map(|(_, d)| d).collect())
}

/// Hands launch parameters to a Kastio sink by POST to `launch` beside its description.
pub async fn post_launch(device: &Device, launch_params: &str) -> Result {
    let base = device
        .location
        .rsplit_once('/')
        .map_or(device.location.as_str(), |(base, _)| base);
    http_request(
        &format!("{base}/launch"),
        "POST",
        Some(launch_params.as_bytes()),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TV: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 20));

    fn reply(location: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nST: {LG_TV_TARGET}\r\nUSN: uuid:abc::{LG_TV_TARGET}\r\nLOCATION: {location}\r\n\r\n"
        )
    }

    #[test]
    fn parse_reply_reads_an_lg_tv() {
        let parsed = parse_reply(reply("http://192.168.0.20:1754/").as_bytes(), TV);
        assert_eq!(
            parsed,
            Some(Reply {
                id: "uuid:abc".into(),
                kind: DeviceKind::LgTv,
                location: "http://192.168.0.20:1754/".into()
            })
        );
    }

    #[test]
    fn parse_reply_rejects_a_description_on_another_host() {
        assert_eq!(
            parse_reply(reply("http://10.0.0.9:1754/").as_bytes(), TV),
            None
        );
    }

    #[test]
    fn usb_ipad_has_no_search_target() {
        assert_eq!(DeviceKind::UsbIpad.search_target(), None);
    }

    #[test]
    fn ssdp_kinds_leave_out_usb() {
        assert!(!DeviceKind::ALL.contains(&DeviceKind::UsbIpad));
    }

    #[test]
    fn parse_reply_rejects_an_unknown_search_target() {
        let text = "HTTP/1.1 200 OK\r\nST: upnp:rootdevice\r\nUSN: uuid:abc\r\nLOCATION: http://192.168.0.20/\r\n\r\n";
        assert_eq!(parse_reply(text.as_bytes(), TV), None);
    }

    #[test]
    fn parse_reply_rejects_a_search_request() {
        assert_eq!(
            parse_reply(search_message(DeviceKind::LgTv).unwrap().as_bytes(), TV),
            None
        );
    }

    #[test]
    fn parse_description_prefers_model_number_and_unescapes() {
        let xml = "<root><friendlyName>Living &amp; Room</friendlyName><modelName>OLED</modelName><modelNumber>OLED55C2</modelNumber></root>";
        assert_eq!(
            parse_description(xml),
            Some(Description {
                name: "Living & Room".into(),
                model: Some("OLED55C2".into())
            })
        );
    }

    #[test]
    fn parse_description_needs_a_name() {
        assert_eq!(parse_description("<friendlyName> </friendlyName>"), None);
    }

    #[test]
    fn parse_description_truncates_long_names() {
        let xml = format!("<friendlyName>{}</friendlyName>", "x".repeat(200));
        assert_eq!(
            parse_description(&xml).map(|d| d.name.len()),
            Some(MAX_NAME)
        );
    }

    #[tokio::test]
    async fn scan_finds_a_local_announcer_and_post_launch_reaches_it() {
        let identity = crate::announce::Identity::for_host("scan-test");
        let announcer = crate::announce::Announcer::bind(identity.clone(), 0)
            .await
            .expect("bind");
        let port = announcer.ssdp_port().expect("port");
        let waiting = tokio::spawn(async move { announcer.wait_for_launch().await });
        let found = scan_to(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            Duration::from_millis(600),
        )
        .await
        .expect("scan");
        let device = found.first().expect("one device");
        assert_eq!(
            (device.kind, device.name.as_str()),
            (DeviceKind::KastioSink, identity.name.as_str())
        );
        let session = kastio_transport::random_session_id().expect("session");
        let token = kastio_transport::random_token().expect("token");
        let params = serde_json::json!({
            "uri": kastio_transport::uri::build("127.0.0.1", 9, &session),
            "token": token.to_base64url(),
        })
        .to_string();
        post_launch(device, &params).await.expect("launch");
        assert_eq!(waiting.await.expect("join").expect("launch json"), params);
    }
}
