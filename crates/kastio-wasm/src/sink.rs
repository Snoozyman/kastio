// SPDX-License-Identifier: MIT OR Apache-2.0

//! A sink session plus one live fMP4 muxer per track.

use std::collections::VecDeque;
use std::time::Duration;

use kastio_media::Muxer;
use kastio_media::aac::AudioConfig;
use kastio_media::annexb::parameter_sets;
use kastio_media::avc::{codec_string, decoder_config};
use kastio_media::mp4::TrackConfig;
use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{AudioCapability, Select, Track, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::{CloseReason, FEATURE_STATS, ReceiverReport};
use kastio_proto::{Config, Event, Flags, Header, Nonce, Role, Session, SessionId, State, Token};
use serde_json::{Value, json};
use wasm_bindgen::prelude::{JsError, wasm_bindgen};

#[derive(serde::Deserialize)]
struct CapabilitiesJson {
    video: Vec<VideoCapability>,
    #[serde(default)]
    audio: Vec<AudioCapability>,
}

/// Decoder configuration seen so far for one track.
#[derive(Default)]
struct TrackSetup {
    id: u8,
    config: Option<TrackConfig>,
    mime: Option<String>,
    muxer: Option<Muxer>,
}

/// One receiving session. All times are milliseconds from
/// `performance.now()`.
#[wasm_bindgen]
pub struct Sink {
    session: Session,
    select: Option<Select>,
    video: TrackSetup,
    audio: Option<TrackSetup>,
    tracks_announced: bool,
    /// Media that arrived before both init segments could be built.
    waiting: Vec<(Header, Vec<u8>)>,
    video_out: VecDeque<Vec<u8>>,
    audio_out: VecDeque<Vec<u8>>,
    events: VecDeque<String>,
}

fn at(ms: f64) -> Duration {
    Duration::from_secs_f64((ms / 1000.0).max(0.0))
}

#[wasm_bindgen]
impl Sink {
    /// Starts a session on a WebSocket that has just opened, and queues
    /// `hello`. `session_id` comes from the connect URI and `token` (base64url)
    /// from the launch parameters; `nonce` is 16 bytes from
    /// `crypto.getRandomValues`.
    ///
    /// # Errors
    ///
    /// Throws if the token, session id, nonce or capabilities are malformed.
    #[wasm_bindgen(constructor)]
    pub fn new(
        name: &str,
        session_id: &str,
        token: &str,
        capabilities_json: &str,
        nonce: &[u8],
        now_ms: f64,
    ) -> Result<Self, JsError> {
        let caps: CapabilitiesJson = serde_json::from_str(capabilities_json)?;
        let nonce: [u8; 16] = nonce
            .try_into()
            .map_err(|_| JsError::new("nonce must be 16 bytes"))?;
        let config = Config {
            role: Role::Sink,
            name: name.chars().take(64).collect(),
            token: Token::from_base64url(token)?,
            session: SessionId::parse(session_id)?,
            nonce: Nonce::from_bytes(nonce),
            capabilities: Capabilities {
                video: caps.video,
                audio: caps.audio,
            },
            features: vec![FEATURE_STATS.to_owned()],
            bitrate: BitrateLimits::default(),
            audio_bitrate: 0,
            target_delay_ms: 40,
        };
        Ok(Self {
            session: Session::new(config, at(now_ms)),
            select: None,
            video: TrackSetup::default(),
            audio: None,
            tracks_announced: false,
            waiting: Vec::new(),
            video_out: VecDeque::new(),
            audio_out: VecDeque::new(),
            events: VecDeque::new(),
        })
    }

    /// Feeds one binary WebSocket message.
    #[wasm_bindgen(js_name = handleInput)]
    pub fn handle_input(&mut self, message: &[u8], now_ms: f64) {
        self.session.handle_input(message, at(now_ms));
        self.drain();
    }

    /// Runs timers; call when [`Sink::poll_timeout`] says so.
    #[wasm_bindgen(js_name = handleTimeout)]
    pub fn handle_timeout(&mut self, now_ms: f64) {
        self.session.handle_timeout(at(now_ms));
        self.drain();
    }

    /// When to call [`Sink::handle_timeout`] next, in `performance.now()`
    /// milliseconds; undefined once closed.
    #[wasm_bindgen(js_name = pollTimeout)]
    #[must_use]
    pub fn poll_timeout(&self) -> Option<f64> {
        self.session
            .poll_timeout()
            .map(|d| d.as_secs_f64() * 1000.0)
    }

    /// Next message to send on the WebSocket.
    #[wasm_bindgen(js_name = pollTransmit)]
    pub fn poll_transmit(&mut self, now_ms: f64) -> Option<Vec<u8>> {
        self.session.poll_transmit(at(now_ms))
    }

    /// Next event as JSON: `state`, `peer`, `select`, `tracks` (MIME types for
    /// the SourceBuffers), `error`, or `closed`.
    #[wasm_bindgen(js_name = pollEvent)]
    pub fn poll_event(&mut self) -> Option<String> {
        self.events.pop_front()
    }

    /// Next fMP4 bytes for the video SourceBuffer; the first is its init
    /// segment.
    #[wasm_bindgen(js_name = pollVideo)]
    pub fn poll_video(&mut self) -> Option<Vec<u8>> {
        self.video_out.pop_front()
    }

    /// Next fMP4 bytes for the audio SourceBuffer; the first is its init
    /// segment.
    #[wasm_bindgen(js_name = pollAudio)]
    pub fn poll_audio(&mut self) -> Option<Vec<u8>> {
        self.audio_out.pop_front()
    }

    /// The app can play the selected codecs: send `ready`.
    ///
    /// # Errors
    ///
    /// Throws if `select_id` is not the pending select.
    pub fn ready(&mut self, select_id: f64, now_ms: f64) -> Result<(), JsError> {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "select ids are small integers from the select event"
        )]
        let id = select_id as u64;
        self.session.ready(id, at(now_ms))?;
        self.drain();
        Ok(())
    }

    /// Asks the phone for a new keyframe on the video track. A `keyframe`
    /// event with its time follows once it has been packaged.
    ///
    /// # Errors
    ///
    /// Throws unless the session is streaming with a video track.
    #[wasm_bindgen(js_name = requestKeyframe)]
    pub fn request_keyframe(&mut self) -> Result<(), JsError> {
        self.session.request_keyframe(self.video.id)?;
        Ok(())
    }

    /// Figures for the next `stats` report.
    #[wasm_bindgen(js_name = setReport)]
    pub fn set_report(&mut self, buffer_ms: u32, decode_ms: u32, latency_ms: u32) {
        self.session.set_receiver_report(ReceiverReport {
            buffer_ms: u64::from(buffer_ms),
            decode_ms: u64::from(decode_ms),
            latency_ms: u64::from(latency_ms),
        });
    }

    /// The WebSocket closed or failed.
    #[wasm_bindgen(js_name = carrierClosed)]
    pub fn carrier_closed(&mut self) {
        self.session.carrier_closed();
        self.drain();
    }

    /// Ends the session with `bye`.
    pub fn close(&mut self) {
        self.session.close(Some("receiver closed".into()));
        self.drain();
    }

    /// True once closed and nothing is left to send.
    #[wasm_bindgen(js_name = isFinished)]
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.session.is_finished()
    }
}

impl Sink {
    fn drain(&mut self) {
        while let Some(event) = self.session.poll_event() {
            self.on_event(event);
        }
    }

    fn emit(&mut self, value: &Value) {
        self.events.push_back(value.to_string());
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::StateChanged(state) => {
                let name = match state {
                    State::Connected => "connected",
                    State::Authenticating => "authenticating",
                    State::Negotiating => "negotiating",
                    State::Streaming => "streaming",
                    State::Closed => "closed",
                };
                self.emit(&json!({ "type": "state", "state": name }));
            }
            Event::PeerHello { name } => self.emit(&json!({ "type": "peer", "name": name })),
            Event::Select(select) => {
                for track in &select.tracks {
                    match track {
                        Track::Video(v) => self.video.id = v.id,
                        Track::Audio(a) => {
                            self.audio = Some(TrackSetup {
                                id: a.id,
                                ..TrackSetup::default()
                            });
                        }
                    }
                }
                let value = json!({ "type": "select", "selectId": select.select_id, "tracks": select.tracks });
                self.select = Some(select);
                self.emit(&value);
            }
            Event::Frame {
                header, payload, ..
            } => self.on_frame(header, payload),
            Event::PeerError(e) => {
                self.emit(&json!({ "type": "error", "code": e.code, "message": e.message }));
            }
            Event::Closed(reason) => {
                let (reason, code, message) = match reason {
                    CloseReason::PeerBye(r) => ("bye", 0, r.unwrap_or_default()),
                    CloseReason::LocalClose => ("local", 0, String::new()),
                    CloseReason::PeerError(e) | CloseReason::LocalError(e) => {
                        ("error", e.code, e.message)
                    }
                    CloseReason::Silence => ("silence", 0, "the phone stopped responding".into()),
                    CloseReason::CarrierClosed => ("carrier", 0, "the connection closed".into()),
                };
                self.emit(&json!({ "type": "closed", "reason": reason, "code": code, "message": message }));
            }
            // Source-only events; a sink never gets them.
            Event::KeyframeRequest { .. }
            | Event::Bitrate { .. }
            | Event::Stats(_)
            | Event::Input(_) => {}
        }
    }

    fn on_frame(&mut self, header: Header, payload: Vec<u8>) {
        if header.flags.contains(Flags::CONFIG) {
            if let Err(message) = self.on_config(header.track, &payload) {
                self.emit(&json!({ "type": "error", "code": 0, "message": message }));
            }
            self.try_start();
            return;
        }
        if self.tracks_announced {
            self.push(header, &payload);
        } else {
            self.waiting.push((header, payload));
        }
    }

    fn on_config(&mut self, track: u8, payload: &[u8]) -> Result<(), String> {
        if track == self.video.id {
            let (sps, pps) = parameter_sets(payload).ok_or("video CONFIG lacks SPS or PPS")?;
            let avcc = decoder_config(sps, pps).map_err(|e| e.to_string())?;
            let (width, height) = self.video_size();
            self.video.mime = codec_string(sps).map(|c| format!("video/mp4; codecs=\"{c}\""));
            self.video.config = Some(TrackConfig::Video {
                id: u32::from(track),
                width,
                height,
                avcc,
            });
        } else if let Some(audio) = self.audio.as_mut().filter(|a| a.id == track) {
            let parsed = AudioConfig::parse(payload).map_err(|e| e.to_string())?;
            audio.mime = Some(format!("audio/mp4; codecs=\"{}\"", parsed.codec_string()));
            audio.config = Some(TrackConfig::Audio {
                id: u32::from(track),
                sample_rate: parsed.sample_rate,
                channels: u16::from(parsed.channels),
                asc: payload.to_vec(),
            });
        }
        Ok(())
    }

    /// Announces the tracks once every selected track has its configuration,
    /// then flushes media that arrived early.
    fn try_start(&mut self) {
        if self.tracks_announced {
            return;
        }
        let fps = self.video_fps();
        let Some(video_config) = self.video.config.clone() else {
            return;
        };
        let audio_config = match &self.audio {
            Some(a) => match &a.config {
                Some(c) => Some(c.clone()),
                None => return,
            },
            None => None,
        };
        // Video is gapless: each frame waits for the next and lasts until it.
        // A phone only sends frames when the screen changes, and Chromium's
        // MSE treats a gap of more than twice the previous frame's duration
        // as a discontinuity and drops every frame until the next keyframe.
        // Audio arrives continuously, so it stays live.
        let video_muxer = Muxer::new(vec![video_config], fps);
        self.video_out.push_back(video_muxer.init_segment());
        self.video.muxer = Some(video_muxer);
        if let (Some(audio), Some(config)) = (self.audio.as_mut(), audio_config) {
            let muxer = Muxer::live(vec![config], fps);
            self.audio_out.push_back(muxer.init_segment());
            audio.muxer = Some(muxer);
        }
        self.tracks_announced = true;
        let value = json!({
            "type": "tracks",
            "video": self.video.mime,
            "audio": self.audio.as_ref().and_then(|a| a.mime.clone()),
        });
        self.emit(&value);
        for (header, payload) in std::mem::take(&mut self.waiting) {
            self.push(header, &payload);
        }
    }

    fn push(&mut self, header: Header, payload: &[u8]) {
        // Both muxers share the first frame's time as origin, keeping sync.
        let origin = header.pts;
        for setup in std::iter::once(&mut self.video).chain(self.audio.as_mut()) {
            if let Some(m) = setup.muxer.as_mut() {
                m.set_origin_once(origin);
            }
        }
        let key = header.flags.contains(Flags::KEY);
        let track = u32::from(header.track);
        if key && header.track == self.video.id {
            // Media time of this keyframe in the SourceBuffer, in seconds.
            let origin = self
                .video
                .muxer
                .as_ref()
                .and_then(Muxer::origin)
                .unwrap_or(header.pts);
            #[expect(
                clippy::cast_precision_loss,
                reason = "microseconds of a cast fit an f64 exactly"
            )]
            let time = header.pts.saturating_sub(origin) as f64 / 1e6;
            self.emit(&json!({ "type": "keyframe", "time": time }));
        }
        let result = if header.track == self.video.id {
            self.video
                .muxer
                .as_mut()
                .map(|m| (m.push(track, header.pts, key, payload), true))
        } else {
            self.audio
                .as_mut()
                .and_then(|a| a.muxer.as_mut())
                .map(|m| (m.push(track, header.pts, key, payload), false))
        };
        match result {
            Some((Ok(bytes), true)) if !bytes.is_empty() => self.video_out.push_back(bytes),
            Some((Ok(bytes), false)) if !bytes.is_empty() => self.audio_out.push_back(bytes),
            Some((Err(e), _)) => {
                let message = e.to_string();
                self.emit(&json!({ "type": "error", "code": 0, "message": message }));
            }
            _ => {}
        }
    }

    fn video_fps(&self) -> u32 {
        self.video_track().map_or(30, |v| v.2)
    }

    fn video_size(&self) -> (u16, u16) {
        self.video_track().map_or((1920, 1080), |v| {
            (
                u16::try_from(v.0).unwrap_or(1920),
                u16::try_from(v.1).unwrap_or(1080),
            )
        })
    }

    fn video_track(&self) -> Option<(u32, u32, u32)> {
        self.select.as_ref()?.tracks.iter().find_map(|t| match t {
            Track::Video(v) => Some((v.width, v.height, v.fps)),
            Track::Audio(_) => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use kastio_media::Muxer;
    use kastio_media::mp4::TrackConfig;

    /// tfdt and the first sample duration of a moof+mdat fragment.
    fn timing(fragment: &[u8]) -> (u64, u32) {
        let tfdt = fragment.windows(4).position(|w| w == b"tfdt").unwrap();
        let base = u64::from_be_bytes(fragment[tfdt + 8..tfdt + 16].try_into().unwrap());
        let trun = fragment.windows(4).position(|w| w == b"trun").unwrap();
        // trun: type, version+flags, sample count, data offset, then duration.
        let duration = u32::from_be_bytes(fragment[trun + 16..trun + 20].try_into().unwrap());
        (base, duration)
    }

    #[test]
    fn video_fragments_should_leave_no_gap_when_frames_pause() {
        let video = TrackConfig::Video {
            id: 1,
            width: 1920,
            height: 1080,
            avcc: vec![1, 0x64, 0, 0x28, 0xff, 0xe1, 0, 1, 0x67, 1, 0, 1, 0x68],
        };
        let mut muxer = Muxer::new(vec![video], 30);
        let frame = [0, 0, 0, 1, 0x41, 0];
        // 30 fps, then a still screen sends a frame only every 100 ms.
        let mut out = Vec::new();
        for pts in [0, 33_333, 66_666, 166_666, 266_666] {
            let bytes = muxer.push(1, pts, false, &frame).unwrap();
            if !bytes.is_empty() {
                out.push(timing(&bytes));
            }
        }
        let gapless = out.windows(2).all(|w| w[0].0 + u64::from(w[0].1) == w[1].0);
        assert!(gapless, "{out:?}");
    }
}
