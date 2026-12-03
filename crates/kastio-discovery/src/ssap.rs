// SPDX-License-Identifier: MIT OR Apache-2.0

//! LG's second-screen API (SSAP), as verified on a webOS 22 TV by the Android
//! app: JSON over `wss://<tv>:3001` (the plain port 3000 is closed on current
//! firmware). The TV asks the user once to allow the sender and then hands out
//! a client key, which later connections present instead of prompting.
//!
//! TLS: webOS TVs present a certificate named "LGE TV SSG", issued by LG's
//! "LGE SSG Intermediate CA", with no host name or address in it. That
//! intermediate is the only trust anchor here, so the chain is verified in
//! full; a check of the subject's common name replaces the host name check,
//! which cannot work against these certificates. The CA is pinned rather than
//! the TV's own certificate because the leaf changed once between standby and
//! on.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use crate::{Error, Result};

/// The TLS port of the SSAP service.
pub const PORT: u16 = 3001;
/// The native receiver's app id.
pub const NATIVE_RECEIVER: &str = "app.kastio.receiver.native";
/// The web receiver's app id.
pub const WEB_RECEIVER: &str = "app.kastio.receiver";
/// The TV's home screen.
pub const HOME: &str = "com.webos.app.home";

const LIST_LAUNCH_POINTS: &str = "ssap://com.webos.applicationManager/listLaunchPoints";
const FOREGROUND_APP: &str = "ssap://com.webos.applicationManager/getForegroundAppInfo";
const LAUNCH: &str = "ssap://system.launcher/launch";

const REGISTER_ID: &str = "register_0";
/// The common name every webOS TV's SSAP certificate carries.
pub const TV_COMMON_NAME: &str = "LGE TV SSG";
const CA_PEM: &[u8] = include_bytes!("lg-ssg-intermediate.pem");

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the user has to accept the prompt on the TV.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60);
/// SSAP messages are small; launch point lists with icons reach a few hundred KB.
const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// Who the sender says it is in the TV's prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// Reverse-DNS id of the sending app.
    pub id: String,
    /// Its version string.
    pub version: String,
}

/// The manifest the TV shows in its prompt, with the calls the sender may make.
fn manifest(app: &App) -> Value {
    json!({
        "manifestVersion": 1,
        "appVersion": app.version,
        "appId": app.id,
        "vendorId": "kastio",
        "localizedAppNames": { "": "Kastio" },
        "permissions": ["LAUNCH", "READ_INSTALLED_APPS", "READ_RUNNING_APPS"],
    })
}

/// The `register` message; with a known `client_key` the TV does not prompt.
#[must_use]
pub fn register_message(app: &App, client_key: Option<&str>) -> String {
    let mut payload = json!({
        "forcePairing": false,
        "pairingType": "PROMPT",
        "manifest": manifest(app),
    });
    if let (Some(key), Some(map)) = (client_key, payload.as_object_mut()) {
        map.insert("client-key".into(), key.into());
    }
    json!({ "type": "register", "id": REGISTER_ID, "payload": payload }).to_string()
}

/// A `request` message.
#[must_use]
pub fn request_message(id: &str, uri: &str, payload: Option<&Value>) -> String {
    let mut message = json!({ "type": "request", "id": id, "uri": uri });
    if let (Some(payload), Some(map)) = (payload, message.as_object_mut()) {
        map.insert("payload".into(), payload.clone());
    }
    message.to_string()
}

/// The payload of a launch request.
#[must_use]
pub fn launch_payload(app_id: &str, params: Option<&Value>) -> Value {
    let mut payload = json!({ "id": app_id });
    if let (Some(params), Some(map)) = (params, payload.as_object_mut()) {
        map.insert("params".into(), params.clone());
    }
    payload
}

/// One step of registration, read from a message with the register id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisterStep {
    /// The TV is showing its prompt; the user must accept with the remote.
    Prompting,
    /// Allowed; keep the key for next time.
    Registered(String),
    /// The TV or the user said no.
    Refused(String),
    /// Not about registration, or an acknowledgement without news.
    Other,
}

/// Classifies one message from the TV during registration.
#[must_use]
pub fn register_step(message: &Value) -> RegisterStep {
    if message.get("id").and_then(Value::as_str) != Some(REGISTER_ID) {
        return RegisterStep::Other;
    }
    let payload = message.get("payload");
    match message.get("type").and_then(Value::as_str) {
        Some("registered") => payload
            .and_then(|p| p.get("client-key"))
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            .map_or_else(
                || RegisterStep::Refused("registered without a client key".into()),
                |k| RegisterStep::Registered(k.to_owned()),
            ),
        Some("error") => RegisterStep::Refused(
            message
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("refused")
                .to_owned(),
        ),
        Some("response")
            if payload
                .and_then(|p| p.get("pairingType"))
                .and_then(Value::as_str)
                == Some("PROMPT") =>
        {
            RegisterStep::Prompting
        }
        _ => RegisterStep::Other,
    }
}

/// The receiver to launch: the native one when installed, else the web one.
#[must_use]
pub fn pick_receiver(launch_points: &Value) -> Option<&'static str> {
    let points = launch_points.get("launchPoints")?.as_array()?;
    let installed = |id: &str| {
        points
            .iter()
            .any(|p| p.get("id").and_then(Value::as_str) == Some(id))
    };
    [NATIVE_RECEIVER, WEB_RECEIVER]
        .into_iter()
        .find(|id| installed(id))
}

/// True for apps worth switching back to when the cast ends.
#[must_use]
pub fn is_restorable(app_id: Option<&str>) -> bool {
    app_id.is_some_and(|id| !id.is_empty() && ![HOME, NATIVE_RECEIVER, WEB_RECEIVER].contains(&id))
}

/// Accepts only certificates that chain to LG's SSAP intermediate CA and are
/// named like a TV's.
#[derive(Debug)]
struct LgTvVerifier {
    ca: CertificateDer<'static>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl LgTvVerifier {
    fn new(provider: &CryptoProvider) -> Result<Self> {
        let ca = CertificateDer::from_pem_slice(CA_PEM)
            .map_err(|_| Error::Tls("the pinned LG CA does not parse".into()))?;
        Ok(Self {
            ca,
            algorithms: provider.signature_verification_algorithms,
        })
    }

    fn verify(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> std::result::Result<(), rustls::Error> {
        let anchor = webpki::anchor_from_trusted_cert(&self.ca)
            .map_err(|e| rustls::Error::General(format!("pinned CA: {e}")))?;
        let leaf = webpki::EndEntityCert::try_from(end_entity)
            .map_err(|e| rustls::Error::General(format!("TV certificate: {e}")))?;
        leaf.verify_for_usage(
            self.algorithms.all,
            &[anchor],
            intermediates,
            now,
            webpki::KeyUsage::server_auth(),
            None,
            None,
        )
        .map_err(|e| rustls::Error::General(format!("TV certificate not trusted: {e}")))?;
        if subject_common_names(end_entity).any(|cn| cn == TV_COMMON_NAME.as_bytes()) {
            Ok(())
        } else {
            Err(rustls::Error::General("not an LG TV certificate".into()))
        }
    }
}

impl ServerCertVerifier for LgTvVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        self.verify(end_entity, intermediates, now)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Reads one DER tag-length-value; returns (tag, contents, rest).
fn der_next(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 || rest.len() < count {
            return None;
        }
        let (digits, rest) = rest.split_at(count);
        let length = digits
            .iter()
            .fold(0usize, |n, &d| (n << 8) | usize::from(d));
        (length, rest)
    };
    (rest.len() >= length).then(|| (tag, &rest[..length], &rest[length..]))
}

/// The values of every common name (OID 2.5.4.3) in a certificate's subject.
/// Empty for anything that is not a well-formed X.509 certificate.
fn subject_common_names<'a>(cert: &'a [u8]) -> impl Iterator<Item = &'a [u8]> + 'a {
    const SEQUENCE: u8 = 0x30;
    const SET: u8 = 0x31;
    const VERSION: u8 = 0xa0;
    const CN_OID: [u8; 3] = [0x55, 0x04, 0x03];
    let subject = (|| {
        let (SEQUENCE, certificate, _) = der_next(cert)? else {
            return None;
        };
        let (SEQUENCE, tbs, _) = der_next(certificate)? else {
            return None;
        };
        let mut rest = tbs;
        if rest.first() == Some(&VERSION) {
            rest = der_next(rest)?.2;
        }
        // serial, signature algorithm, issuer, validity, then subject.
        for _ in 0..4 {
            rest = der_next(rest)?.2;
        }
        let (SEQUENCE, subject, _) = der_next(rest)? else {
            return None;
        };
        Some(subject)
    })()
    .unwrap_or_default();
    std::iter::successors(der_next(subject), |&(_, _, rest)| der_next(rest))
        .filter(|&(tag, _, _)| tag == SET)
        .filter_map(|(_, rdn, _)| {
            let (_, attribute, _) = der_next(rdn)?;
            let (_, oid, value) = der_next(attribute)?;
            (oid == CN_OID).then_some(())?;
            Some(der_next(value)?.1)
        })
}

type Socket = WebSocketStream<TlsStream<TcpStream>>;

/// One SSAP connection to a TV.
pub struct SsapClient {
    ws: Socket,
    next_id: u64,
    reply_timeout: Duration,
}

impl SsapClient {
    /// Opens TLS and the WebSocket to the TV at `host`.
    pub async fn connect(host: IpAddr) -> Result<Self> {
        Self::connect_to(SocketAddr::new(host, PORT)).await
    }

    async fn connect_to(addr: SocketAddr) -> Result<Self> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = Arc::new(LgTvVerifier::new(&provider)?);
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| Error::Tls(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        let open = async {
            let tcp = TcpStream::connect(addr).await?;
            tcp.set_nodelay(true)?;
            let name = ServerName::IpAddress(addr.ip().into());
            let tls = TlsConnector::from(Arc::new(config))
                .connect(name, tcp)
                .await
                .map_err(|e| Error::Tls(e.to_string()))?;
            let ws_config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
                .max_message_size(Some(MAX_MESSAGE_BYTES))
                .max_frame_size(Some(MAX_MESSAGE_BYTES));
            let (ws, _) = tokio_tungstenite::client_async_with_config(
                format!("wss://{addr}"),
                tls,
                Some(ws_config),
            )
            .await
            .map_err(|e| Error::Tls(format!("websocket: {e}")))?;
            Ok::<_, Error>(ws)
        };
        let ws = tokio::time::timeout(CONNECT_TIMEOUT, open)
            .await
            .map_err(|_| Error::Timeout)??;
        Ok(Self {
            ws,
            next_id: 1,
            reply_timeout: REPLY_TIMEOUT,
        })
    }

    /// Registers, prompting on the TV when `client_key` is `None` or no longer
    /// accepted; `on_prompt` runs once the TV shows its prompt. Returns the
    /// client key to keep for next time.
    pub async fn register(
        &mut self,
        app: &App,
        client_key: Option<&str>,
        mut on_prompt: impl FnMut(),
    ) -> Result<String> {
        self.send(register_message(app, client_key)).await?;
        loop {
            match register_step(&self.receive().await?) {
                RegisterStep::Prompting => {
                    on_prompt();
                    self.reply_timeout = PROMPT_TIMEOUT;
                }
                RegisterStep::Registered(key) => {
                    self.reply_timeout = REPLY_TIMEOUT;
                    return Ok(key);
                }
                RegisterStep::Refused(reason) => {
                    return Err(Error::Refused(format!(
                        "the TV did not allow Kastio: {reason}"
                    )));
                }
                RegisterStep::Other => {}
            }
        }
    }

    /// Sends a request and returns the reply's payload.
    pub async fn request(&mut self, uri: &str, payload: Option<&Value>) -> Result<Value> {
        let id = format!("req_{}", self.next_id);
        self.next_id += 1;
        self.send(request_message(&id, uri, payload)).await?;
        loop {
            let message = self.receive().await?;
            if message.get("id").and_then(Value::as_str) != Some(id.as_str()) {
                continue;
            }
            if message.get("type").and_then(Value::as_str) == Some("error") {
                let error = message.get("error").and_then(Value::as_str).unwrap_or("");
                return Err(Error::Refused(format!("{uri} failed: {error}")));
            }
            let reply = message.get("payload").cloned().unwrap_or_else(|| json!({}));
            if reply.get("returnValue").and_then(Value::as_bool) == Some(false) {
                let error = reply.get("errorText").and_then(Value::as_str).unwrap_or("");
                return Err(Error::Refused(format!("{uri} failed: {error}")));
            }
            return Ok(reply);
        }
    }

    /// The app in front on the TV.
    pub async fn foreground_app(&mut self) -> Result<Option<String>> {
        let reply = self.request(FOREGROUND_APP, None).await?;
        Ok(reply
            .get("appId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned))
    }

    /// The installed Kastio receiver to launch, native preferred.
    pub async fn receiver_id(&mut self) -> Result<Option<&'static str>> {
        Ok(pick_receiver(
            &self.request(LIST_LAUNCH_POINTS, None).await?,
        ))
    }

    /// Launches `app_id` with optional launch parameters.
    pub async fn launch(&mut self, app_id: &str, params: Option<&Value>) -> Result {
        self.request(LAUNCH, Some(&launch_payload(app_id, params)))
            .await?;
        Ok(())
    }

    /// Closes the connection politely.
    pub async fn close(mut self) {
        // Best effort: the TV may already have gone.
        let _ = self.ws.close(None).await;
    }

    async fn send(&mut self, text: String) -> Result {
        self.ws
            .send(Message::text(text))
            .await
            .map_err(|e| Error::Tls(format!("websocket: {e}")))
    }

    async fn receive(&mut self) -> Result<Value> {
        loop {
            let next = tokio::time::timeout(self.reply_timeout, self.ws.next())
                .await
                .map_err(|_| Error::Timeout)?;
            match next {
                Some(Ok(Message::Text(text))) => {
                    return serde_json::from_str(&text)
                        .map_err(|_| Error::BadReply("message from the TV is not JSON"));
                }
                Some(Ok(Message::Close(_))) | None => {
                    return Err(Error::BadReply("the TV closed the connection"));
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(Error::Tls(format!("websocket: {e}"))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        App {
            id: "app.kastio.desktop".into(),
            version: "0.1.0".into(),
        }
    }

    fn pem(text: &str) -> CertificateDer<'static> {
        CertificateDer::from_pem_slice(text.as_bytes()).expect("pem")
    }

    fn tv() -> CertificateDer<'static> {
        pem(include_str!("../testdata/lg-tv-ssg.pem"))
    }

    fn verifier() -> LgTvVerifier {
        LgTvVerifier::new(&rustls::crypto::ring::default_provider()).expect("verifier")
    }

    /// 2026-12-01, inside the TV certificate's validity.
    fn now() -> UnixTime {
        UnixTime::since_unix_epoch(Duration::from_secs(1_796_083_200))
    }

    #[test]
    fn verifier_trusts_the_tv_certificate_alone() {
        assert!(verifier().verify(&tv(), &[], now()).is_ok());
    }

    #[test]
    fn verifier_trusts_the_tv_chain_with_the_ca() {
        let ca = pem(std::str::from_utf8(CA_PEM).expect("utf8"));
        assert!(verifier().verify(&tv(), &[ca], now()).is_ok());
    }

    #[test]
    fn verifier_rejects_an_impostor_with_the_tv_name() {
        let impostor = pem(include_str!("../testdata/impostor-tv.pem"));
        assert!(verifier().verify(&impostor, &[], now()).is_err());
    }

    #[test]
    fn verifier_rejects_the_tv_certificate_after_it_expires() {
        let later = UnixTime::since_unix_epoch(Duration::from_secs(2_100_000_000));
        assert!(verifier().verify(&tv(), &[], later).is_err());
    }

    #[test]
    fn subject_common_names_reads_the_tv_name() {
        let tv = tv();
        let names: Vec<_> = subject_common_names(&tv).collect();
        assert_eq!(names, vec![TV_COMMON_NAME.as_bytes()]);
    }

    #[test]
    fn subject_common_names_reads_the_ca_subject_not_its_issuer() {
        let ca = pem(std::str::from_utf8(CA_PEM).expect("utf8"));
        let names: Vec<_> = subject_common_names(&ca).collect();
        assert_eq!(names, vec![b"LGE SSG Intermediate CA".as_slice()]);
    }

    #[test]
    fn subject_common_names_is_empty_for_garbage() {
        assert_eq!(subject_common_names(&[0x30, 0x82, 0xff]).count(), 0);
    }

    #[test]
    fn register_message_carries_a_known_key() {
        let message: Value =
            serde_json::from_str(&register_message(&app(), Some("k1"))).expect("json");
        assert_eq!(message["payload"]["client-key"], "k1");
    }

    #[test]
    fn register_message_without_a_key_prompts() {
        let message: Value = serde_json::from_str(&register_message(&app(), None)).expect("json");
        assert_eq!(
            (
                message["payload"].get("client-key"),
                &message["payload"]["pairingType"]
            ),
            (None, &json!("PROMPT"))
        );
    }

    #[test]
    fn register_message_asks_for_launch_permission() {
        let message: Value = serde_json::from_str(&register_message(&app(), None)).expect("json");
        let permissions = message["payload"]["manifest"]["permissions"]
            .as_array()
            .expect("array");
        assert!(permissions.contains(&json!("LAUNCH")));
    }

    #[test]
    fn launch_payload_nests_params() {
        let params = json!({ "uri": "cast://x" });
        assert_eq!(
            launch_payload(WEB_RECEIVER, Some(&params)),
            json!({ "id": WEB_RECEIVER, "params": { "uri": "cast://x" } })
        );
    }

    #[test]
    fn register_step_reads_a_prompt() {
        let message = json!({ "type": "response", "id": REGISTER_ID, "payload": { "pairingType": "PROMPT" } });
        assert_eq!(register_step(&message), RegisterStep::Prompting);
    }

    #[test]
    fn register_step_reads_the_client_key() {
        let message =
            json!({ "type": "registered", "id": REGISTER_ID, "payload": { "client-key": "abc" } });
        assert_eq!(
            register_step(&message),
            RegisterStep::Registered("abc".into())
        );
    }

    #[test]
    fn register_step_reads_a_refusal() {
        let message = json!({ "type": "error", "id": REGISTER_ID, "error": "403 denied" });
        assert_eq!(
            register_step(&message),
            RegisterStep::Refused("403 denied".into())
        );
    }

    #[test]
    fn register_step_ignores_other_ids() {
        let message =
            json!({ "type": "registered", "id": "req_1", "payload": { "client-key": "abc" } });
        assert_eq!(register_step(&message), RegisterStep::Other);
    }

    fn points(ids: &[&str]) -> Value {
        json!({ "launchPoints": ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>() })
    }

    #[test]
    fn pick_receiver_prefers_the_native_receiver() {
        assert_eq!(
            pick_receiver(&points(&[WEB_RECEIVER, NATIVE_RECEIVER])),
            Some(NATIVE_RECEIVER)
        );
    }

    #[test]
    fn pick_receiver_falls_back_to_the_web_receiver() {
        assert_eq!(
            pick_receiver(&points(&["netflix", WEB_RECEIVER])),
            Some(WEB_RECEIVER)
        );
    }

    #[test]
    fn pick_receiver_finds_nothing_without_a_receiver() {
        assert_eq!(pick_receiver(&points(&["netflix"])), None);
    }

    #[test]
    fn is_restorable_accepts_an_hdmi_input() {
        assert!(is_restorable(Some("com.webos.app.hdmi1")));
    }

    #[test]
    fn is_restorable_rejects_home_and_the_receivers() {
        assert!(
            ![
                Some(HOME),
                Some(NATIVE_RECEIVER),
                Some(WEB_RECEIVER),
                Some(""),
                None
            ]
            .into_iter()
            .any(is_restorable)
        );
    }
}
