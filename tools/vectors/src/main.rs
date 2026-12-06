// SPDX-License-Identifier: MIT OR Apache-2.0

//! Writes `spec/vectors/vectors.json`: byte-exact messages, auth macs and a
//! recorded session. Run it through `cargo xtask vectors`, and only after a
//! spec change has been approved.

#![forbid(unsafe_code)]

use std::process::ExitCode;
use std::time::Duration;
use std::{env, fs};

use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{
    AudioCapability, Auth, Bye, ErrorMessage, Keyframe, Ping, Pong, Ready, Stats, TrackStats,
    VideoCapability,
};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::FEATURE_STATS;
use kastio_proto::wire::encode_message;
use kastio_proto::{
    Button, Config, Control, Event, Flags, Header, MessageType, Nonce, Pointer, PointerKind, Role,
    Session, SessionId, Token, Transcript,
};
use serde_json::{Value, json};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let Some(out) = env::args().nth(1) else {
        eprintln!("usage: kastio-vectors <output.json>");
        return ExitCode::FAILURE;
    };
    match generate().and_then(|v| Ok(fs::write(&out, format!("{v:#}\n"))?)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kastio-vectors: {e}");
            ExitCode::FAILURE
        }
    }
}

fn generate() -> Result<Value> {
    Ok(json!({
        "description": "Golden vectors for the Kastio cast transport protocol v0.1. \
            Hex strings are whole messages, header included. See spec/vectors/README.md.",
        "protocolVersion": kastio_proto::PROTOCOL_VERSION,
        "messages": messages()?,
        "rejected": rejected()?,
        "auth": auth(),
        "sessions": [session()?],
    }))
}

// ---------------------------------------------------------------- messages

fn messages() -> Result<Vec<Value>> {
    let source = config(Role::Source);
    let sink = config(Role::Sink);
    let transcript = Transcript {
        source_nonce: &source.nonce,
        sink_nonce: &sink.nonce,
        session: &source.session,
    };
    let controls = [
        ("hello-source", "hello from a source", hello(&source)),
        ("hello-sink", "hello from a sink", hello(&sink)),
        (
            "auth-source",
            "auth from the source for the fixed transcript",
            Control::Auth(Auth {
                mac: transcript.mac(&source.token, Role::Source),
            }),
        ),
        ("select", "video and audio select", select()?),
        (
            "ready",
            "ready for select 1",
            Control::Ready(Ready { select_id: 1 }),
        ),
        (
            "ping",
            "ping",
            Control::Ping(Ping {
                id: 7,
                t0: 1_000_000,
            }),
        ),
        (
            "pong",
            "pong",
            Control::Pong(Pong {
                id: 7,
                t0: 1_000_000,
                t1: 5_000_250,
            }),
        ),
        (
            "stats",
            "stats with two tracks",
            Control::Stats(Stats {
                tracks: vec![
                    TrackStats {
                        id: 1,
                        seq: 120,
                        decoded: 118,
                        skipped: 2,
                    },
                    TrackStats {
                        id: 2,
                        seq: 230,
                        decoded: 230,
                        skipped: 0,
                    },
                ],
                buffer_ms: 45,
                decode_ms: 6,
                latency_ms: 142,
            }),
        ),
        (
            "keyframe",
            "keyframe request for track 1",
            Control::Keyframe(Keyframe { track: 1 }),
        ),
        (
            "error-fatal",
            "fatal authentication error",
            Control::Error(ErrorMessage {
                code: 1001,
                message: "authentication failed".into(),
                fatal: true,
            }),
        ),
        (
            "bye",
            "bye with reason",
            Control::Bye(Bye {
                reason: Some("user stopped".into()),
            }),
        ),
        (
            "bye-no-reason",
            "bye without reason",
            Control::Bye(Bye { reason: None }),
        ),
    ];
    let mut out = Vec::new();
    for (name, description, control) in controls {
        let bytes = control.encode()?;
        out.push(json!({
            "name": name,
            "description": description,
            "header": header_json(&Header::control()),
            "json": serde_json::from_slice::<Value>(&bytes[16..])?,
            "hex": hex(&bytes),
        }));
    }
    let media = [
        (
            "video-config",
            "H.264 SPS and PPS, CONFIG",
            Header {
                kind: MessageType::Video,
                flags: Flags::CONFIG,
                track: 1,
                seq: 0,
                pts: 1_000_000,
            },
            &[
                0, 0, 0, 1, 0x67, 0x64, 0, 0x28, 0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80,
            ][..],
        ),
        (
            "video-key",
            "IDR frame, KEY",
            Header {
                kind: MessageType::Video,
                flags: Flags::KEY,
                track: 1,
                seq: 1,
                pts: 1_000_000,
            },
            &[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00][..],
        ),
        (
            "video-delta",
            "P frame, no flags, seq and pts near their maxima",
            Header {
                kind: MessageType::Video,
                flags: Flags::NONE,
                track: 1,
                seq: u32::MAX,
                pts: (1 << 53) - 1,
            },
            &[0, 0, 0, 1, 0x41, 0x9a, 0x02][..],
        ),
        (
            "audio-frame",
            "raw AAC frame, KEY",
            Header {
                kind: MessageType::Audio,
                flags: Flags::KEY,
                track: 2,
                seq: 5,
                pts: 1_021_333,
            },
            &[0x21, 0x10, 0x04, 0x60][..],
        ),
        (
            "audio-config",
            "AudioSpecificConfig for AAC-LC 48 kHz stereo, CONFIG",
            Header {
                kind: MessageType::Audio,
                flags: Flags::CONFIG,
                track: 2,
                seq: 0,
                pts: 1_000_000,
            },
            &[0x11, 0x90][..],
        ),
    ];
    for (name, description, header, payload) in media {
        out.push(json!({
            "name": name,
            "description": description,
            "header": header_json(&header),
            "hex": hex(&encode_message(&header, payload)?),
        }));
    }
    let inputs = [
        (
            "input-press",
            "primary button pressed near the top left, input seq 0",
            0,
            Pointer {
                kind: PointerKind::Press(Button::Primary),
                x: 4096,
                y: 2048,
            },
        ),
        (
            "input-scroll",
            "scroll up by 120 and right by 8 pixels at the centre, input seq 1",
            1,
            Pointer {
                kind: PointerKind::Scroll { dx: 8, dy: -120 },
                x: 32768,
                y: 32768,
            },
        ),
    ];
    for (name, description, seq, pointer) in inputs {
        let header = Header {
            kind: MessageType::Input,
            flags: Flags::NONE,
            track: 0,
            seq,
            pts: 1_250_000,
        };
        out.push(json!({
            "name": name,
            "description": description,
            "header": header_json(&header),
            "pointer": pointer_json(&pointer),
            "hex": hex(&encode_message(&header, &pointer.encode())?),
        }));
    }
    Ok(out)
}

/// The payload's fields as the spec names them.
fn pointer_json(p: &Pointer) -> Value {
    let (kind, button, dx, dy) = match p.kind {
        PointerKind::Move => (1, 0, 0, 0),
        PointerKind::Press(b) => (2, button_byte(b), 0, 0),
        PointerKind::Release(b) => (3, button_byte(b), 0, 0),
        PointerKind::Scroll { dx, dy } => (4, 0, dx, dy),
    };
    json!({ "kind": kind, "button": button, "x": p.x, "y": p.y, "dx": dx, "dy": dy })
}

const fn button_byte(b: Button) -> u8 {
    match b {
        Button::Primary => 1,
        Button::Secondary => 2,
        Button::Middle => 3,
    }
}

/// Inputs a receiver must reject, or skip, as stated in `expect`.
fn rejected() -> Result<Vec<Value>> {
    let control = |json: &str| encode_message(&Header::control(), json.as_bytes());
    let cases: Vec<(&str, &str, &str, Vec<u8>)> = vec![
        (
            "truncated-header",
            "15 bytes, shorter than a header",
            "error-1003",
            vec![0; 15],
        ),
        (
            "json-not-object",
            "control payload is a JSON array",
            "error-1003",
            control("[1,2]")?,
        ),
        (
            "missing-t",
            "control object without t",
            "error-1003",
            control(r#"{"selectId":1}"#)?,
        ),
        (
            "ping-integer-2-pow-53",
            "integer equal to 2^53",
            "error-1003",
            control(r#"{"t":"ping","id":1,"t0":9007199254740992}"#)?,
        ),
        (
            "keyframe-track-zero",
            "track id 0",
            "error-1003",
            control(r#"{"t":"keyframe","track":0}"#)?,
        ),
        (
            "auth-short-mac",
            "mac of 16 bytes",
            "error-1003",
            control(r#"{"t":"auth","mac":"AAAAAAAAAAAAAAAAAAAAAA=="}"#)?,
        ),
        (
            "unknown-type",
            "message type 0x80",
            "skip",
            encode_message(
                &Header {
                    kind: MessageType::Other(0x80),
                    ..Header::control()
                },
                b"vendor",
            )?,
        ),
        (
            "unknown-control",
            "control name x-vendor",
            "skip",
            control(r#"{"t":"x-vendor","a":1}"#)?,
        ),
        (
            "unknown-field",
            "ready with an extra field",
            "accept",
            control(r#"{"t":"ready","selectId":1,"x-extra":true}"#)?,
        ),
        (
            "reserved-bits",
            "keyframe with reserved byte and flag bits set",
            "accept",
            {
                let mut m = Control::Keyframe(Keyframe { track: 1 }).encode()?;
                m[1] = 0xf8;
                m[3] = 0xff;
                m
            },
        ),
        (
            "input-short",
            "input message with a 9-byte payload",
            "skip",
            encode_message(
                &Header {
                    kind: MessageType::Input,
                    ..Header::control()
                },
                &[1, 0, 0, 0, 0, 0, 0, 0, 0],
            )?,
        ),
        (
            "input-unknown-kind",
            "input message of kind 9",
            "skip",
            encode_message(
                &Header {
                    kind: MessageType::Input,
                    ..Header::control()
                },
                &[9, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            )?,
        ),
    ];
    Ok(cases
        .into_iter()
        .map(|(name, description, expect, bytes)| {
            json!({ "name": name, "description": description, "expect": expect, "hex": hex(&bytes) })
        })
        .collect())
}

fn auth() -> Vec<Value> {
    let source = config(Role::Source);
    let sink = config(Role::Sink);
    let transcript = Transcript {
        source_nonce: &source.nonce,
        sink_nonce: &sink.nonce,
        session: &source.session,
    };
    [Role::Source, Role::Sink]
        .into_iter()
        .map(|role| {
            json!({
                "name": format!("mac-{}", role_name(role)),
                "token": source.token.to_base64url(),
                "sourceNonce": source.nonce.to_base64(),
                "sinkNonce": sink.nonce.to_base64(),
                "session": source.session.as_str(),
                "sender": role_name(role),
                "mac": kastio_proto::auth::mac_to_base64(&transcript.mac(&source.token, role)),
            })
        })
        .collect()
}

// ----------------------------------------------------------------- session

/// Records a whole session between two cores on a fake clock: handshake,
/// streaming, heartbeat, stats, a seq gap, a congestion drop and bye.
fn session() -> Result<Value> {
    let mut rec = Recorder::new(config(Role::Source), config(Role::Sink));
    rec.pump();
    rec.ready(1)?;
    rec.pump();
    let mut pts = 2_000_000;
    rec.send(1, Flags::CONFIG, pts, &[0, 0, 0, 1, 0x67, 0x64])?;
    rec.send(2, Flags::CONFIG, pts, &[0x11, 0x90])?;
    rec.send(1, Flags::KEY, pts, &[0, 0, 0, 1, 0x65, 0x88])?;
    rec.pump();
    for i in 0..6u8 {
        rec.advance(Duration::from_millis(33));
        pts += 33_333;
        rec.send(1, Flags::NONE, pts, &[0, 0, 0, 1, 0x41, i])?;
        rec.send(2, Flags::KEY, pts, &[0x21, i])?;
        rec.pump();
    }
    rec.advance(Duration::from_millis(1000));
    // The carrier stalls for 160 ms: congestion control drops and re-keys.
    rec.send(1, Flags::NONE, pts, &[0, 0, 0, 1, 0x41, 0x10])?;
    rec.now += Duration::from_millis(160);
    rec.send(1, Flags::NONE, pts + 160_000, &[0, 0, 0, 1, 0x41, 0x11])?;
    rec.pump();
    rec.send(1, Flags::KEY, pts + 166_000, &[0, 0, 0, 1, 0x65, 0x99])?;
    rec.pump();
    rec.advance(Duration::from_millis(200));
    rec.close_source("user stopped");
    rec.pump();
    Ok(json!({
        "name": "full-session",
        "description": "Handshake, select, streaming with stats and heartbeat, a congestion \
            drop with re-key, and bye. Replay one side by feeding it the steps addressed to it \
            and checking that what it sends matches the steps it sent.",
        "source": config_json(&rec.source_config),
        "sink": config_json(&rec.sink_config),
        "steps": rec.steps,
    }))
}

struct Recorder {
    source: Session,
    sink: Session,
    source_config: Config,
    sink_config: Config,
    now: Duration,
    steps: Vec<Value>,
}

impl Recorder {
    fn new(source: Config, sink: Config) -> Self {
        let now = Duration::from_secs(1);
        let mut rec = Self {
            source: Session::new(source.clone(), now),
            sink: Session::new(sink.clone(), now),
            source_config: source,
            sink_config: sink,
            now,
            steps: Vec::new(),
        };
        rec.steps.push(json!({ "atUs": us(now), "do": "open" }));
        rec
    }

    fn pump(&mut self) {
        loop {
            let mut moved = false;
            while let Some(bytes) = self.source.poll_transmit(self.now) {
                self.record_message("source", &bytes);
                self.sink.handle_input(&bytes, self.now);
                moved = true;
            }
            while let Some(bytes) = self.sink.poll_transmit(self.now) {
                self.record_message("sink", &bytes);
                self.source.handle_input(&bytes, self.now);
                moved = true;
            }
            while self.source.poll_event().is_some() {}
            while self.sink.poll_event().is_some() {}
            if !moved {
                break;
            }
        }
    }

    fn advance(&mut self, by: Duration) {
        self.now += by;
        self.steps
            .push(json!({ "atUs": us(self.now), "do": "timeout" }));
        self.source.handle_timeout(self.now);
        self.sink.handle_timeout(self.now);
        self.pump();
    }

    fn ready(&mut self, select_id: u64) -> Result {
        self.steps
            .push(json!({ "atUs": us(self.now), "do": "ready", "selectId": select_id }));
        self.sink.ready(select_id, self.now)?;
        Ok(())
    }

    fn send(&mut self, track: u8, flags: Flags, pts: u64, payload: &[u8]) -> Result {
        self.steps.push(json!({
            "atUs": us(self.now), "do": "send", "track": track, "flags": flags.bits(),
            "pts": pts, "payload": hex(payload),
        }));
        self.source
            .send_frame(track, flags, pts, payload, self.now)?;
        // Events are drained so the session's queues stay as in a real app.
        while let Some(event) = self.source.poll_event() {
            if matches!(event, Event::Closed(_)) {
                return Err("session closed while recording".into());
            }
        }
        Ok(())
    }

    fn close_source(&mut self, reason: &str) {
        self.steps
            .push(json!({ "atUs": us(self.now), "do": "close", "reason": reason }));
        self.source.close(Some(reason.into()));
    }

    fn record_message(&mut self, from: &str, bytes: &[u8]) {
        self.steps
            .push(json!({ "atUs": us(self.now), "from": from, "hex": hex(bytes) }));
    }
}

// ----------------------------------------------------------------- helpers

/// The fixed configuration both the generator and the replay test use.
fn config(role: Role) -> Config {
    let (name, nonce) = match role {
        Role::Source => ("Pixel phone", [0x5a; 16]),
        Role::Sink => ("Living room TV", [0xc3; 16]),
    };
    Config {
        role,
        name: name.into(),
        token: Token::from_bytes(core::array::from_fn(|i| u8::try_from(i).unwrap_or(0))),
        session: SessionId::from_bytes([
            0x3f, 0x2a, 0x9c, 0x0e, 0x4b, 0x7d, 0x1a, 0x6f, 0x8e, 0x5c, 0x2b, 0x9d, 0x0a, 0x7f,
            0x4e, 0x1c,
        ]),
        nonce: Nonce::from_bytes(nonce),
        capabilities: Capabilities {
            video: vec![VideoCapability {
                codec: "h264".into(),
                profile: Some("high".into()),
                level: Some("4.0".into()),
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

fn config_json(c: &Config) -> Value {
    json!({
        "role": role_name(c.role),
        "name": c.name,
        "token": c.token.to_base64url(),
        "session": c.session.as_str(),
        "nonce": c.nonce.to_base64(),
        "video": c.capabilities.video,
        "audio": c.capabilities.audio,
        "features": c.features,
        "startBitrate": c.bitrate.start,
        "minBitrate": c.bitrate.min,
        "maxBitrate": c.bitrate.max,
        "audioBitrate": c.audio_bitrate,
        "targetDelayMs": c.target_delay_ms,
    })
}

fn hello(c: &Config) -> Control {
    Control::Hello(kastio_proto::control::Hello {
        ver: kastio_proto::PROTOCOL_VERSION.into(),
        role: c.role,
        name: c.name.clone(),
        nonce: c.nonce,
        session: c.session.clone(),
        video: c.capabilities.video.clone(),
        audio: c.capabilities.audio.clone(),
        features: c.features.clone(),
    })
}

fn select() -> Result<Control> {
    let source = config(Role::Source);
    let sink = config(Role::Sink);
    let params = kastio_proto::negotiate::SelectParams {
        select_id: 1,
        video_bitrate: 6_000_000,
        audio_bitrate: 128_000,
        target_delay_ms: 40,
    };
    let select = kastio_proto::negotiate::choose(
        &source.capabilities,
        &sink.capabilities.video,
        &sink.capabilities.audio,
        params,
    )?;
    Ok(Control::Select(select))
}

fn header_json(h: &Header) -> Value {
    json!({ "type": h.kind.to_byte(), "flags": h.flags.bits(), "track": h.track, "seq": h.seq, "pts": h.pts })
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Source => "source",
        Role::Sink => "sink",
    }
}

fn us(t: Duration) -> u64 {
    u64::try_from(t.as_micros()).unwrap_or(u64::MAX)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
