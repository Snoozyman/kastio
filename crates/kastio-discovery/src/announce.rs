// SPDX-License-Identifier: MIT OR Apache-2.0

//! Makes a sink discoverable, the way an LG TV is: it answers SSDP
//! searches for the Kastio sink service type, serves a UPnP-style description
//! with its name, and accepts the launch parameters by HTTP POST to `launch`
//! next to the description, where a TV would take an SSAP launch.
//!
//! This is bootstrap, outside the Kastio protocol: the POST carries exactly
//! the launch parameters JSON from the spec. Anyone on the network can POST,
//! which only makes the sink dial them; the token check still applies.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket as StdUdpSocket};
use std::sync::Mutex;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

use crate::{Error, Result};

/// The service type this sink announces.
pub const SEARCH_TARGET: &str = "urn:kastio-app:service:cast-sink:1";
/// The standard SSDP multicast group and port.
pub const SSDP_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
/// The standard SSDP port.
pub const SSDP_PORT: u16 = 1900;

const DESCRIPTION_PATH: &str = "/description.xml";
const LAUNCH_PATH: &str = "/launch";
/// Requests are tiny; anything bigger is not from a Kastio phone.
const MAX_REQUEST_BYTES: usize = 16 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// How the sink names itself on the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// `uuid:` followed by a UUID; stable for one host name, so the phone can
    /// remember this sink across runs.
    pub uuid: String,
    /// Shown in the phone's device list.
    pub name: String,
    /// Shown under the name in the phone's device list.
    pub model: String,
}

impl Identity {
    /// The test sink's identity on a machine called `host`.
    #[must_use]
    pub fn for_host(host: &str) -> Self {
        Self::new(
            host,
            format!("Kastio test sink on {host}"),
            "kastio-test-sink".into(),
        )
    }

    /// An identity whose uuid is derived from `seed`, so it stays the same
    /// across runs; give each kind of sink on one machine its own seed.
    #[must_use]
    pub fn new(seed: &str, name: String, model: String) -> Self {
        let a = fnv1a64(0xcbf2_9ce4_8422_2325, seed.as_bytes());
        let b = fnv1a64(a ^ 0x6b61_7374_696f, seed.as_bytes());
        let hex = format!("{a:016x}{b:016x}");
        Self {
            uuid: format!(
                "uuid:{}-{}-{}-{}-{}",
                &hex[0..8],
                &hex[8..12],
                &hex[12..16],
                &hex[16..20],
                &hex[20..32]
            ),
            name,
            model,
        }
    }
}

/// FNV-1a, here only to turn a host name into a stable id.
fn fnv1a64(seed: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(seed, |hash, &b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// True for an SSDP `M-SEARCH` that asks for this sink's type or for everything.
#[must_use]
pub fn is_search_for_us(packet: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(packet) else {
        return false;
    };
    let mut lines = text.split("\r\n").flat_map(|l| l.split('\n'));
    let is_search = lines
        .next()
        .is_some_and(|l| l.trim().eq_ignore_ascii_case("M-SEARCH * HTTP/1.1"));
    is_search
        && lines.any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.trim().eq_ignore_ascii_case("ST")
                    && matches!(value.trim(), SEARCH_TARGET | "ssdp:all")
            })
        })
}

/// The unicast answer to a search.
#[must_use]
pub fn search_reply(location: &str, identity: &Identity) -> String {
    format!(
        "HTTP/1.1 200 OK\r\n\
         CACHE-CONTROL: max-age=1800\r\n\
         EXT:\r\n\
         LOCATION: {location}\r\n\
         SERVER: kastio-test-sink UPnP/1.0\r\n\
         ST: {SEARCH_TARGET}\r\n\
         USN: {uuid}::{SEARCH_TARGET}\r\n\r\n",
        uuid = identity.uuid
    )
}

/// The description document the phone reads the name from.
#[must_use]
pub fn description(identity: &Identity) -> String {
    format!(
        "<?xml version=\"1.0\"?>\n\
         <root xmlns=\"urn:schemas-upnp-org:device-1-0\">\
         <specVersion><major>1</major><minor>0</minor></specVersion>\
         <device><deviceType>urn:kastio-app:device:cast-sink:1</deviceType>\
         <friendlyName>{name}</friendlyName>\
         <manufacturer>Kastio</manufacturer>\
         <modelName>{model}</modelName>\
         <UDN>{uuid}</UDN></device></root>\n",
        name = xml_escape(&identity.name),
        model = xml_escape(&identity.model),
        uuid = identity.uuid
    )
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Checks that a POSTed body is launch parameters this sink can use.
fn validate_launch(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let uri = value.get("uri")?.as_str()?;
    kastio_transport::uri::parse(uri).ok()?;
    kastio_proto::Token::from_base64url(value.get("token")?.as_str()?).ok()?;
    String::from_utf8(body.to_vec()).ok()
}

/// A request as far as this server cares.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    method: String,
    path: String,
    body: Vec<u8>,
}

/// Parses one HTTP/1.1 request; `None` while it is incomplete, an error when
/// it is malformed.
fn parse_request(bytes: &[u8]) -> Result<Option<Request>> {
    let Some(head_end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Ok(None);
    };
    let head = std::str::from_utf8(&bytes[..head_end])
        .map_err(|_| Error::BadRequest("request head is not UTF-8"))?;
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(path)) = (request_line.next(), request_line.next()) else {
        return Err(Error::BadRequest("malformed request line"));
    };
    let mut length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            length = value
                .trim()
                .parse()
                .map_err(|_| Error::BadRequest("bad Content-Length"))?;
        }
    }
    let body_start = head_end + 4;
    if length > MAX_REQUEST_BYTES {
        return Err(Error::BadRequest("request body too large"));
    }
    if bytes.len() < body_start + length {
        return Ok(None);
    }
    Ok(Some(Request {
        method: method.to_owned(),
        path: path.to_owned(),
        body: bytes[body_start..body_start + length].to_vec(),
    }))
}

async fn read_request(stream: &mut TcpStream) -> Result<Request> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(request) = parse_request(&buffer)? {
            return Ok(request);
        }
        if buffer.len() > MAX_REQUEST_BYTES {
            return Err(Error::BadRequest("request too large"));
        }
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(Error::BadRequest("connection closed mid-request"));
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
}

async fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) -> Result {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}

/// Serves one HTTP connection; returns launch parameters if it carried some.
async fn serve(mut stream: TcpStream, identity: &Identity) -> Result<Option<String>> {
    let request = read_request(&mut stream).await?;
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", DESCRIPTION_PATH) => {
            respond(
                &mut stream,
                "200 OK",
                "text/xml; charset=utf-8",
                &description(identity),
            )
            .await?;
            Ok(None)
        }
        ("POST", LAUNCH_PATH) => match validate_launch(&request.body) {
            Some(launch) => {
                respond(&mut stream, "200 OK", "text/plain", "launching\n").await?;
                Ok(Some(launch))
            }
            None => {
                respond(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain",
                    "bad launch parameters\n",
                )
                .await?;
                Ok(None)
            }
        },
        _ => {
            respond(&mut stream, "404 Not Found", "text/plain", "not found\n").await?;
            Ok(None)
        }
    }
}

/// The local address the kernel would use to reach `peer`, so the reply's
/// LOCATION is reachable from the phone on a machine with several networks.
fn local_address_towards(peer: SocketAddr) -> Result<std::net::IpAddr> {
    let probe = StdUdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    probe.connect(peer)?;
    Ok(probe.local_addr()?.ip())
}

fn bind_ssdp(port: u16) -> Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // Other SSDP stacks on the machine may already listen on 1900.
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into())?;
    socket.set_nonblocking(true)?;
    Ok(UdpSocket::from_std(socket.into())?)
}

/// How often the SSDP group is joined on interfaces that came up since, such
/// as a hotspot started after the app.
const REJOIN_EVERY: Duration = Duration::from_secs(10);

/// The addresses to join the SSDP group on: every IPv4 address but loopback.
/// Joining on the unspecified address would join on the default route's
/// interface only, and miss a phone on a hotspot or a second network.
fn group_interfaces(addresses: impl IntoIterator<Item = IpAddr>) -> BTreeSet<Ipv4Addr> {
    addresses
        .into_iter()
        .filter_map(|ip| match ip {
            IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(v4),
            _ => None,
        })
        .collect()
}

/// Sockets that make the sink discoverable until a phone launches it.
pub struct Announcer {
    identity: Identity,
    ssdp: UdpSocket,
    http: TcpListener,
    /// Addresses the SSDP group has been joined on.
    joined: Mutex<BTreeSet<Ipv4Addr>>,
}

impl Announcer {
    /// Binds the SSDP responder on `ssdp_port` (normally [`SSDP_PORT`]) and an
    /// HTTP server on an ephemeral port.
    pub async fn bind(identity: Identity, ssdp_port: u16) -> Result<Self> {
        let announcer = Self {
            identity,
            ssdp: bind_ssdp(ssdp_port)?,
            http: TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await?,
            joined: Mutex::new(BTreeSet::new()),
        };
        announcer.join_group();
        Ok(announcer)
    }

    /// Joins the SSDP group on each interface it has not been joined on yet.
    /// Without any, only unicast searches are seen.
    fn join_group(&self) {
        let found = match if_addrs::get_if_addrs() {
            Ok(list) => group_interfaces(list.iter().map(if_addrs::Interface::ip)),
            Err(e) => {
                log::warn!("announce: cannot list the network interfaces: {e}");
                BTreeSet::new()
            }
        };
        let Ok(mut joined) = self.joined.lock() else {
            return;
        };
        // An address that went away is joined again when it comes back.
        joined.retain(|ip| found.contains(ip));
        for ip in found.difference(&joined.clone()) {
            match self.ssdp.join_multicast_v4(SSDP_GROUP, *ip) {
                Ok(()) => {}
                // The interface kept its membership while the address was gone.
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {}
                Err(e) => {
                    log::warn!("announce: cannot listen for searches on {ip}: {e}");
                    continue;
                }
            }
            log::info!("announce: listening for searches on {ip}");
            joined.insert(*ip);
        }
    }

    /// The UDP port searches are answered on.
    pub fn ssdp_port(&self) -> Result<u16> {
        Ok(self.ssdp.local_addr()?.port())
    }

    /// Answers searches and serves the description until a valid launch
    /// arrives, then returns its JSON.
    pub async fn wait_for_launch(&self) -> Result<String> {
        let http_port = self.http.local_addr()?.port();
        let mut packet = [0u8; 2048];
        let mut rejoin = tokio::time::interval(REJOIN_EVERY);
        rejoin.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = rejoin.tick() => self.join_group(),
                received = self.ssdp.recv_from(&mut packet) => {
                    let (n, peer) = received?;
                    if !is_search_for_us(&packet[..n]) {
                        continue;
                    }
                    let local = match local_address_towards(peer) {
                        Ok(ip) => ip,
                        Err(e) => {
                            log::warn!("announce: no route to {peer}: {e}");
                            continue;
                        }
                    };
                    let location = format!("http://{}{DESCRIPTION_PATH}", SocketAddr::new(local, http_port));
                    self.ssdp.send_to(search_reply(&location, &self.identity).as_bytes(), peer).await?;
                    log::debug!("announce: answered a search from {peer} with {location}");
                }
                accepted = self.http.accept() => {
                    let (stream, peer) = accepted?;
                    match tokio::time::timeout(REQUEST_TIMEOUT, serve(stream, &self.identity)).await {
                        Ok(Ok(Some(launch))) => {
                            log::info!("announce: launched by {peer}");
                            return Ok(launch);
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(e)) => log::warn!("announce: bad request from {peer}: {e}"),
                        Err(_) => log::warn!("announce: request from {peer} timed out"),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Identity {
        Identity::for_host("desk")
    }

    #[test]
    fn identity_should_be_stable_for_a_host() {
        assert_eq!(Identity::for_host("desk"), Identity::for_host("desk"));
    }

    #[test]
    fn identity_should_differ_between_hosts() {
        assert_ne!(
            Identity::for_host("desk").uuid,
            Identity::for_host("lab").uuid
        );
    }

    #[test]
    fn identity_uuid_should_have_uuid_shape() {
        let uuid = identity().uuid;
        let groups: Vec<usize> = uuid["uuid:".len()..].split('-').map(str::len).collect();
        assert_eq!(groups, [8, 4, 4, 4, 12]);
    }

    #[test]
    fn is_search_for_us_should_accept_our_type() {
        let packet = format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {SEARCH_TARGET}\r\n\r\n"
        );
        assert!(is_search_for_us(packet.as_bytes()));
    }

    #[test]
    fn is_search_for_us_should_accept_ssdp_all() {
        assert!(is_search_for_us(
            b"M-SEARCH * HTTP/1.1\r\nst: ssdp:all\r\n\r\n"
        ));
    }

    #[test]
    fn is_search_for_us_should_reject_other_types() {
        assert!(!is_search_for_us(
            b"M-SEARCH * HTTP/1.1\r\nST: urn:lge-com:service:webos-second-screen:1\r\n\r\n"
        ));
    }

    #[test]
    fn is_search_for_us_should_reject_notify() {
        let packet = format!("NOTIFY * HTTP/1.1\r\nST: {SEARCH_TARGET}\r\n\r\n");
        assert!(!is_search_for_us(packet.as_bytes()));
    }

    #[test]
    fn search_reply_should_carry_usn_with_uuid() {
        let reply = search_reply("http://10.0.0.2:5000/description.xml", &identity());
        assert!(reply.contains(&format!("USN: {}::{SEARCH_TARGET}\r\n", identity().uuid)));
    }

    #[test]
    fn description_should_escape_name() {
        let id = Identity {
            uuid: "uuid:x".into(),
            name: "Tom & Ann".into(),
            model: "m".into(),
        };
        assert!(description(&id).contains("<friendlyName>Tom &amp; Ann</friendlyName>"));
    }

    #[test]
    fn validate_launch_should_accept_spec_parameters() {
        let body = br#"{"uri":"cast://10.0.0.2:47001?b=ws&s=00112233445566778899aabbccddeeff","token":"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"}"#;
        assert!(validate_launch(body).is_some());
    }

    #[test]
    fn validate_launch_should_reject_missing_token() {
        assert!(validate_launch(br#"{"uri":"cast://10.0.0.2:47001?b=ws&s=00"}"#).is_none());
    }

    #[test]
    fn parse_request_should_wait_for_whole_body() {
        let partial = b"POST /launch HTTP/1.1\r\nContent-Length: 10\r\n\r\n12345";
        assert!(matches!(parse_request(partial), Ok(None)));
    }

    #[test]
    fn parse_request_should_read_body() {
        let request = b"POST /launch HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(
            parse_request(request).ok().flatten().map(|r| r.body),
            Some(b"{}".to_vec())
        );
    }

    #[test]
    fn parse_request_should_reject_huge_body() {
        assert!(parse_request(b"POST /launch HTTP/1.1\r\nContent-Length: 999999\r\n\r\n").is_err());
    }

    /// Search, description and launch, end to end over loopback.
    #[tokio::test]
    async fn announcer_should_return_posted_launch()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let announcer = Announcer::bind(identity(), 0).await?;
        let ssdp_port = announcer.ssdp_port()?;
        let waiting =
            tokio::spawn(
                async move { announcer.wait_for_launch().await.map_err(|e| e.to_string()) },
            );

        let phone = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let search =
            format!("M-SEARCH * HTTP/1.1\r\nMAN: \"ssdp:discover\"\r\nST: {SEARCH_TARGET}\r\n\r\n");
        phone
            .send_to(search.as_bytes(), (Ipv4Addr::LOCALHOST, ssdp_port))
            .await?;
        let mut buffer = [0u8; 2048];
        let (n, _) =
            tokio::time::timeout(Duration::from_secs(2), phone.recv_from(&mut buffer)).await??;
        let reply = std::str::from_utf8(&buffer[..n])?;
        let location = reply
            .lines()
            .find_map(|l| l.strip_prefix("LOCATION: "))
            .ok_or("reply without LOCATION")?;
        let authority = location
            .strip_prefix("http://")
            .and_then(|rest| rest.strip_suffix(DESCRIPTION_PATH))
            .ok_or("unexpected LOCATION")?;

        let launch = r#"{"uri":"cast://127.0.0.1:47001?b=ws&s=00112233445566778899aabbccddeeff","token":"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"}"#;
        let mut http = TcpStream::connect(authority).await?;
        let post = format!(
            "POST {LAUNCH_PATH} HTTP/1.1\r\nHost: {authority}\r\nContent-Length: {}\r\n\r\n{launch}",
            launch.len()
        );
        http.write_all(post.as_bytes()).await?;
        let mut response = String::new();
        http.read_to_string(&mut response).await?;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");

        let received = tokio::time::timeout(Duration::from_secs(2), waiting).await???;
        assert_eq!(received, launch);
        Ok(())
    }

    #[test]
    fn group_interfaces_should_take_every_ipv4_address_but_loopback() {
        let wifi = Ipv4Addr::new(192, 168, 1, 133);
        let hotspot = Ipv4Addr::new(10, 42, 0, 1);
        let found = group_interfaces([
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V4(wifi),
            IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
            IpAddr::V4(hotspot),
        ]);
        assert_eq!(found, BTreeSet::from([wifi, hotspot]));
    }

    #[test]
    fn identity_new_should_differ_by_seed() {
        let a = Identity::new("desktop:h", "h".into(), "Kastio".into());
        assert_ne!(a.uuid, Identity::for_host("h").uuid);
    }

    #[test]
    fn description_should_carry_model() {
        let id = Identity::new("s", "n".into(), "Kastio desktop".into());
        assert!(description(&id).contains("<modelName>Kastio desktop</modelName>"));
    }
}
