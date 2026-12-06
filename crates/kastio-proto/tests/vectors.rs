// SPDX-License-Identifier: MIT OR Apache-2.0

//! Checks the core against the golden vectors in `spec/vectors/vectors.json`.

#![cfg(test)]

use std::time::Duration;

use kastio_proto::auth::{mac_from_base64, mac_to_base64};
use kastio_proto::congestion::BitrateLimits;
use kastio_proto::negotiate::Capabilities;
use kastio_proto::{
    Config, Control, Flags, Header, MessageType, Nonce, Pointer, Role, Session, SessionId, Token,
    Transcript,
};
use serde_json::Value;

fn vectors() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../spec/vectors/vectors.json"
    );
    let text = std::fs::read_to_string(path).expect("spec/vectors/vectors.json is readable");
    serde_json::from_str(&text).expect("vectors.json is valid JSON")
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex digit"))
        .collect()
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key]
        .as_str()
        .unwrap_or_else(|| panic!("{key} is a string in {v}"))
}

fn u64_of(v: &Value, key: &str) -> u64 {
    v[key]
        .as_u64()
        .unwrap_or_else(|| panic!("{key} is an integer in {v}"))
}

mod messages {
    use super::*;

    #[test]
    fn every_header_should_match_its_fields() {
        for m in vectors()["messages"].as_array().unwrap() {
            let bytes = unhex(str_of(m, "hex"));
            let (header, _) = Header::decode(&bytes).unwrap();
            let h = &m["header"];
            let expected = Header {
                kind: MessageType::from_byte(u8::try_from(u64_of(h, "type")).unwrap()),
                flags: Flags::from_bits(u8::try_from(u64_of(h, "flags")).unwrap()),
                track: u8::try_from(u64_of(h, "track")).unwrap(),
                seq: u32::try_from(u64_of(h, "seq")).unwrap(),
                pts: u64_of(h, "pts"),
            };
            assert_eq!(header, expected, "vector {}", m["name"]);
        }
    }

    #[test]
    fn every_header_should_re_encode_byte_exact() {
        for m in vectors()["messages"].as_array().unwrap() {
            let bytes = unhex(str_of(m, "hex"));
            let (header, _) = Header::decode(&bytes).unwrap();
            assert_eq!(header.encode(), bytes[..16], "vector {}", m["name"]);
        }
    }

    #[test]
    fn every_control_should_parse_to_its_json() {
        for m in vectors()["messages"].as_array().unwrap() {
            let Some(json) = m.get("json") else { continue };
            let bytes = unhex(str_of(m, "hex"));
            let control = Control::decode(&bytes)
                .unwrap_or_else(|e| panic!("vector {} does not parse: {e}", m["name"]));
            let reparsed: Value = serde_json::from_slice(&control.to_json().unwrap()).unwrap();
            assert_eq!(&reparsed, json, "vector {}", m["name"]);
        }
    }

    #[test]
    fn every_input_should_decode_to_its_fields_and_re_encode() {
        let inputs = vectors()["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m.get("pointer").is_some())
            .count();
        assert!(inputs > 0, "the vectors carry input messages");
        for m in vectors()["messages"].as_array().unwrap() {
            let Some(p) = m.get("pointer") else { continue };
            let bytes = unhex(str_of(m, "hex"));
            let payload = &bytes[16..];
            let pointer = Pointer::decode(payload)
                .unwrap_or_else(|| panic!("vector {} does not decode", m["name"]));
            assert_eq!(pointer.encode(), payload, "vector {}", m["name"]);
            let field = |key: &str| p[key].as_i64().unwrap();
            assert_eq!(
                (i64::from(payload[0]), i64::from(payload[1])),
                (field("kind"), field("button")),
                "vector {}",
                m["name"]
            );
            assert_eq!(
                (i64::from(pointer.x), i64::from(pointer.y)),
                (field("x"), field("y")),
                "vector {}",
                m["name"]
            );
            let (dx, dy) = match pointer.kind {
                kastio_proto::PointerKind::Scroll { dx, dy } => (dx, dy),
                _ => (0, 0),
            };
            assert_eq!(
                (i64::from(dx), i64::from(dy)),
                (field("dx"), field("dy")),
                "vector {}",
                m["name"]
            );
        }
    }

    #[test]
    fn every_control_should_re_encode_byte_exact() {
        for m in vectors()["messages"].as_array().unwrap() {
            if m.get("json").is_none() {
                continue;
            }
            let bytes = unhex(str_of(m, "hex"));
            let control = Control::decode(&bytes).unwrap();
            assert_eq!(control.encode().unwrap(), bytes, "vector {}", m["name"]);
        }
    }
}

mod rejected {
    use super::*;

    fn outcome(bytes: &[u8]) -> &'static str {
        match Header::decode(bytes) {
            Err(_) => "error-1003",
            Ok((h, payload)) if h.kind == MessageType::Input => match Pointer::decode(payload) {
                Some(_) => "accept",
                None => "skip",
            },
            Ok((h, _)) if h.kind != MessageType::Control => "skip",
            Ok(_) => match Control::decode(bytes) {
                Err(_) => "error-1003",
                Ok(Control::Unknown(_)) => "skip",
                Ok(_) => "accept",
            },
        }
    }

    #[test]
    fn every_case_should_have_its_expected_outcome() {
        for case in vectors()["rejected"].as_array().unwrap() {
            let bytes = unhex(str_of(case, "hex"));
            assert_eq!(
                outcome(&bytes),
                str_of(case, "expect"),
                "case {}",
                case["name"]
            );
        }
    }
}

mod auth {
    use super::*;

    #[test]
    fn every_mac_should_match() {
        for a in vectors()["auth"].as_array().unwrap() {
            let token = Token::from_base64url(str_of(a, "token")).unwrap();
            let source = Nonce::from_base64(str_of(a, "sourceNonce")).unwrap();
            let sink = Nonce::from_base64(str_of(a, "sinkNonce")).unwrap();
            let session = SessionId::parse(str_of(a, "session")).unwrap();
            let sender = role(str_of(a, "sender"));
            let transcript = Transcript {
                source_nonce: &source,
                sink_nonce: &sink,
                session: &session,
            };
            let mac = transcript.mac(&token, sender);
            assert_eq!(
                mac_to_base64(&mac),
                str_of(a, "mac"),
                "vector {}",
                a["name"]
            );
        }
    }

    #[test]
    fn every_mac_should_verify() {
        for a in vectors()["auth"].as_array().unwrap() {
            let token = Token::from_base64url(str_of(a, "token")).unwrap();
            let source = Nonce::from_base64(str_of(a, "sourceNonce")).unwrap();
            let sink = Nonce::from_base64(str_of(a, "sinkNonce")).unwrap();
            let session = SessionId::parse(str_of(a, "session")).unwrap();
            let transcript = Transcript {
                source_nonce: &source,
                sink_nonce: &sink,
                session: &session,
            };
            let mac = mac_from_base64(str_of(a, "mac")).unwrap();
            assert!(transcript.verify(&token, role(str_of(a, "sender")), &mac));
        }
    }
}

mod sessions {
    use super::*;

    fn config(c: &Value) -> Config {
        Config {
            role: role(str_of(c, "role")),
            name: str_of(c, "name").to_owned(),
            token: Token::from_base64url(str_of(c, "token")).unwrap(),
            session: SessionId::parse(str_of(c, "session")).unwrap(),
            nonce: Nonce::from_base64(str_of(c, "nonce")).unwrap(),
            capabilities: Capabilities {
                video: serde_json::from_value(c["video"].clone()).unwrap(),
                audio: serde_json::from_value(c["audio"].clone()).unwrap(),
            },
            features: serde_json::from_value(c["features"].clone()).unwrap(),
            bitrate: BitrateLimits {
                start: u32::try_from(u64_of(c, "startBitrate")).unwrap(),
                min: u32::try_from(u64_of(c, "minBitrate")).unwrap(),
                max: u32::try_from(u64_of(c, "maxBitrate")).unwrap(),
            },
            audio_bitrate: u32::try_from(u64_of(c, "audioBitrate")).unwrap(),
            target_delay_ms: u64_of(c, "targetDelayMs"),
        }
    }

    /// Drives one side through the recording: steps addressed to it are fed
    /// in, and every message it sent in the recording must come out
    /// byte-exact, in the same order.
    fn replay(recording: &Value, side: Role) {
        let me = match side {
            Role::Source => "source",
            Role::Sink => "sink",
        };
        let mut session: Option<Session> = None;
        for (i, step) in recording["steps"].as_array().unwrap().iter().enumerate() {
            let now = Duration::from_micros(u64_of(step, "atUs"));
            let what = step.get("do").and_then(Value::as_str);
            if what == Some("open") {
                session = Some(Session::new(config(&recording[me]), now));
                continue;
            }
            let s = session.as_mut().expect("open comes first");
            match (what, step.get("from").and_then(Value::as_str)) {
                (Some("timeout"), _) => s.handle_timeout(now),
                (Some("ready"), _) if side == Role::Sink => {
                    s.ready(u64_of(step, "selectId"), now).unwrap();
                }
                (Some("send"), _) if side == Role::Source => {
                    let flags = Flags::from_bits(u8::try_from(u64_of(step, "flags")).unwrap());
                    let track = u8::try_from(u64_of(step, "track")).unwrap();
                    let payload = unhex(str_of(step, "payload"));
                    s.send_frame(track, flags, u64_of(step, "pts"), &payload, now)
                        .unwrap();
                }
                (Some("close"), _) if side == Role::Source => {
                    s.close(Some(str_of(step, "reason").to_owned()));
                }
                (Some(_), _) => {}
                (None, Some(from)) if from == me => {
                    let sent = s.poll_transmit(now).map(|b| hex(&b));
                    assert_eq!(sent.as_deref(), Some(str_of(step, "hex")), "{me} step {i}");
                }
                (None, Some(_)) => s.handle_input(&unhex(str_of(step, "hex")), now),
                (None, None) => panic!("step {i} has neither do nor from"),
            }
            while s.poll_event().is_some() {}
        }
        let s = session.expect("recording opens a session");
        assert!(s.is_finished(), "{me} did not finish");
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn source_should_replay_byte_exact() {
        for recording in vectors()["sessions"].as_array().unwrap() {
            replay(recording, Role::Source);
        }
    }

    #[test]
    fn sink_should_replay_byte_exact() {
        for recording in vectors()["sessions"].as_array().unwrap() {
            replay(recording, Role::Sink);
        }
    }
}

fn role(name: &str) -> Role {
    match name {
        "source" => Role::Source,
        "sink" => Role::Sink,
        other => panic!("unknown role {other}"),
    }
}
