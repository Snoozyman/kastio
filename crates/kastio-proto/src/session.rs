// SPDX-License-Identiier: MIT OR Apache-2.0

//! The session state machine (spec: "Session lifecycle", "Security",
//! "Timing and A/V sync", "Errors and reconnection").
//!
//! A [`Session`] is driven entirely by its caller:
//!
//! - [`Session::handle_input`] with each received message and the time,
//! - [`Session::handle_timeout`] when [`Session::poll_timeout`] says so,
//! - [`Session::poll_transmit`] whenever the carrier can take more bytes,
//! - [`Session::poll_event`] to learn what the app must do.
//!
//! Time is a [`Duration`] since any fixed point the caller chooses. On the
//! source, media `pts` values must be on that same clock.

use core::time::Duration;
use std::collections::VecDeque;

use crate::auth::Transcript;
use crate::congestion::{Action, BitrateLimits, Controller};
use crate::control::{
    Auth, Bye, Control, ErrorMessage, Hello, Keyframe, Ping, Pong, Ready, Select, Stats, Track,
    TrackStats,
};
use crate::input::Pointer;
use crate::negotiate::{self, Capabilities, SelectParams};
use crate::wire::{Flags, Header, MessageType, encode_message};
use crate::{Nonce, PROTOCOL_VERSION, Role, SessionId, Token};

/// Time allowed in Connected and in Authenticating.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// Time allowed in Negotiating.
pub const NEGOTIATE_TIMEOUT: Duration = Duration::from_secs(5);
/// Silence after which a streaming session is dead.
pub const SILENCE_TIMEOUT: Duration = Duration::from_secs(3);
/// Interval between `ping` messages.
pub const PING_INTERVAL: Duration = Duration::from_secs(1);
/// Interval between `stats` reports from the sink.
pub const STATS_INTERVAL: Duration = Duration::from_millis(200);
/// Minimum time between two keyframe requests the source passes on.
pub const KEYFRAME_INTERVAL: Duration = Duration::from_millis(500);

/// Feature name that enables `stats` reports.
pub const FEATURE_STATS: &str = "stats";

/// Feature name that enables the input back-channel (spec: "Input back-channel").
pub const FEATURE_INPUT: &str = "input";

/// Spec error codes.
pub mod code {
    /// No protocol version in common.
    pub const VERSION: u64 = 1000;
    /// Authentication failed or session id unknown.
    pub const AUTH: u64 = 1001;
    /// No codec or resolution both sides support.
    pub const NO_CONFIG: u64 = 1002;
    /// Malformed header, oversized message or message out of order.
    pub const PROTOCOL: u64 = 1003;
}

/// Everything a session needs to start.
#[derive(Debug, Clone)]
pub struct Config {
    /// This endpoint's media role.
    pub role: Role,
    /// Device name sent in `hello`, at most 64 characters.
    pub name: String,
    /// Pairing token shared out of band.
    pub token: Token,
    /// Session id from the connect URI.
    pub session: SessionId,
    /// 16 fresh random bytes from the caller.
    pub nonce: Nonce,
    /// Source: configurations the encoder can produce. Sink: what it decodes.
    pub capabilities: Capabilities,
    /// Optional features to advertise, such as `stats`.
    pub features: Vec<String>,
    /// Source only: video bitrate bounds.
    pub bitrate: BitrateLimits,
    /// Source only: audio bitrate in bits per second.
    pub audio_bitrate: u32,
    /// Source only: playout delay to suggest in `select`, in milliseconds.
    pub target_delay_ms: u64,
}

/// The states every session goes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    /// Carrier open, waiting for the peer's `hello`.
    Connected,
    /// Waiting for the peer's `auth`.
    Authenticating,
    /// Waiting for `select` (sink) or `ready` (source).
    Negotiating,
    /// Media flows.
    Streaming,
    /// Over; the caller closes the carrier once nothing is left to send.
    Closed,
}

/// Why a session closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    /// The peer sent `bye`.
    PeerBye(Option<String>),
    /// The peer sent a fatal `error`.
    PeerError(ErrorMessage),
    /// This side detected a fatal error and sent it.
    LocalError(ErrorMessage),
    /// No message from the peer for 3 s while streaming.
    Silence,
    /// The app called [`Session::close`].
    LocalClose,
    /// The carrier closed without `bye`. The MVP does not resume, so this
    /// ends the session.
    CarrierClosed,
}

/// Something the app must act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The session moved to a new state.
    StateChanged(State),
    /// The peer's `hello` was accepted.
    PeerHello {
        /// Peer's device name.
        name: String,
    },
    /// The `select` in force. Sink: set up decoders for it, then call
    /// [`Session::ready`]. Source: configure the encoders to match it.
    Select(Select),
    /// Sink: a media message to decode.
    Frame {
        /// The message header.
        header: Header,
        /// The encoded access unit or configuration.
        payload: Vec<u8>,
        /// When to render it, on the caller's clock, once the clock offset is
        /// known.
        render_at: Option<Duration>,
    },
    /// Source: encode a keyframe on this track.
    KeyframeRequest {
        /// Track id.
        track: u8,
    },
    /// Source: set the encoder to this bitrate.
    Bitrate {
        /// Track id.
        track: u8,
        /// Bits per second.
        bits_per_second: u32,
    },
    /// Source: the sink's latest report.
    Stats(Stats),
    /// Source: the sink's pointer event, to replay on the shared screen.
    Input(Pointer),
    /// The peer reported a non-fatal error.
    PeerError(ErrorMessage),
    /// The session is over.
    Closed(CloseReason),
}

/// An API call that the session cannot accept now.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    /// The call is not valid in the current state or role.
    #[error("not allowed in state {0:?}")]
    State(State),
    /// The track id is not in the current `select`.
    #[error("track {0} is not in the current select")]
    UnknownTrack(u8),
    /// The first video message must carry CONFIG.
    #[error("send CONFIG on track {0} before any frame")]
    ConfigFirst(u8),
    /// `ready` names a `selectId` other than the pending one.
    #[error("select {0} is not the pending select")]
    StaleSelect(u64),
    /// The message would exceed 4 MiB.
    #[error("frame too large")]
    TooLarge,
    /// No configuration both sides support.
    #[error("no common configuration: {0}")]
    NoConfig(String),
    /// The peer did not list the `input` feature.
    #[error("the peer takes no input")]
    NoInput,
}

/// Numbers for [`Session::stats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionStats {
    /// Current video bitrate target (source).
    pub bitrate: u32,
    /// Age of the oldest queued media message (source).
    pub send_queue: Duration,
    /// Lowest measured round trip, once known.
    pub rtt: Option<Duration>,
    /// Latest end-to-end latency the sink reported (source).
    pub latency_ms: u64,
    /// Media messages handed to the carrier.
    pub frames_sent: u64,
    /// Media messages dropped by congestion control or while waiting for KEY.
    pub frames_dropped: u64,
    /// Media messages received (sink).
    pub frames_received: u64,
}

/// What the sink app reports about its decoders, sent in `stats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReceiverReport {
    /// Media buffered ahead of playout, in milliseconds.
    pub buffer_ms: u64,
    /// Time to decode one frame, in milliseconds.
    pub decode_ms: u64,
    /// Measured end-to-end latency, in milliseconds.
    pub latency_ms: u64,
}

#[derive(Debug)]
struct QueuedMedia {
    bytes: Vec<u8>,
    kind: MessageType,
    flags: Flags,
    enqueued: Duration,
}

#[derive(Debug, Default)]
struct TrackState {
    kind: Option<MessageType>,
    /// Next seq to send (source) or expected (sink).
    next_seq: Option<u32>,
    /// Source: CONFIG seen. Sink: unused.
    configured: bool,
    /// Drop non-KEY video until the next KEY.
    awaiting_key: bool,
    decoded: u64,
    skipped: u64,
    last_seq: u32,
}

/// Lowest-RTT clock sample: `offset` is the peer clock minus ours.
#[derive(Debug, Clone, Copy)]
struct ClockSample {
    rtt: Duration,
    offset_us: i64,
}

/// One protocol session, source or sink.
#[derive(Debug)]
pub struct Session {
    config: Config,
    state: State,
    entered: Duration,
    last_rx: Duration,
    peer: Option<Hello>,
    select: Option<Select>,
    /// Indexed by track id, so always 256 entries.
    tracks: Box<[TrackState]>,
    control_out: VecDeque<Vec<u8>>,
    media_out: VecDeque<QueuedMedia>,
    events: VecDeque<Event>,
    congestion: Controller,
    next_ping: Option<Duration>,
    ping_id: u64,
    next_stats: Option<Duration>,
    clock: Option<ClockSample>,
    last_keyframe: Option<Duration>,
    /// Time of the last congestion drop while messages queued before it
    /// (audio and CONFIG, which are never dropped) are still waiting.
    drop_epoch: Option<Duration>,
    report: ReceiverReport,
    stats: SessionStats,
    stats_enabled: bool,
    /// Both sides list [`FEATURE_INPUT`].
    input_enabled: bool,
    /// Sink: `seq` of the next input message.
    input_seq: u32,
}

impl Session {
    /// Starts a session on a freshly opened carrier and queues `hello`.
    #[must_use]
    pub fn new(config: Config, now: Duration) -> Self {
        let congestion = Controller::new(config.bitrate);
        let mut session = Self {
            state: State::Connected,
            entered: now,
            last_rx: now,
            peer: None,
            select: None,
            tracks: (0..=u8::MAX).map(|_| TrackState::default()).collect(),
            control_out: VecDeque::new(),
            media_out: VecDeque::new(),
            events: VecDeque::new(),
            congestion,
            next_ping: None,
            ping_id: 0,
            next_stats: None,
            clock: None,
            last_keyframe: None,
            drop_epoch: None,
            report: ReceiverReport::default(),
            stats: SessionStats::default(),
            stats_enabled: false,
            input_enabled: false,
            input_seq: 0,
            config,
        };
        let hello = Control::Hello(Hello {
            ver: PROTOCOL_VERSION.to_owned(),
            role: session.config.role,
            name: session.config.name.clone(),
            nonce: session.config.nonce,
            session: session.config.session.clone(),
            video: session.config.capabilities.video.clone(),
            audio: session.config.capabilities.audio.clone(),
            features: session.config.features.clone(),
        });
        session.send_control(&hello);
        session
    }

    /// Current state.
    #[must_use]
    pub const fn state(&self) -> State {
        self.state
    }

    /// The `select` in force, once one has been sent or received.
    #[must_use]
    pub const fn selected(&self) -> Option<&Select> {
        self.select.as_ref()
    }

    /// Counters for monitoring.
    #[must_use]
    pub fn stats(&self, now: Duration) -> SessionStats {
        SessionStats {
            bitrate: self.congestion.bitrate(),
            send_queue: self.queue_age(now),
            rtt: self.clock.map(|c| c.rtt),
            ..self.stats
        }
    }

    /// True once closed and every queued message has been taken.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.state == State::Closed && self.control_out.is_empty() && self.media_out.is_empty()
    }

    /// True if a message is waiting for [`Session::poll_transmit`].
    #[must_use]
    pub fn has_transmit(&self) -> bool {
        !self.control_out.is_empty() || !self.media_out.is_empty()
    }

    /// The carrier closed or failed. Ends the session unless it already
    /// ended; nothing more can be sent.
    pub fn carrier_closed(&mut self) {
        self.control_out.clear();
        if self.state != State::Closed {
            self.close_with(CloseReason::CarrierClosed);
        }
    }

    /// Next thing the app must act on.
    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// Next message to write to the carrier. Call only when the carrier can
    /// take it: how long media waits here is the congestion signal.
    pub fn poll_transmit(&mut self, now: Duration) -> Option<Vec<u8>> {
        if let Some(bytes) = self.control_out.pop_front() {
            return Some(bytes);
        }
        let media = self.media_out.pop_front()?;
        self.stats.frames_sent += 1;
        self.sample_congestion(now);
        Some(media.bytes)
    }

    /// When [`Session::handle_timeout`] must next be called.
    #[must_use]
    pub fn poll_timeout(&self) -> Option<Duration> {
        let deadline = match self.state {
            State::Connected | State::Authenticating => Some(self.entered + HANDSHAKE_TIMEOUT),
            State::Negotiating => Some(self.entered + NEGOTIATE_TIMEOUT),
            State::Streaming => Some(self.last_rx + SILENCE_TIMEOUT),
            State::Closed => return None,
        };
        [deadline, self.next_ping, self.next_stats]
            .into_iter()
            .flatten()
            .min()
    }

    /// Acts on timers: state timeouts, heartbeat, stats, congestion.
    pub fn handle_timeout(&mut self, now: Duration) {
        match self.state {
            State::Closed => return,
            State::Connected | State::Authenticating if now >= self.entered + HANDSHAKE_TIMEOUT => {
                return self.fail(code::PROTOCOL, "handshake timed out");
            }
            State::Negotiating if now >= self.entered + NEGOTIATE_TIMEOUT => {
                return self.fail(code::PROTOCOL, "negotiation timed out");
            }
            State::Streaming if now >= self.last_rx + SILENCE_TIMEOUT => {
                // The peer is presumed gone: close without error or bye.
                return self.close_with(CloseReason::Silence);
            }
            _ => {}
        }
        if self.next_ping.is_some_and(|t| now >= t) {
            self.ping_id += 1;
            let ping = Control::Ping(Ping {
                id: self.ping_id,
                t0: micros(now),
            });
            self.send_control(&ping);
            self.next_ping = Some(now + PING_INTERVAL);
        }
        if self.next_stats.is_some_and(|t| now >= t) {
            self.send_stats();
            self.next_stats = Some(now + STATS_INTERVAL);
        }
        if self.config.role == Role::Source && self.state == State::Streaming {
            self.sample_congestion(now);
        }
    }

    /// Feeds one whole message received from the carrier.
    pub fn handle_input(&mut self, message: &[u8], now: Duration) {
        if self.state == State::Closed {
            return;
        }
        self.last_rx = now;
        let (header, payload) = match Header::decode(message) {
            Ok(parts) => parts,
            Err(e) => return self.fail(code::PROTOCOL, &e.to_string()),
        };
        match header.kind {
            MessageType::Control => match Control::from_json(payload) {
                Ok(control) => self.on_control(control, now),
                Err(e) => self.fail(code::PROTOCOL, &e.to_string()),
            },
            MessageType::Video | MessageType::Audio => self.on_media(header, payload, now),
            MessageType::Input => self.on_input(payload),
            MessageType::Other(_) => {}
        }
    }

    /// Sink: decoders are set up for `select_id`; start streaming.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] unless this is a sink in Negotiating with that
    /// `select` pending.
    pub fn ready(&mut self, select_id: u64, now: Duration) -> Result<(), CallError> {
        if self.config.role != Role::Sink
            || !matches!(self.state, State::Negotiating | State::Streaming)
        {
            return Err(CallError::State(self.state));
        }
        match &self.select {
            Some(s) if s.select_id == select_id => {}
            _ => return Err(CallError::StaleSelect(select_id)),
        }
        self.send_control(&Control::Ready(Ready { select_id }));
        // After a mid-session select the session never left Streaming.
        if self.state == State::Negotiating {
            self.enter(State::Streaming, now);
        }
        Ok(())
    }

    /// Source: renegotiates during the session with new capabilities, for
    /// example a new screen shape after rotation (spec: "Session
    /// lifecycle"). Sends a new `select` and stays in Streaming without
    /// waiting for `ready`; tracks whose configuration changed start over
    /// with CONFIG then KEY, the others carry on. Emits [`Event::Select`] so
    /// the encoders can be set up for it.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] unless this is a streaming source and the new
    /// capabilities have a configuration in common with the sink's; the
    /// current `select` then stays in force.
    pub fn reselect(&mut self, capabilities: Capabilities) -> Result<(), CallError> {
        if self.config.role != Role::Source || self.state != State::Streaming {
            return Err(CallError::State(self.state));
        }
        let (Some(peer), Some(old)) = (&self.peer, self.select.clone()) else {
            return Err(CallError::State(self.state));
        };
        let params = SelectParams {
            select_id: old.select_id + 1,
            video_bitrate: self.congestion.bitrate(),
            audio_bitrate: self.config.audio_bitrate,
            target_delay_ms: self.config.target_delay_ms,
        };
        let select = negotiate::choose(&capabilities, &peer.video, &peer.audio, params)
            .map_err(|e| CallError::NoConfig(e.to_string()))?;
        self.config.capabilities = capabilities;
        self.apply_reselect(&old, &select);
        self.send_control(&Control::Select(select.clone()));
        self.events.push_back(Event::Select(select.clone()));
        self.select = Some(select);
        Ok(())
    }

    /// Sink: decoder figures for the next `stats` report.
    pub const fn set_receiver_report(&mut self, report: ReceiverReport) {
        self.report = report;
    }

    /// Source: queues one encoded frame or configuration for sending.
    ///
    /// Video frames that congestion control has dropped, and non-KEY frames
    /// after a drop, are discarded here; their `seq` is still used up so the
    /// sink sees the gap.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] if not streaming, the track is unknown, video
    /// has had no CONFIG yet, or the message is too large.
    pub fn send_frame(
        &mut self,
        track: u8,
        flags: Flags,
        pts: u64,
        payload: &[u8],
        now: Duration,
    ) -> Result<(), CallError> {
        if self.config.role != Role::Source || self.state != State::Streaming {
            return Err(CallError::State(self.state));
        }
        let state = &mut self.tracks[usize::from(track)];
        let Some(kind) = state.kind else {
            return Err(CallError::UnknownTrack(track));
        };
        let is_config = flags.contains(Flags::CONFIG);
        if kind == MessageType::Video && !state.configured && !is_config {
            return Err(CallError::ConfigFirst(track));
        }
        let seq = state.next_seq.unwrap_or(0);
        let header = Header {
            kind,
            flags,
            track,
            seq,
            pts,
        };
        let bytes = encode_message(&header, payload).map_err(|_| CallError::TooLarge)?;
        state.next_seq = Some(seq.wrapping_add(1));
        if is_config {
            state.configured = true;
        } else if flags.contains(Flags::KEY) {
            state.awaiting_key = false;
        } else if state.awaiting_key {
            self.stats.frames_dropped += 1;
            return Ok(());
        }
        self.media_out.push_back(QueuedMedia {
            bytes,
            kind,
            flags,
            enqueued: now,
        });
        self.sample_congestion(now);
        Ok(())
    }

    /// Sink: asks the source for a new KEY frame on `track`, for example to
    /// jump to the live edge. The source passes requests on at most every
    /// 500 ms.
    ///
    /// # Errors
    ///
    /// Returns [`CallError`] unless this is a streaming sink and `track` is a
    /// video track of the current `select`.
    pub fn request_keyframe(&mut self, track: u8) -> Result<(), CallError> {
        if self.config.role != Role::Sink || self.state != State::Streaming {
            return Err(CallError::State(self.state));
        }
        if self.tracks[usize::from(track)].kind != Some(MessageType::Video) {
            return Err(CallError::UnknownTrack(track));
        }
        self.send_control(&Control::Keyframe(Keyframe { track }));
        Ok(())
    }

    /// Whether both sides listed [`FEATURE_INPUT`], so the sink may send
    /// pointer events.
    #[must_use]
    pub const fn input_enabled(&self) -> bool {
        self.input_enabled
    }

    /// Sink: sends one pointer event that happened at `now`.
    ///
    /// # Errors
    ///
    /// [`CallError::State`] unless this is a streaming sink, and
    /// [`CallError::NoInput`] unless both sides listed [`FEATURE_INPUT`].
    pub fn send_input(&mut self, pointer: &Pointer, now: Duration) -> Result<(), CallError> {
        if self.config.role != Role::Sink || self.state != State::Streaming {
            return Err(CallError::State(self.state));
        }
        if !self.input_enabled {
            return Err(CallError::NoInput);
        }
        let header = Header {
            kind: MessageType::Input,
            flags: Flags::NONE,
            track: 0,
            seq: self.input_seq,
            pts: micros(now),
        };
        self.input_seq = self.input_seq.wrapping_add(1);
        let message =
            encode_message(&header, &pointer.encode()).map_err(|_| CallError::TooLarge)?;
        self.control_out.push_back(message);
        Ok(())
    }

    /// Ends the session with `bye`.
    pub fn close(&mut self, reason: Option<String>) {
        if self.state == State::Closed {
            return;
        }
        self.send_control(&Control::Bye(Bye { reason }));
        self.close_with(CloseReason::LocalClose);
    }

    fn on_control(&mut self, control: Control, now: Duration) {
        match (self.state, control) {
            (_, Control::Unknown(_)) => {}
            (_, Control::Bye(bye)) => self.close_with(CloseReason::PeerBye(bye.reason)),
            (_, Control::Error(error)) if error.fatal => {
                self.close_with(CloseReason::PeerError(error));
            }
            (_, Control::Error(error)) => self.events.push_back(Event::PeerError(error)),
            (State::Connected, Control::Hello(hello)) => self.on_hello(hello, now),
            (State::Authenticating, Control::Auth(auth)) => self.on_auth(&auth, now),
            (State::Negotiating | State::Streaming, Control::Ping(ping)) => {
                let pong = Control::Pong(Pong {
                    id: ping.id,
                    t0: ping.t0,
                    t1: micros(now),
                });
                self.send_control(&pong);
            }
            (State::Negotiating | State::Streaming, Control::Pong(pong)) => {
                self.on_pong(pong, now);
            }
            (State::Negotiating | State::Streaming, Control::Select(select))
                if self.config.role == Role::Sink =>
            {
                self.on_select(select);
            }
            (State::Negotiating, Control::Ready(ready)) if self.config.role == Role::Source => {
                if self
                    .select
                    .as_ref()
                    .is_some_and(|s| s.select_id == ready.select_id)
                {
                    self.start_streaming(now);
                }
            }
            (State::Streaming, Control::Ready(_)) if self.config.role == Role::Source => {}
            (State::Streaming, Control::Stats(stats)) if self.config.role == Role::Source => {
                self.stats.latency_ms = stats.latency_ms;
                self.events.push_back(Event::Stats(stats));
            }
            (State::Streaming, Control::Keyframe(Keyframe { track }))
                if self.config.role == Role::Source =>
            {
                self.on_keyframe_request(track, now);
            }
            (state, control) => {
                let message = format!("{} not accepted in {state:?}", name_of(&control));
                self.fail(code::PROTOCOL, &message);
            }
        }
    }

    fn on_hello(&mut self, hello: Hello, now: Duration) {
        let ours = PROTOCOL_VERSION.split_once('.').map(|(major, _)| major);
        let Some((major, _)) = hello.version() else {
            return self.fail(code::PROTOCOL, "malformed ver");
        };
        if ours != Some(major.to_string().as_str()) {
            return self.fail(code::VERSION, "no protocol version in common");
        }
        if hello.role != self.config.role.peer() {
            return self.fail(code::PROTOCOL, "both sides have the same role");
        }
        if hello.session != self.config.session {
            return self.fail(code::AUTH, "unknown session id");
        }
        let has = |features: &[String], name: &str| features.iter().any(|f| f == name);
        self.stats_enabled =
            has(&hello.features, FEATURE_STATS) && has(&self.config.features, FEATURE_STATS);
        self.input_enabled =
            has(&hello.features, FEATURE_INPUT) && has(&self.config.features, FEATURE_INPUT);
        self.events.push_back(Event::PeerHello {
            name: hello.name.clone(),
        });
        self.peer = Some(hello);
        self.enter(State::Authenticating, now);
        let mac = self.transcript_mac(self.config.role);
        if let Some(mac) = mac {
            self.send_control(&Control::Auth(Auth { mac }));
        }
    }

    fn on_auth(&mut self, auth: &Auth, now: Duration) {
        let Some(peer) = &self.peer else {
            return self.fail(code::PROTOCOL, "auth before hello");
        };
        let (source, sink) = match self.config.role {
            Role::Source => (&self.config.nonce, &peer.nonce),
            Role::Sink => (&peer.nonce, &self.config.nonce),
        };
        let transcript = Transcript {
            source_nonce: source,
            sink_nonce: sink,
            session: &self.config.session,
        };
        if !transcript.verify(&self.config.token, peer.role, &auth.mac) {
            return self.fail(code::AUTH, "authentication failed");
        }
        self.enter(State::Negotiating, now);
        self.next_ping = Some(now);
        if self.config.role == Role::Source {
            self.send_select();
        }
    }

    fn send_select(&mut self) {
        let Some(peer) = &self.peer else {
            return self.fail(code::PROTOCOL, "select before hello");
        };
        let params = SelectParams {
            select_id: 1,
            video_bitrate: self.congestion.bitrate(),
            audio_bitrate: self.config.audio_bitrate,
            target_delay_ms: self.config.target_delay_ms,
        };
        match negotiate::choose(&self.config.capabilities, &peer.video, &peer.audio, params) {
            Ok(select) => {
                self.apply_select(&select);
                self.send_control(&Control::Select(select.clone()));
                // The encoder must produce what the sink was promised.
                self.events.push_back(Event::Select(select.clone()));
                self.select = Some(select);
            }
            Err(e) => self.fail(code::NO_CONFIG, &e.to_string()),
        }
    }

    fn on_select(&mut self, select: Select) {
        match self.select.clone() {
            None => self.apply_select(&select),
            // Mid-session: the source does not wait for ready, so neither do we.
            Some(old) if self.state == State::Streaming && select.select_id > old.select_id => {
                self.apply_reselect(&old, &select);
            }
            Some(_) => return self.fail(code::PROTOCOL, "select out of order"),
        }
        self.select = Some(select.clone());
        self.events.push_back(Event::Select(select));
    }

    /// A mid-session select: a track whose configuration changed waits for
    /// CONFIG and KEY again; its `seq` and counters carry on. Tracks that are
    /// gone are forgotten, unchanged ones are left alone.
    fn apply_reselect(&mut self, old: &Select, new: &Select) {
        for track in &old.tracks {
            if !new.tracks.iter().any(|t| t.id() == track.id()) {
                self.tracks[usize::from(track.id())] = TrackState::default();
            }
        }
        for track in &new.tracks {
            if old.tracks.contains(track) {
                continue;
            }
            let state = &mut self.tracks[usize::from(track.id())];
            state.kind = Some(match track {
                Track::Video(_) => MessageType::Video,
                Track::Audio(_) => MessageType::Audio,
            });
            state.configured = false;
            state.awaiting_key = matches!(track, Track::Video(_));
        }
    }

    fn apply_select(&mut self, select: &Select) {
        for track in &select.tracks {
            let state = &mut self.tracks[usize::from(track.id())];
            *state = TrackState {
                kind: Some(match track {
                    Track::Video(_) => MessageType::Video,
                    Track::Audio(_) => MessageType::Audio,
                }),
                // The sink waits for the first KEY on video.
                awaiting_key: matches!(track, Track::Video(_)),
                ..TrackState::default()
            };
        }
    }

    fn start_streaming(&mut self, now: Duration) {
        self.enter(State::Streaming, now);
        for (id, track) in self.tracks.iter_mut().enumerate() {
            // A fresh session has nothing to wait for on the sending side.
            track.awaiting_key = false;
            if track.kind == Some(MessageType::Video) {
                let id = u8::try_from(id).unwrap_or_default();
                self.events.push_back(Event::Bitrate {
                    track: id,
                    bits_per_second: self.congestion.bitrate(),
                });
                self.events.push_back(Event::KeyframeRequest { track: id });
            }
        }
    }

    fn on_pong(&mut self, pong: Pong, now: Duration) {
        let now_us = micros(now);
        let Some(rtt_us) = now_us.checked_sub(pong.t0) else {
            return;
        };
        let rtt = Duration::from_micros(rtt_us);
        if self.clock.is_some_and(|c| c.rtt <= rtt) {
            return;
        }
        // Peer clock at our `now`: t1 + rtt/2. All values are below 2^53.
        let peer_now = i128::from(pong.t1) + i128::from(rtt_us / 2);
        let offset = peer_now - i128::from(now_us);
        if let Ok(offset_us) = i64::try_from(offset) {
            self.clock = Some(ClockSample { rtt, offset_us });
        }
    }

    /// Passes a pointer event on to a streaming source that asked for them;
    /// anything else, including a payload it cannot read, is skipped.
    fn on_input(&mut self, payload: &[u8]) {
        if self.config.role != Role::Source || self.state != State::Streaming || !self.input_enabled
        {
            return;
        }
        if let Some(pointer) = Pointer::decode(payload) {
            self.events.push_back(Event::Input(pointer));
        }
    }

    fn on_keyframe_request(&mut self, track: u8, now: Duration) {
        if self.tracks[usize::from(track)].kind != Some(MessageType::Video) {
            return;
        }
        if self
            .last_keyframe
            .is_some_and(|t| now.saturating_sub(t) < KEYFRAME_INTERVAL)
        {
            return;
        }
        self.last_keyframe = Some(now);
        self.events.push_back(Event::KeyframeRequest { track });
    }

    fn on_media(&mut self, header: Header, payload: &[u8], now: Duration) {
        if self.state != State::Streaming {
            return self.fail(code::PROTOCOL, "media before streaming");
        }
        if self.config.role == Role::Source {
            return;
        }
        let track = &mut self.tracks[usize::from(header.track)];
        if track.kind != Some(header.kind) {
            return;
        }
        self.stats.frames_received += 1;
        let gap = track
            .next_seq
            .is_some_and(|expected| expected != header.seq);
        track.next_seq = Some(header.seq.wrapping_add(1));
        track.last_seq = header.seq;
        let is_config = header.flags.contains(Flags::CONFIG);
        let is_key = header.flags.contains(Flags::KEY);
        if header.kind == MessageType::Video && !is_config {
            if gap && !track.awaiting_key && !is_key {
                track.awaiting_key = true;
                let request = Control::Keyframe(Keyframe {
                    track: header.track,
                });
                self.send_control(&request);
            }
            let track = &mut self.tracks[usize::from(header.track)];
            if is_key {
                track.awaiting_key = false;
            } else if track.awaiting_key {
                track.skipped += 1;
                self.stats.frames_dropped += 1;
                return;
            }
        }
        self.tracks[usize::from(header.track)].decoded += 1;
        let render_at = self.render_time(header.pts, now);
        self.events.push_back(Event::Frame {
            header,
            payload: payload.to_vec(),
            render_at,
        });
    }

    fn render_time(&self, pts: u64, now: Duration) -> Option<Duration> {
        let clock = self.clock?;
        let delay = self.select.as_ref()?.target_delay_ms;
        // pts is on the source clock; ours = theirs - offset.
        let local = i128::from(pts) - i128::from(clock.offset_us) + i128::from(delay) * 1000;
        let local = u64::try_from(local.max(0)).ok()?;
        Some(Duration::from_micros(local).max(now))
    }

    fn send_stats(&mut self) {
        let Some(select) = &self.select else {
            return;
        };
        let tracks = select
            .tracks
            .iter()
            .map(|t| {
                let state = &self.tracks[usize::from(t.id())];
                TrackStats {
                    id: t.id(),
                    seq: u64::from(state.last_seq),
                    decoded: state.decoded,
                    skipped: state.skipped,
                }
            })
            .collect();
        let stats = Control::Stats(Stats {
            tracks,
            buffer_ms: self.report.buffer_ms,
            decode_ms: self.report.decode_ms,
            latency_ms: self.report.latency_ms,
        });
        self.send_control(&stats);
    }

    fn queue_age(&self, now: Duration) -> Duration {
        self.media_out
            .front()
            .map_or(Duration::ZERO, |m| now.saturating_sub(m.enqueued))
    }

    /// Queue age as congestion control sees it. Right after a drop, the
    /// audio and CONFIG left in the queue are already old; counting them would
    /// trigger drop after drop for one backlog. Until they have been sent,
    /// only messages queued after the drop count.
    fn congestion_age(&mut self, now: Duration) -> Duration {
        let Some(epoch) = self.drop_epoch else {
            return self.queue_age(now);
        };
        let fresh = self.media_out.iter().find(|m| m.enqueued > epoch);
        if self.media_out.front().is_none_or(|m| m.enqueued > epoch) {
            self.drop_epoch = None;
        }
        fresh.map_or(Duration::ZERO, |m| now.saturating_sub(m.enqueued))
    }

    fn sample_congestion(&mut self, now: Duration) {
        if self.config.role != Role::Source || self.state != State::Streaming {
            return;
        }
        let video = self.video_track();
        let age = self.congestion_age(now);
        match self.congestion.on_sample(age, now) {
            Action::Hold => {}
            Action::Raise(bps) | Action::Cut(bps) => self.emit_bitrate(video, bps),
            Action::DropAndRekey(bps) => {
                let before = self.media_out.len();
                self.media_out
                    .retain(|m| m.kind != MessageType::Video || m.flags.contains(Flags::CONFIG));
                let dropped = before - self.media_out.len();
                self.stats.frames_dropped += u64::try_from(dropped).unwrap_or(u64::MAX);
                self.emit_bitrate(video, bps);
                self.drop_epoch = Some(now);
                if let Some(track) = video {
                    self.tracks[usize::from(track)].awaiting_key = true;
                    self.last_keyframe = Some(now);
                    self.events.push_back(Event::KeyframeRequest { track });
                }
            }
        }
    }

    fn emit_bitrate(&mut self, track: Option<u8>, bits_per_second: u32) {
        if let Some(track) = track {
            self.events.push_back(Event::Bitrate {
                track,
                bits_per_second,
            });
        }
    }

    fn video_track(&self) -> Option<u8> {
        self.select.as_ref()?.tracks.iter().find_map(|t| match t {
            Track::Video(v) => Some(v.id),
            Track::Audio(_) => None,
        })
    }

    fn transcript_mac(&self, sender: Role) -> Option<[u8; 32]> {
        let peer = self.peer.as_ref()?;
        let (source, sink) = match self.config.role {
            Role::Source => (&self.config.nonce, &peer.nonce),
            Role::Sink => (&peer.nonce, &self.config.nonce),
        };
        let transcript = Transcript {
            source_nonce: source,
            sink_nonce: sink,
            session: &self.config.session,
        };
        Some(transcript.mac(&self.config.token, sender))
    }

    fn enter(&mut self, state: State, now: Duration) {
        self.state = state;
        self.entered = now;
        if state == State::Streaming && self.config.role == Role::Sink && self.stats_enabled {
            self.next_stats = Some(now + STATS_INTERVAL);
        }
        self.events.push_back(Event::StateChanged(state));
    }

    fn fail(&mut self, code: u64, message: &str) {
        let error = ErrorMessage {
            code,
            message: message.to_owned(),
            fatal: true,
        };
        self.send_control(&Control::Error(error.clone()));
        self.send_control(&Control::Bye(Bye {
            reason: Some(message.to_owned()),
        }));
        self.close_with(CloseReason::LocalError(error));
    }

    fn close_with(&mut self, reason: CloseReason) {
        self.media_out.clear();
        self.next_ping = None;
        self.next_stats = None;
        self.state = State::Closed;
        self.events.push_back(Event::StateChanged(State::Closed));
        self.events.push_back(Event::Closed(reason));
    }

    fn send_control(&mut self, control: &Control) {
        // Only Unknown fails to encode, and it is never sent.
        if let Ok(bytes) = control.encode() {
            self.control_out.push_back(bytes);
        }
    }
}

fn micros(t: Duration) -> u64 {
    u64::try_from(t.as_micros()).unwrap_or(u64::MAX)
}

fn name_of(control: &Control) -> &'static str {
    match control {
        Control::Hello(_) => "hello",
        Control::Auth(_) => "auth",
        Control::Select(_) => "select",
        Control::Ready(_) => "ready",
        Control::Ping(_) => "ping",
        Control::Pong(_) => "pong",
        Control::Stats(_) => "stats",
        Control::Keyframe(_) => "keyframe",
        Control::Error(_) => "error",
        Control::Bye(_) => "bye",
        Control::Unknown(_) => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{AudioCapability, VideoCapability};

    const MS: fn(u64) -> Duration = Duration::from_millis;

    fn config(role: Role) -> Config {
        Config {
            role,
            name: format!("{role:?}"),
            token: Token::from_bytes([7; 32]),
            session: SessionId::from_bytes([1; 16]),
            nonce: Nonce::from_bytes(match role {
                Role::Source => [0xa0; 16],
                Role::Sink => [0xb0; 16],
            }),
            capabilities: Capabilities {
                video: vec![VideoCapability {
                    codec: "h264".into(),
                    profile: Some("high".into()),
                    level: None,
                    max_width: 1920,
                    max_height: 1080,
                    max_fps: 30,
                }],
                audio: vec![AudioCapability {
                    codec: "aac-lc".into(),
                    rates: vec![48_000],
                    channels: 2,
                }],
            },
            features: vec![FEATURE_STATS.into()],
            bitrate: BitrateLimits::default(),
            audio_bitrate: 128_000,
            target_delay_ms: 40,
        }
    }

    struct Pair {
        source: Session,
        sink: Session,
        now: Duration,
        source_events: Vec<Event>,
        sink_events: Vec<Event>,
    }

    impl Pair {
        fn new() -> Self {
            Self::with(config(Role::Source), config(Role::Sink))
        }

        fn with(source: Config, sink: Config) -> Self {
            let now = MS(1000);
            Self {
                source: Session::new(source, now),
                sink: Session::new(sink, now),
                now,
                source_events: Vec::new(),
                sink_events: Vec::new(),
            }
        }

        /// Delivers everything both sides want to send, until quiet.
        fn pump(&mut self) {
            loop {
                let mut moved = false;
                while let Some(bytes) = self.source.poll_transmit(self.now) {
                    self.sink.handle_input(&bytes, self.now);
                    moved = true;
                }
                while let Some(bytes) = self.sink.poll_transmit(self.now) {
                    self.source.handle_input(&bytes, self.now);
                    moved = true;
                }
                self.source_events
                    .extend(core::iter::from_fn(|| self.source.poll_event()));
                self.sink_events
                    .extend(core::iter::from_fn(|| self.sink.poll_event()));
                if !moved {
                    break;
                }
            }
        }

        fn advance(&mut self, by: Duration) {
            self.now += by;
            self.source.handle_timeout(self.now);
            self.sink.handle_timeout(self.now);
            self.pump();
        }

        fn stream(&mut self) {
            self.pump();
            let id = self.sink.selected().map(|s| s.select_id).unwrap();
            self.sink.ready(id, self.now).unwrap();
            self.pump();
        }

        fn send(&mut self, track: u8, flags: Flags, payload: &[u8]) -> Result<(), CallError> {
            let pts = micros(self.now);
            self.source.send_frame(track, flags, pts, payload, self.now)
        }

        fn sink_frames(&self) -> Vec<(u32, Vec<u8>)> {
            self.sink_events
                .iter()
                .filter_map(|e| match e {
                    Event::Frame {
                        header, payload, ..
                    } => Some((header.seq, payload.clone())),
                    _ => None,
                })
                .collect()
        }

        fn closed(events: &[Event]) -> Option<&CloseReason> {
            events.iter().find_map(|e| match e {
                Event::Closed(r) => Some(r),
                _ => None,
            })
        }
    }

    fn error_code(reason: Option<&CloseReason>) -> Option<u64> {
        match reason? {
            CloseReason::LocalError(e) | CloseReason::PeerError(e) => Some(e.code),
            _ => None,
        }
    }

    fn raw_control(json: &str) -> Vec<u8> {
        encode_message(&Header::control(), json.as_bytes()).unwrap()
    }

    mod handshake {
        use super::*;

        #[test]
        fn should_reach_negotiating_on_both_sides() {
            let mut p = Pair::new();
            p.pump();
            assert_eq!(
                (p.source.state(), p.sink.state()),
                (State::Negotiating, State::Negotiating)
            );
        }

        #[test]
        fn sink_should_receive_select_with_video_and_audio() {
            let mut p = Pair::new();
            p.pump();
            let tracks = p.sink.selected().map(|s| s.tracks.len());
            assert_eq!(tracks, Some(2));
        }

        #[test]
        fn source_should_be_told_its_select() {
            let mut p = Pair::new();
            p.pump();
            assert!(
                p.source_events
                    .iter()
                    .any(|e| matches!(e, Event::Select(_)))
            );
        }

        #[test]
        fn ready_should_bring_both_sides_to_streaming() {
            let mut p = Pair::new();
            p.stream();
            assert_eq!(
                (p.source.state(), p.sink.state()),
                (State::Streaming, State::Streaming)
            );
        }

        #[test]
        fn streaming_source_should_ask_encoder_for_keyframe() {
            let mut p = Pair::new();
            p.stream();
            assert!(
                p.source_events
                    .contains(&Event::KeyframeRequest { track: 1 })
            );
        }

        #[test]
        fn wrong_token_should_fail_with_1001() {
            let mut sink = config(Role::Sink);
            sink.token = Token::from_bytes([8; 32]);
            let mut p = Pair::with(config(Role::Source), sink);
            p.pump();
            assert_eq!(error_code(Pair::closed(&p.source_events)), Some(code::AUTH));
        }

        #[test]
        fn wrong_token_should_deliver_no_select_to_sink() {
            let mut sink = config(Role::Sink);
            sink.token = Token::from_bytes([8; 32]);
            let mut p = Pair::with(config(Role::Source), sink);
            p.pump();
            assert!(!p.sink_events.iter().any(|e| matches!(e, Event::Select(_))));
        }

        #[test]
        fn other_session_id_should_fail_with_1001() {
            let mut sink = config(Role::Sink);
            sink.session = SessionId::from_bytes([2; 16]);
            let mut p = Pair::with(config(Role::Source), sink);
            p.pump();
            assert_eq!(error_code(Pair::closed(&p.sink_events)), Some(code::AUTH));
        }

        #[test]
        fn same_role_should_fail_with_1003() {
            let mut p = Pair::with(config(Role::Source), config(Role::Source));
            p.pump();
            assert_eq!(
                error_code(Pair::closed(&p.sink_events)),
                Some(code::PROTOCOL)
            );
        }

        #[test]
        fn other_major_version_should_fail_with_1000() {
            let mut sink = Session::new(config(Role::Sink), MS(0));
            let hello = sink.poll_transmit(MS(0)).unwrap();
            let json = String::from_utf8(hello[16..].to_vec())
                .unwrap()
                .replace(r#""ver":"0.1""#, r#""ver":"1.0""#);
            let mut source = Session::new(config(Role::Source), MS(0));
            source.handle_input(&raw_control(&json), MS(0));
            let events: Vec<_> = core::iter::from_fn(|| source.poll_event()).collect();
            assert_eq!(error_code(Pair::closed(&events)), Some(code::VERSION));
        }

        #[test]
        fn higher_minor_version_should_be_accepted() {
            let mut sink = Session::new(config(Role::Sink), MS(0));
            let hello = sink.poll_transmit(MS(0)).unwrap();
            let json = String::from_utf8(hello[16..].to_vec())
                .unwrap()
                .replace(r#""ver":"0.1""#, r#""ver":"0.9""#);
            let mut source = Session::new(config(Role::Source), MS(0));
            source.handle_input(&raw_control(&json), MS(0));
            assert_eq!(source.state(), State::Authenticating);
        }

        #[test]
        fn no_common_video_should_fail_with_1002() {
            let mut sink = config(Role::Sink);
            sink.capabilities.video[0].codec = "hevc".into();
            let mut p = Pair::with(config(Role::Source), sink);
            p.pump();
            assert_eq!(
                error_code(Pair::closed(&p.sink_events)),
                Some(code::NO_CONFIG)
            );
        }

        #[test]
        fn ping_before_negotiating_should_fail_with_1003() {
            let mut source = Session::new(config(Role::Source), MS(0));
            source.handle_input(&raw_control(r#"{"t":"ping","id":1,"t0":0}"#), MS(0));
            assert_eq!(source.state(), State::Closed);
        }

        #[test]
        fn media_before_streaming_should_fail() {
            let mut p = Pair::new();
            p.pump();
            let frame = encode_message(
                &Header {
                    kind: MessageType::Video,
                    flags: Flags::KEY,
                    track: 1,
                    seq: 0,
                    pts: 0,
                },
                b"x",
            )
            .unwrap();
            p.sink.handle_input(&frame, p.now);
            assert_eq!(p.sink.state(), State::Closed);
        }

        #[test]
        fn malformed_header_should_fail_with_1003() {
            let mut source = Session::new(config(Role::Source), MS(0));
            source.handle_input(&[0; 5], MS(0));
            let events: Vec<_> = core::iter::from_fn(|| source.poll_event()).collect();
            assert_eq!(error_code(Pair::closed(&events)), Some(code::PROTOCOL));
        }

        #[test]
        fn fatal_error_should_queue_error_then_bye() {
            let mut source = Session::new(config(Role::Source), MS(0));
            source.poll_transmit(MS(0));
            source.handle_input(&[0; 5], MS(0));
            let sent: Vec<_> = core::iter::from_fn(|| source.poll_transmit(MS(0)))
                .map(|m| Control::decode(&m).unwrap())
                .collect();
            assert!(matches!(
                sent.as_slice(),
                [Control::Error(_), Control::Bye(_)]
            ));
        }

        #[test]
        fn unknown_message_type_should_be_ignored() {
            let mut source = Session::new(config(Role::Source), MS(0));
            let odd = encode_message(
                &Header {
                    kind: MessageType::Other(0x80),
                    flags: Flags::NONE,
                    track: 0,
                    seq: 0,
                    pts: 0,
                },
                b"?",
            )
            .unwrap();
            source.handle_input(&odd, MS(0));
            assert_eq!(source.state(), State::Connected);
        }

        #[test]
        fn unknown_control_should_be_ignored() {
            let mut source = Session::new(config(Role::Source), MS(0));
            source.handle_input(&raw_control(r#"{"t":"x-vendor"}"#), MS(0));
            assert_eq!(source.state(), State::Connected);
        }

        #[test]
        fn ready_with_stale_select_id_should_be_refused() {
            let mut p = Pair::new();
            p.pump();
            assert_eq!(p.sink.ready(9, p.now), Err(CallError::StaleSelect(9)));
        }
    }

    mod timeouts {
        use super::*;

        #[test]
        fn connected_should_time_out_after_2_s() {
            let mut source = Session::new(config(Role::Source), MS(0));
            source.handle_timeout(MS(2000));
            assert_eq!(source.state(), State::Closed);
        }

        #[test]
        fn connected_should_not_time_out_before_2_s() {
            let mut source = Session::new(config(Role::Source), MS(0));
            source.handle_timeout(MS(1999));
            assert_eq!(source.state(), State::Connected);
        }

        #[test]
        fn poll_timeout_should_report_handshake_deadline() {
            let source = Session::new(config(Role::Source), MS(0));
            assert_eq!(source.poll_timeout(), Some(MS(2000)));
        }

        #[test]
        fn negotiating_should_time_out_after_5_s_without_ready() {
            let mut p = Pair::new();
            p.pump();
            let entered = p.now;
            // Keep the link alive with heartbeats; only Negotiating's own
            // limit should end it.
            while p.now < entered + MS(5000) {
                p.advance(MS(500));
            }
            assert_eq!(
                error_code(Pair::closed(&p.source_events)),
                Some(code::PROTOCOL)
            );
        }

        #[test]
        fn streaming_silence_should_close_without_error() {
            let mut p = Pair::new();
            p.stream();
            p.now += MS(3000);
            p.source.handle_timeout(p.now);
            let events: Vec<_> = core::iter::from_fn(|| p.source.poll_event()).collect();
            assert_eq!(Pair::closed(&events), Some(&CloseReason::Silence));
        }

        #[test]
        fn streaming_silence_should_send_nothing() {
            let mut p = Pair::new();
            p.stream();
            p.now += MS(3000);
            p.source.handle_timeout(p.now);
            assert_eq!(p.source.poll_transmit(p.now), None);
        }

        #[test]
        fn heartbeat_should_keep_streaming_alive() {
            let mut p = Pair::new();
            p.stream();
            for _ in 0..10 {
                p.advance(MS(1000));
            }
            assert_eq!(p.source.state(), State::Streaming);
        }
    }

    mod heartbeat {
        use super::*;

        #[test]
        fn should_not_be_scheduled_before_negotiating() {
            let mut source = Session::new(config(Role::Source), MS(0));
            source.poll_transmit(MS(0));
            assert_eq!(source.poll_timeout(), Some(MS(2000)));
        }

        #[test]
        fn pong_should_give_rtt() {
            let mut p = Pair::new();
            p.stream();
            p.advance(MS(1000));
            assert_eq!(p.sink.stats(p.now).rtt, Some(Duration::ZERO));
        }

        #[test]
        fn clock_offset_should_map_source_pts_to_sink_time() {
            // Sink clock runs 10 s ahead of the source clock.
            let mut source = Session::new(config(Role::Source), MS(0));
            let mut sink = Session::new(config(Role::Sink), MS(10_000));
            let mut t = MS(0);
            let pump = |source: &mut Session, sink: &mut Session, t: Duration| loop {
                let mut moved = false;
                while let Some(b) = source.poll_transmit(t) {
                    sink.handle_input(&b, t + MS(10_000));
                    moved = true;
                }
                while let Some(b) = sink.poll_transmit(t + MS(10_000)) {
                    source.handle_input(&b, t);
                    moved = true;
                }
                if !moved {
                    break;
                }
            };
            pump(&mut source, &mut sink, t);
            sink.ready(1, t + MS(10_000)).unwrap();
            pump(&mut source, &mut sink, t);
            t += MS(1000);
            source.handle_timeout(t);
            sink.handle_timeout(t + MS(10_000));
            pump(&mut source, &mut sink, t);
            source.send_frame(1, Flags::CONFIG, 0, b"c", t).unwrap();
            source
                .send_frame(1, Flags::KEY, micros(t), b"k", t)
                .unwrap();
            pump(&mut source, &mut sink, t);
            let render = core::iter::from_fn(|| sink.poll_event())
                .filter_map(|e| match e {
                    Event::Frame {
                        render_at, header, ..
                    } if header.flags.contains(Flags::KEY) => render_at,
                    _ => None,
                })
                .next();
            assert_eq!(render, Some(t + MS(10_000) + MS(40)));
        }
    }

    mod media {
        use super::*;

        #[test]
        fn video_without_config_should_be_refused() {
            let mut p = Pair::new();
            p.stream();
            assert_eq!(p.send(1, Flags::KEY, b"k"), Err(CallError::ConfigFirst(1)));
        }

        #[test]
        fn unknown_track_should_be_refused() {
            let mut p = Pair::new();
            p.stream();
            assert_eq!(p.send(9, Flags::KEY, b"k"), Err(CallError::UnknownTrack(9)));
        }

        #[test]
        fn send_before_streaming_should_be_refused() {
            let mut p = Pair::new();
            p.pump();
            assert_eq!(
                p.send(1, Flags::CONFIG, b"c"),
                Err(CallError::State(State::Negotiating))
            );
        }

        #[test]
        fn frames_should_reach_sink_in_order() {
            let mut p = Pair::new();
            p.stream();
            p.send(1, Flags::CONFIG, b"c").unwrap();
            p.send(1, Flags::KEY, b"k").unwrap();
            p.send(1, Flags::NONE, b"p").unwrap();
            p.pump();
            let payloads: Vec<_> = p.sink_frames().into_iter().map(|(_, b)| b).collect();
            assert_eq!(payloads, [b"c".to_vec(), b"k".to_vec(), b"p".to_vec()]);
        }

        #[test]
        fn sink_should_skip_frames_before_first_key() {
            let mut p = Pair::new();
            p.stream();
            p.send(1, Flags::CONFIG, b"c").unwrap();
            p.send(1, Flags::NONE, b"p").unwrap();
            p.pump();
            let payloads: Vec<_> = p.sink_frames().into_iter().map(|(_, b)| b).collect();
            assert_eq!(payloads, [b"c".to_vec()]);
        }

        #[test]
        fn seq_gap_should_make_sink_request_keyframe() {
            let mut p = Pair::new();
            p.stream();
            p.send(1, Flags::CONFIG, b"c").unwrap();
            p.send(1, Flags::KEY, b"k").unwrap();
            p.pump();
            // Lose one frame on the way.
            p.send(1, Flags::NONE, b"lost").unwrap();
            p.source.poll_transmit(p.now);
            p.send(1, Flags::NONE, b"p").unwrap();
            p.pump();
            assert!(
                p.source_events
                    .iter()
                    .filter(|e| **e == Event::KeyframeRequest { track: 1 })
                    .count()
                    >= 1
            );
        }

        #[test]
        fn seq_gap_should_hold_frames_until_next_key() {
            let mut p = Pair::new();
            p.stream();
            p.send(1, Flags::CONFIG, b"c").unwrap();
            p.send(1, Flags::KEY, b"k").unwrap();
            p.pump();
            p.send(1, Flags::NONE, b"lost").unwrap();
            p.source.poll_transmit(p.now);
            p.send(1, Flags::NONE, b"p1").unwrap();
            p.send(1, Flags::KEY, b"k2").unwrap();
            p.pump();
            let payloads: Vec<_> = p.sink_frames().into_iter().map(|(_, b)| b).collect();
            assert_eq!(payloads, [b"c".to_vec(), b"k".to_vec(), b"k2".to_vec()]);
        }

        #[test]
        fn keyframe_requests_should_be_passed_on_at_most_every_500_ms() {
            let mut p = Pair::new();
            p.stream();
            p.source_events.clear();
            let request = raw_control(r#"{"t":"keyframe","track":1}"#);
            p.source.handle_input(&request, p.now);
            p.source.handle_input(&request, p.now + MS(499));
            let count = core::iter::from_fn(|| p.source.poll_event())
                .filter(|e| *e == Event::KeyframeRequest { track: 1 })
                .count();
            assert_eq!(count, 1);
        }

        #[test]
        fn sink_keyframe_request_should_reach_source() {
            let mut p = Pair::new();
            p.stream();
            p.source_events.clear();
            p.sink.request_keyframe(1).unwrap();
            p.pump();
            assert!(
                p.source_events
                    .contains(&Event::KeyframeRequest { track: 1 })
            );
        }

        #[test]
        fn sink_keyframe_request_for_audio_should_be_refused() {
            let mut p = Pair::new();
            p.stream();
            assert_eq!(p.sink.request_keyframe(2), Err(CallError::UnknownTrack(2)));
        }

        #[test]
        fn source_should_not_request_keyframes() {
            let mut p = Pair::new();
            p.stream();
            assert_eq!(
                p.source.request_keyframe(1),
                Err(CallError::State(State::Streaming))
            );
        }

        #[test]
        fn sink_should_send_stats_every_200_ms() {
            let mut p = Pair::new();
            p.stream();
            p.source_events.clear();
            p.advance(MS(200));
            assert!(p.source_events.iter().any(|e| matches!(e, Event::Stats(_))));
        }

        #[test]
        fn stats_should_not_be_sent_unless_both_list_the_feature() {
            let mut source = config(Role::Source);
            source.features.clear();
            let mut p = Pair::with(source, config(Role::Sink));
            p.stream();
            p.advance(MS(1000));
            assert!(!p.source_events.iter().any(|e| matches!(e, Event::Stats(_))));
        }

        #[test]
        fn carrier_closed_should_end_session() {
            let mut p = Pair::new();
            p.stream();
            p.source.carrier_closed();
            let events: Vec<_> = core::iter::from_fn(|| p.source.poll_event()).collect();
            assert_eq!(Pair::closed(&events), Some(&CloseReason::CarrierClosed));
        }

        #[test]
        fn carrier_closed_should_discard_pending_messages() {
            let mut p = Pair::new();
            p.stream();
            p.source.close(None);
            p.source.carrier_closed();
            assert!(p.source.is_finished());
        }

        #[test]
        fn has_transmit_should_report_queued_hello() {
            assert!(Session::new(config(Role::Source), MS(0)).has_transmit());
        }

        #[test]
        fn has_transmit_should_be_false_once_drained() {
            let mut s = Session::new(config(Role::Source), MS(0));
            s.poll_transmit(MS(0));
            assert!(!s.has_transmit());
        }

        #[test]
        fn bye_should_close_peer_with_reason() {
            let mut p = Pair::new();
            p.stream();
            p.source.close(Some("done".into()));
            p.pump();
            assert_eq!(
                Pair::closed(&p.sink_events),
                Some(&CloseReason::PeerBye(Some("done".into())))
            );
        }
    }

    mod input {
        use super::*;
        use crate::input::{Button, PointerKind};

        const TAP: Pointer = Pointer {
            kind: PointerKind::Press(Button::Primary),
            x: 100,
            y: 200,
        };

        fn with_input() -> Pair {
            let mut source = config(Role::Source);
            let mut sink = config(Role::Sink);
            source.features.push(FEATURE_INPUT.into());
            sink.features.push(FEATURE_INPUT.into());
            Pair::with(source, sink)
        }

        fn inputs(events: &[Event]) -> Vec<Pointer> {
            events
                .iter()
                .filter_map(|e| match e {
                    Event::Input(p) => Some(*p),
                    _ => None,
                })
                .collect()
        }

        fn raw_input(payload: &[u8]) -> Vec<u8> {
            let header = Header {
                kind: MessageType::Input,
                flags: Flags::NONE,
                track: 0,
                seq: 0,
                pts: 0,
            };
            encode_message(&header, payload).unwrap()
        }

        #[test]
        fn sink_input_should_reach_the_source_in_order() {
            let mut p = with_input();
            p.stream();
            let release = Pointer {
                kind: PointerKind::Release(Button::Primary),
                ..TAP
            };
            p.sink.send_input(&TAP, p.now).unwrap();
            p.sink.send_input(&release, p.now).unwrap();
            p.pump();
            assert_eq!(inputs(&p.source_events), [TAP, release]);
        }

        #[test]
        fn input_should_be_enabled_only_when_both_list_it() {
            let mut p = with_input();
            p.pump();
            assert!(p.sink.input_enabled() && p.source.input_enabled());
            let mut q = Pair::new();
            q.pump();
            assert!(!q.sink.input_enabled());
        }

        #[test]
        fn send_input_should_be_refused_unless_both_list_the_feature() {
            let mut source = config(Role::Source);
            source.features.clear();
            let mut sink = config(Role::Sink);
            sink.features.push(FEATURE_INPUT.into());
            let mut p = Pair::with(source, sink);
            p.stream();
            assert_eq!(p.sink.send_input(&TAP, p.now), Err(CallError::NoInput));
        }

        #[test]
        fn send_input_should_be_refused_before_streaming() {
            let mut p = with_input();
            p.pump();
            assert_eq!(
                p.sink.send_input(&TAP, p.now),
                Err(CallError::State(State::Negotiating))
            );
        }

        #[test]
        fn source_should_not_send_input() {
            let mut p = with_input();
            p.stream();
            assert_eq!(
                p.source.send_input(&TAP, p.now),
                Err(CallError::State(State::Streaming))
            );
        }

        #[test]
        fn source_without_the_feature_should_skip_input() {
            let mut p = Pair::new();
            p.stream();
            p.source.handle_input(&raw_input(&TAP.encode()), p.now);
            p.pump();
            assert!(inputs(&p.source_events).is_empty());
            assert_eq!(p.source.state(), State::Streaming);
        }

        #[test]
        fn unreadable_input_should_be_skipped_without_closing() {
            let mut p = with_input();
            p.stream();
            p.source.handle_input(&raw_input(&[9; 10]), p.now);
            p.source.handle_input(&raw_input(&[1, 0]), p.now);
            p.pump();
            assert!(inputs(&p.source_events).is_empty());
            assert_eq!(p.source.state(), State::Streaming);
        }

        #[test]
        fn input_seq_should_count_from_zero() {
            let mut p = with_input();
            p.stream();
            while p.sink.poll_transmit(p.now).is_some() {}
            p.sink.send_input(&TAP, p.now).unwrap();
            p.sink.send_input(&TAP, p.now).unwrap();
            let seqs: Vec<u32> = core::iter::from_fn(|| p.sink.poll_transmit(p.now))
                .filter_map(|m| Header::decode(&m).ok().map(|(h, _)| (h.kind, h.seq)))
                .filter(|(kind, _)| *kind == MessageType::Input)
                .map(|(_, seq)| seq)
                .collect();
            assert_eq!(seqs, [0, 1]);
        }
    }

    mod congestion {
        use super::*;

        /// Capabilities for a new screen shape, as after rotation.
        fn shape(width: u32, height: u32) -> Capabilities {
            let mut caps = config(Role::Source).capabilities;
            caps.video[0].max_width = width;
            caps.video[0].max_height = height;
            caps
        }

        fn video_size(select: Option<&Select>) -> Option<(u32, u32)> {
            select?.tracks.iter().find_map(|t| match t {
                Track::Video(v) => Some((v.width, v.height)),
                Track::Audio(_) => None,
            })
        }

        fn reselected() -> Pair {
            let mut p = Pair::new();
            p.stream();
            p.send(negotiate::VIDEO_TRACK, Flags::CONFIG, b"cfg")
                .unwrap();
            p.send(negotiate::VIDEO_TRACK, Flags::KEY, b"k1").unwrap();
            p.pump();
            p.source.reselect(shape(1280, 720)).unwrap();
            p.pump();
            p
        }

        #[test]
        fn reselect_should_reach_sink_with_new_size() {
            let p = reselected();
            assert_eq!(video_size(p.sink.selected()), Some((1280, 720)));
        }

        #[test]
        fn reselect_should_increase_select_id() {
            let p = reselected();
            assert_eq!(p.sink.selected().map(|s| s.select_id), Some(2));
        }

        #[test]
        fn reselect_should_keep_both_sides_streaming() {
            let p = reselected();
            assert_eq!(
                (p.source.state(), p.sink.state()),
                (State::Streaming, State::Streaming)
            );
        }

        #[test]
        fn reselect_should_tell_source_app_to_set_up_encoder() {
            let p = reselected();
            let selects = p
                .source_events
                .iter()
                .filter(|e| matches!(e, Event::Select(_)))
                .count();
            assert_eq!(selects, 2);
        }

        #[test]
        fn reselect_should_require_video_config_again() {
            let mut p = reselected();
            assert_eq!(
                p.send(negotiate::VIDEO_TRACK, Flags::KEY, b"old encoder"),
                Err(CallError::ConfigFirst(negotiate::VIDEO_TRACK))
            );
        }

        #[test]
        fn reselect_should_let_audio_flow_on() {
            let mut p = reselected();
            p.send(negotiate::AUDIO_TRACK, Flags::NONE, b"a").unwrap();
            p.pump();
            assert!(p.sink_frames().iter().any(|(_, data)| data == b"a"));
        }

        #[test]
        fn reselect_should_deliver_new_config_and_key() {
            let mut p = reselected();
            p.send(negotiate::VIDEO_TRACK, Flags::CONFIG, b"cfg2")
                .unwrap();
            p.send(negotiate::VIDEO_TRACK, Flags::KEY, b"k2").unwrap();
            p.pump();
            let frames: Vec<Vec<u8>> = p.sink_frames().into_iter().map(|(_, d)| d).collect();
            assert!(frames.ends_with(&[b"cfg2".to_vec(), b"k2".to_vec()]));
        }

        #[test]
        fn reselect_should_continue_video_seq() {
            let mut p = reselected();
            p.send(negotiate::VIDEO_TRACK, Flags::CONFIG, b"cfg2")
                .unwrap();
            p.pump();
            assert_eq!(p.sink_frames().last().map(|(seq, _)| *seq), Some(2));
        }

        #[test]
        fn sink_ready_after_reselect_should_keep_streaming() {
            let mut p = reselected();
            p.sink.ready(2, p.now).unwrap();
            p.pump();
            assert_eq!(
                (p.source.state(), p.sink.state()),
                (State::Streaming, State::Streaming)
            );
        }

        #[test]
        fn reselect_before_streaming_should_be_refused() {
            let mut p = Pair::new();
            p.pump();
            assert_eq!(
                p.source.reselect(shape(1280, 720)),
                Err(CallError::State(State::Negotiating))
            );
        }

        #[test]
        fn reselect_without_common_config_should_keep_old_select() {
            let mut p = Pair::new();
            p.stream();
            let mut caps = shape(1280, 720);
            caps.video[0].codec = "vp9".into();
            assert!(p.source.reselect(caps).is_err());
            assert_eq!(p.source.selected().map(|s| s.select_id), Some(1));
        }

        fn streaming_with_backlog(age: Duration) -> Pair {
            let mut p = Pair::new();
            p.stream();
            p.send(1, Flags::CONFIG, b"c").unwrap();
            p.send(1, Flags::KEY, b"k").unwrap();
            p.pump();
            p.source_events.clear();
            // The carrier stalls: frames queue but are not taken.
            p.send(1, Flags::NONE, b"p1").unwrap();
            p.send(2, Flags::KEY, b"a1").unwrap();
            p.now += age;
            p.send(1, Flags::NONE, b"p2").unwrap();
            p.source_events
                .extend(core::iter::from_fn(|| p.source.poll_event()));
            p
        }

        #[test]
        fn backlog_over_150_ms_should_request_keyframe() {
            let p = streaming_with_backlog(MS(151));
            assert!(
                p.source_events
                    .contains(&Event::KeyframeRequest { track: 1 })
            );
        }

        #[test]
        fn backlog_over_150_ms_should_halve_bitrate() {
            let p = streaming_with_backlog(MS(151));
            assert!(p.source_events.contains(&Event::Bitrate {
                track: 1,
                bits_per_second: 3_000_000
            }));
        }

        #[test]
        fn drop_should_keep_audio_and_discard_video() {
            let mut p = streaming_with_backlog(MS(151));
            let kinds: Vec<_> = core::iter::from_fn(|| p.source.poll_transmit(p.now))
                .map(|m| Header::decode(&m).unwrap().0.kind)
                .collect();
            assert_eq!(kinds, [MessageType::Audio]);
        }

        #[test]
        fn frames_after_drop_should_wait_for_key() {
            let mut p = streaming_with_backlog(MS(151));
            p.pump();
            p.send(1, Flags::NONE, b"p3").unwrap();
            p.send(1, Flags::KEY, b"k2").unwrap();
            p.pump();
            let last = p.sink_frames().last().map(|(_, b)| b.clone());
            assert_eq!(last, Some(b"k2".to_vec()));
        }

        #[test]
        fn sink_should_resume_on_new_key_after_drop() {
            let mut p = streaming_with_backlog(MS(151));
            p.pump();
            p.send(1, Flags::KEY, b"k2").unwrap();
            p.send(1, Flags::NONE, b"p4").unwrap();
            p.pump();
            let tail: Vec<_> = p
                .sink_frames()
                .into_iter()
                .rev()
                .take(2)
                .map(|(_, b)| b)
                .collect();
            assert_eq!(tail, [b"p4".to_vec(), b"k2".to_vec()]);
        }

        #[test]
        fn backlog_over_60_ms_should_cut_to_70_percent() {
            let p = streaming_with_backlog(MS(61));
            assert!(p.source_events.contains(&Event::Bitrate {
                track: 1,
                bits_per_second: 4_200_000
            }));
        }

        #[test]
        fn leftover_audio_should_not_trigger_a_second_drop() {
            let mut p = streaming_with_backlog(MS(151));
            p.source_events.clear();
            p.now += MS(1);
            p.send(1, Flags::NONE, b"p3").unwrap();
            p.source_events
                .extend(core::iter::from_fn(|| p.source.poll_event()));
            assert!(
                !p.source_events
                    .contains(&Event::KeyframeRequest { track: 1 })
            );
        }

        #[test]
        fn new_backlog_after_drop_should_trigger_another_drop() {
            let mut p = streaming_with_backlog(MS(151));
            while p.source.poll_transmit(p.now).is_some() {}
            p.send(1, Flags::KEY, b"k2").unwrap();
            p.now += MS(151);
            p.send(1, Flags::NONE, b"p3").unwrap();
            p.source_events.clear();
            p.source_events
                .extend(core::iter::from_fn(|| p.source.poll_event()));
            assert!(
                p.source_events
                    .contains(&Event::KeyframeRequest { track: 1 })
            );
        }

        #[test]
        fn dropped_frames_should_be_counted() {
            let p = streaming_with_backlog(MS(151));
            assert_eq!(p.source.stats(p.now).frames_dropped, 2);
        }
    }
}
