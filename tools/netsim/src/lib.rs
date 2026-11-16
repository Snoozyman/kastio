// SPDX-License-Identifier: MIT OR Apache-2.0

//! An in-memory, deterministic network for exercising two Kastio cores.
//!
//! [`Link`] models one direction of a reliable carrier such as WebSocket over
//! TCP: a bounded send buffer, serialization at a set bandwidth, a fixed
//! propagation delay, and loss that shows up as a retransmission delay with
//! head-of-line blocking. [`Sim`] connects a source and a sink core through
//! two links and plays a simple encoder and decoder against them.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::time::Duration;

use kastio_proto::session::{CloseReason, SessionStats};
use kastio_proto::{Config, Event, Flags, Session, State};

/// Settings for one direction of a link.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinkConfig {
    /// Bits per second the link carries.
    pub bandwidth_bps: u64,
    /// One-way propagation delay.
    pub delay: Duration,
    /// Bytes the sender may have waiting before writes block.
    pub send_buffer: usize,
    /// Chance, from 0 to 1, that a message is lost once and retransmitted,
    /// using the link a second time.
    pub loss: f64,
    /// Extra delay a lost message suffers.
    pub retransmit_delay: Duration,
}

impl Default for LinkConfig {
    /// Uncongested 5 GHz Wi-Fi: 50 Mbit/s, 2 ms, no loss, and a 32 KiB send
    /// buffer.
    ///
    /// The buffer size matters: bytes already in the socket are invisible to
    /// congestion control and cannot be dropped. At 2 Mbit/s, picture recovery
    /// after a drop measured 250 ms with 16 KiB, 300 ms with 32 KiB, 550 ms
    /// with 64 KiB and 1.3 s with 256 KiB. The real transport must cap its
    /// socket send buffer accordingly.
    fn default() -> Self {
        Self {
            bandwidth_bps: 50_000_000,
            delay: Duration::from_millis(2),
            send_buffer: 32 * 1024,
            loss: 0.0,
            retransmit_delay: Duration::from_millis(30),
        }
    }
}

/// One direction of a reliable, in-order carrier.
#[derive(Debug)]
pub struct Link {
    config: LinkConfig,
    buffer: VecDeque<Vec<u8>>,
    buffered: usize,
    wire_free_at: Duration,
    last_arrival: Duration,
    in_flight: VecDeque<(Duration, Vec<u8>)>,
    rng: u64,
}

impl Link {
    /// Creates a link; `seed` makes loss reproducible.
    #[must_use]
    pub fn new(config: LinkConfig, seed: u64) -> Self {
        Self {
            config,
            buffer: VecDeque::new(),
            buffered: 0,
            wire_free_at: Duration::ZERO,
            last_arrival: Duration::ZERO,
            in_flight: VecDeque::new(),
            rng: seed | 1,
        }
    }

    /// Changes the link's settings from now on.
    pub const fn set_config(&mut self, config: LinkConfig) {
        self.config = config;
    }

    /// True if the send buffer has room, as a writable socket would report.
    #[must_use]
    pub const fn can_write(&self) -> bool {
        self.buffered < self.config.send_buffer
    }

    /// Writes one message into the send buffer.
    pub fn write(&mut self, message: Vec<u8>, now: Duration) {
        self.buffered += message.len();
        self.buffer.push_back(message);
        self.advance(now);
    }

    /// Moves buffered messages onto the wire as the link frees up.
    pub fn advance(&mut self, now: Duration) {
        while self.wire_free_at <= now {
            let Some(message) = self.buffer.pop_front() else {
                break;
            };
            self.buffered -= message.len();
            let start = self.wire_free_at.max(now);
            let bits = u64::try_from(message.len())
                .unwrap_or(u64::MAX)
                .saturating_mul(8);
            let micros = bits.saturating_mul(1_000_000) / self.config.bandwidth_bps.max(1);
            let on_wire = Duration::from_micros(micros);
            self.wire_free_at = start + on_wire;
            let mut arrival = self.wire_free_at + self.config.delay;
            if self.next_unit() < self.config.loss {
                // The copy is sent again: it costs link time as well as delay.
                self.wire_free_at += on_wire;
                arrival += self.config.retransmit_delay + on_wire;
            }
            // In order: nothing overtakes a delayed message.
            arrival = arrival.max(self.last_arrival);
            self.last_arrival = arrival;
            self.in_flight.push_back((arrival, message));
        }
    }

    /// Next message that has arrived by `now`.
    pub fn poll_deliver(&mut self, now: Duration) -> Option<Vec<u8>> {
        self.advance(now);
        match self.in_flight.front() {
            Some((at, _)) if *at <= now => self.in_flight.pop_front().map(|(_, m)| m),
            _ => None,
        }
    }

    /// Deterministic uniform value in `[0, 1)` (xorshift64).
    fn next_unit(&mut self) -> f64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        #[expect(
            clippy::cast_precision_loss,
            reason = "53 bits are plenty for a probability"
        )]
        let unit = (self.rng >> 11) as f64 / (1u64 << 53) as f64;
        unit
    }
}

/// What happened during a simulation, for assertions.
#[derive(Debug, Default, Clone)]
pub struct Trace {
    /// Every bitrate the source was told to use, with the time.
    pub bitrates: Vec<(Duration, u32)>,
    /// Times the source was asked for a keyframe.
    pub keyframe_requests: Vec<Duration>,
    /// Video frames the sink decoded, with the time and whether KEY.
    pub video_frames: Vec<(Duration, bool)>,
    /// Audio frames the sink decoded.
    pub audio_frames: usize,
    /// Audio frames the encoder handed to the source.
    pub audio_sent: usize,
    /// How each side closed, if it did.
    pub source_closed: Option<CloseReason>,
    /// How the sink closed, if it did.
    pub sink_closed: Option<CloseReason>,
}

/// Frame interval of the simulated video encoder (30 fps).
pub const VIDEO_INTERVAL: Duration = Duration::from_micros(33_333);
/// Frame interval of the simulated AAC encoder (1024 samples at 48 kHz).
pub const AUDIO_INTERVAL: Duration = Duration::from_micros(21_333);

const AUDIO_BYTES: usize = 342;
const VIDEO_TRACK: u8 = 1;
const AUDIO_TRACK: u8 = 2;

/// A source and a sink core joined by two links, stepped on a fake clock.
#[derive(Debug)]
pub struct Sim {
    /// The source core.
    pub source: Session,
    /// The sink core.
    pub sink: Session,
    /// Source to sink.
    pub up: Link,
    /// Sink to source.
    pub down: Link,
    /// Current simulated time.
    pub now: Duration,
    /// Recorded outcome.
    pub trace: Trace,
    encoder_bitrate: u32,
    want_key: bool,
    configured: bool,
    next_video: Duration,
    next_audio: Duration,
}

impl Sim {
    /// Opens both cores at time zero.
    #[must_use]
    pub fn new(source: Config, sink: Config, up: LinkConfig, down: LinkConfig) -> Self {
        let now = Duration::ZERO;
        Self {
            source: Session::new(source, now),
            sink: Session::new(sink, now),
            up: Link::new(up, 0x5eed_0001),
            down: Link::new(down, 0x5eed_0002),
            now,
            trace: Trace::default(),
            encoder_bitrate: 0,
            want_key: true,
            configured: false,
            next_video: Duration::ZERO,
            next_audio: Duration::ZERO,
        }
    }

    /// Runs in 1 ms steps until `until`, or until both sides have closed.
    pub fn run_until(&mut self, until: Duration) {
        while self.now < until {
            self.step();
            if self.source.is_finished() && self.sink.is_finished() {
                break;
            }
            self.now += Duration::from_millis(1);
        }
    }

    /// Current counters of the source.
    #[must_use]
    pub fn source_stats(&self) -> SessionStats {
        self.source.stats(self.now)
    }

    fn step(&mut self) {
        let now = self.now;
        for session in [&mut self.source, &mut self.sink] {
            if session.poll_timeout().is_some_and(|t| t <= now) {
                session.handle_timeout(now);
            }
        }
        self.encode(now);
        while self.up.can_write() {
            let Some(bytes) = self.source.poll_transmit(now) else {
                break;
            };
            self.up.write(bytes, now);
        }
        while self.down.can_write() {
            let Some(bytes) = self.sink.poll_transmit(now) else {
                break;
            };
            self.down.write(bytes, now);
        }
        while let Some(bytes) = self.up.poll_deliver(now) {
            self.sink.handle_input(&bytes, now);
        }
        while let Some(bytes) = self.down.poll_deliver(now) {
            self.source.handle_input(&bytes, now);
        }
        self.drain_events(now);
    }

    /// Plays a hardware encoder: video at 30 fps sized from the bitrate,
    /// keyframes on request, and AAC at 128 kbit/s.
    fn encode(&mut self, now: Duration) {
        if self.source.state() != State::Streaming {
            return;
        }
        let pts = u64::try_from(now.as_micros()).unwrap_or(u64::MAX);
        if !self.configured {
            self.configured = true;
            let _ = self
                .source
                .send_frame(VIDEO_TRACK, Flags::CONFIG, pts, &[0; 24], now);
            let _ = self
                .source
                .send_frame(AUDIO_TRACK, Flags::CONFIG, pts, &[0x11, 0x90], now);
        }
        if now >= self.next_video {
            self.next_video = now + VIDEO_INTERVAL;
            let per_frame = usize::try_from(self.encoder_bitrate / 8 / 30).unwrap_or(0);
            let (flags, size) = if self.want_key {
                self.want_key = false;
                (Flags::KEY, per_frame * 4)
            } else {
                (Flags::NONE, per_frame)
            };
            let _ = self
                .source
                .send_frame(VIDEO_TRACK, flags, pts, &vec![0; size.max(16)], now);
        }
        if now >= self.next_audio {
            self.next_audio = now + AUDIO_INTERVAL;
            let sent = self
                .source
                .send_frame(AUDIO_TRACK, Flags::KEY, pts, &[0; AUDIO_BYTES], now);
            if sent.is_ok() {
                self.trace.audio_sent += 1;
            }
        }
    }

    fn drain_events(&mut self, now: Duration) {
        while let Some(event) = self.source.poll_event() {
            match event {
                Event::Bitrate {
                    bits_per_second, ..
                } => {
                    self.encoder_bitrate = bits_per_second;
                    self.trace.bitrates.push((now, bits_per_second));
                }
                Event::KeyframeRequest { .. } => {
                    self.want_key = true;
                    self.trace.keyframe_requests.push(now);
                }
                Event::Closed(reason) => self.trace.source_closed = Some(reason),
                _ => {}
            }
        }
        while let Some(event) = self.sink.poll_event() {
            match event {
                Event::Select(select) => {
                    let _ = self.sink.ready(select.select_id, now);
                }
                Event::Frame { header, .. } if !header.flags.contains(Flags::CONFIG) => {
                    if header.track == VIDEO_TRACK {
                        let key = header.flags.contains(Flags::KEY);
                        self.trace.video_frames.push((now, key));
                    } else {
                        self.trace.audio_frames += 1;
                    }
                }
                Event::Closed(reason) => self.trace.sink_closed = Some(reason),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn link_should_deliver_after_serialization_and_delay() {
        let config = LinkConfig {
            bandwidth_bps: 8_000,
            delay: MS(10),
            ..LinkConfig::default()
        };
        let mut link = Link::new(config, 1);
        link.write(vec![0; 100], MS(0));
        // 800 bits at 8 kbit/s = 100 ms on the wire, plus 10 ms.
        assert_eq!(link.poll_deliver(MS(109)), None);
    }

    #[test]
    fn link_should_deliver_once_arrived() {
        let config = LinkConfig {
            bandwidth_bps: 8_000,
            delay: MS(10),
            ..LinkConfig::default()
        };
        let mut link = Link::new(config, 1);
        link.write(vec![0; 100], MS(0));
        assert_eq!(link.poll_deliver(MS(110)).map(|m| m.len()), Some(100));
    }

    #[test]
    fn link_should_block_writes_when_buffer_is_full() {
        let config = LinkConfig {
            bandwidth_bps: 8_000,
            send_buffer: 150,
            ..LinkConfig::default()
        };
        let mut link = Link::new(config, 1);
        link.write(vec![0; 100], MS(0));
        link.write(vec![0; 100], MS(0));
        link.write(vec![0; 100], MS(0));
        assert!(!link.can_write());
    }

    #[test]
    fn lost_message_should_arrive_after_retransmit_delay() {
        let config = LinkConfig {
            bandwidth_bps: 8_000,
            delay: MS(10),
            loss: 1.0,
            retransmit_delay: MS(30),
            ..LinkConfig::default()
        };
        let mut link = Link::new(config, 1);
        link.write(vec![0; 100], MS(0));
        // Sent twice (2 x 100 ms) plus 10 ms delay plus 30 ms retransmit wait.
        assert_eq!(link.poll_deliver(MS(239)), None);
    }

    #[test]
    fn lost_message_should_hold_the_wire_for_the_resend() {
        let config = LinkConfig {
            bandwidth_bps: 8_000,
            loss: 1.0,
            ..LinkConfig::default()
        };
        let mut link = Link::new(config, 1);
        link.write(vec![0; 100], MS(0));
        link.write(vec![0; 100], MS(0));
        link.advance(MS(199));
        // The second message cannot start before the resend finishes at 200 ms.
        assert_eq!(link.in_flight.len(), 1);
    }

    #[test]
    fn link_should_keep_order_under_loss() {
        let config = LinkConfig {
            loss: 0.5,
            ..LinkConfig::default()
        };
        let mut link = Link::new(config, 7);
        for i in 0..50u8 {
            link.write(vec![i], MS(u64::from(i)));
        }
        let order: Vec<u8> = core::iter::from_fn(|| link.poll_deliver(MS(10_000)))
            .map(|m| m[0])
            .collect();
        assert_eq!(order, (0..50).collect::<Vec<_>>());
    }
}
