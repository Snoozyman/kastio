// SPDX-License-Identifier: MIT OR Apache-2.0

//! Tokio WebSocket transport that drives the `kastio-proto` core.
//!
//! [`listen`] runs the listening side (usually the phone, a source) and
//! [`connect`] the dialing side (usually a sink); either role may take
//! either side (see [`listen_on`]). Both return a [`Handle`] for app calls and a
//! channel of [`Event`]s. Frames go straight into the core's send queue, and
//! the core hands a message to the socket only when it can be written at once,
//! so congestion control sees the real backlog.

#![forbid(unsafe_code)]

mod clock;
mod io;
pub mod uri;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use kastio_proto::control::Track;
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::{CallError, ReceiverReport, SessionStats};
use kastio_proto::{Config, Event, Flags, MessageType, Nonce, Pointer, Session, SessionId, Token};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};

pub use clock::now;

/// WebSocket path the listener serves.
pub const PATH: &str = "/cast/v1";
/// WebSocket subprotocol both sides must agree on.
pub const SUBPROTOCOL: &str = "cast.v1";
/// Socket send buffer. Bytes in the socket are invisible to congestion
/// control, so it stays small (see tools/netsim).
pub const SEND_BUFFER: usize = 32 * 1024;

/// A transport failure.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// Socket error.
    #[error("socket: {0}")]
    Io(#[from] std::io::Error),
    /// WebSocket handshake or framing error.
    #[error("websocket: {0}")]
    WebSocket(#[from] Box<tokio_tungstenite::tungstenite::Error>),
    /// The connect URI is not `cast://host:port?b=ws&s=<session id>`.
    #[error("bad connect uri: {0}")]
    BadUri(&'static str),
    /// The listener did not agree to the `cast.v1` subprotocol.
    #[error("peer did not accept subprotocol cast.v1")]
    Subprotocol,
    /// The system random source failed.
    #[error("no system randomness")]
    Random,
}

/// An app call that could not be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HandleError {
    /// No peer has connected yet.
    #[error("no peer connected yet")]
    NotConnected,
    /// The core refused the call.
    #[error(transparent)]
    Call(#[from] CallError),
}

#[derive(Debug, Default)]
struct Shared {
    session: Option<Session>,
    stop: bool,
}

#[derive(Debug)]
struct Inner {
    shared: Mutex<Shared>,
    wake: Notify,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        // A panic while holding the lock leaves plain data behind; keep going.
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// App-side handle to one session. Cheap to clone; any thread may use it.
#[derive(Debug, Clone)]
pub struct Handle {
    inner: Arc<Inner>,
    local_addr: SocketAddr,
}

impl Handle {
    /// Source: queues one encoded frame or configuration. `pts_us` must be on
    /// the [`now`] clock.
    ///
    /// # Errors
    ///
    /// Returns [`HandleError`] if no peer is connected or the core refuses.
    pub fn send_frame(
        &self,
        track: u8,
        flags: Flags,
        pts_us: u64,
        payload: &[u8],
    ) -> Result<(), HandleError> {
        self.with_session(|s| s.send_frame(track, flags, pts_us, payload, now()))
    }

    /// Sink: decoders are set up for `select_id`.
    ///
    /// # Errors
    ///
    /// Returns [`HandleError`] if no peer is connected or the core refuses.
    pub fn ready(&self, select_id: u64) -> Result<(), HandleError> {
        self.with_session(|s| s.ready(select_id, now()))
    }

    /// Sink: sends one pointer event to the source, which replays it.
    ///
    /// # Errors
    ///
    /// Returns [`HandleError`] if no peer is connected, the session is not
    /// streaming, or the source takes no input.
    pub fn send_input(&self, pointer: &Pointer) -> Result<(), HandleError> {
        self.with_session(|s| s.send_input(pointer, now()))
    }

    /// Sink: decoder figures for the next `stats` report, sent every 200 ms
    /// once both peers list the stats feature.
    ///
    /// # Errors
    ///
    /// Returns [`HandleError::NotConnected`] before a peer connects.
    pub fn set_receiver_report(&self, report: ReceiverReport) -> Result<(), HandleError> {
        self.with_session(|s| {
            s.set_receiver_report(report);
            Ok(())
        })
    }

    /// Source: renegotiates during the session with new capabilities, for
    /// example a new screen shape after rotation; see
    /// [`Session::reselect`](kastio_proto::Session::reselect).
    ///
    /// # Errors
    ///
    /// Returns [`HandleError`] if no peer is connected, the session is not
    /// streaming, or the sink supports nothing in `capabilities`.
    pub fn reselect(&self, capabilities: Capabilities) -> Result<(), HandleError> {
        self.with_session(|s| s.reselect(capabilities))
    }

    /// Ends the session with `bye`, or stops listening if no peer came.
    pub fn close(&self, reason: Option<String>) {
        {
            let mut shared = self.inner.lock();
            shared.stop = true;
            if let Some(session) = shared.session.as_mut() {
                session.close(reason);
            }
        }
        self.inner.wake.notify_one();
    }

    /// Current counters; zero before a peer connects.
    #[must_use]
    pub fn stats(&self) -> SessionStats {
        self.inner
            .lock()
            .session
            .as_ref()
            .map(|s| s.stats(now()))
            .unwrap_or_default()
    }

    /// The message type of `track` in the current `select`, once known.
    #[must_use]
    pub fn selected_kind(&self, track: u8) -> Option<MessageType> {
        let shared = self.inner.lock();
        let select = shared.session.as_ref()?.selected()?;
        select
            .tracks
            .iter()
            .find(|t| t.id() == track)
            .map(|t| match t {
                Track::Video(_) => MessageType::Video,
                Track::Audio(_) => MessageType::Audio,
            })
    }

    /// Port the listener is bound to, or the local port of a dialed
    /// connection.
    #[must_use]
    pub const fn local_port(&self) -> u16 {
        self.local_addr.port()
    }

    /// Address the listener is bound to, or the local end of a dialed
    /// connection.
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    fn with_session<T>(
        &self,
        call: impl FnOnce(&mut Session) -> Result<T, CallError>,
    ) -> Result<T, HandleError> {
        let result = {
            let mut shared = self.inner.lock();
            let session = shared.session.as_mut().ok_or(HandleError::NotConnected)?;
            call(session)?
        };
        self.inner.wake.notify_one();
        Ok(result)
    }
}

/// Receives what the app must act on. Ends after [`Event::Closed`].
pub type Events = mpsc::UnboundedReceiver<Event>;

fn new_inner() -> Arc<Inner> {
    Arc::new(Inner {
        shared: Mutex::new(Shared::default()),
        wake: Notify::new(),
    })
}

/// Listens on `port` (0 picks one) on all IPv4 interfaces and serves the
/// first peer that opens `/cast/v1` with subprotocol `cast.v1`. Usually the
/// source; see [`listen_on`].
///
/// Must be called within a Tokio runtime; the session runs on it.
///
/// # Errors
///
/// Returns [`TransportError::Io`] if the port cannot be bound.
pub async fn listen(config: Config, port: u16) -> Result<(Handle, Events), TransportError> {
    listen_on(config, SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))).await
}

/// Listens on `addr` and serves the first peer that opens `/cast/v1`.
///
/// Either media role may listen (spec: "Listener and dialer"). A sink that
/// is reached through a USB port forward binds loopback, so only the
/// forward can reach it.
///
/// Must be called within a Tokio runtime; the session runs on it.
///
/// # Errors
///
/// Returns [`TransportError::Io`] if the address cannot be bound.
pub async fn listen_on(
    config: Config,
    addr: SocketAddr,
) -> Result<(Handle, Events), TransportError> {
    let listener = TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;
    let inner = new_inner();
    let (events_tx, events) = mpsc::unbounded_channel();
    tokio::spawn(io::serve(listener, config, Arc::clone(&inner), events_tx));
    Ok((Handle { inner, local_addr }, events))
}

/// Dials a `cast://` connect URI. Usually the sink; a source dials a sink
/// that listens, as over USB.
///
/// # Errors
///
/// Returns [`TransportError`] if the URI is malformed, the connection fails,
/// or the listener does not speak `cast.v1`.
pub async fn connect(
    connect_uri: &str,
    config: Config,
) -> Result<(Handle, Events), TransportError> {
    let target = uri::parse(connect_uri)?;
    let tcp = TcpStream::connect((target.host.as_str(), target.port)).await?;
    let local_addr = tcp.local_addr()?;
    let ws = io::client_handshake(tcp, &target).await?;
    let inner = new_inner();
    inner.lock().session = Some(Session::new(config, now()));
    let (events_tx, events) = mpsc::unbounded_channel();
    tokio::spawn(io::run(ws, Arc::clone(&inner), events_tx));
    Ok((Handle { inner, local_addr }, events))
}

/// 16 fresh random bytes for `hello`.
///
/// # Errors
///
/// Returns [`TransportError::Random`] if the system has no randomness.
pub fn random_nonce() -> Result<Nonce, TransportError> {
    random::<16>().map(Nonce::from_bytes)
}

/// A fresh 32-byte pairing token.
///
/// # Errors
///
/// Returns [`TransportError::Random`] if the system has no randomness.
pub fn random_token() -> Result<Token, TransportError> {
    random::<32>().map(Token::from_bytes)
}

/// A fresh one-time session id.
///
/// # Errors
///
/// Returns [`TransportError::Random`] if the system has no randomness.
pub fn random_session_id() -> Result<SessionId, TransportError> {
    random::<16>().map(SessionId::from_bytes)
}

fn random<const N: usize>() -> Result<[u8; N], TransportError> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|_| TransportError::Random)?;
    Ok(bytes)
}
