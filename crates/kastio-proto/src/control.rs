// SPDX-License-Identifier: MIT OR Apache-2.0

//! JSON control messages (spec: "Control messages" and "Field reference").
//!
//! Unknown fields and unknown `t` values are ignored, as the spec requires.
//! `limit`, `pause` and `resume` are outside the MVP profile and parse as
//! [`Control::Unknown`].

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

use crate::auth::{MAC_LEN, mac_from_base64, mac_to_base64};
use crate::wire::{Header, MessageType, WireError, encode_message};
use crate::{Nonce, Role, SessionId};

/// Largest integer the spec allows in JSON (below 2^53).
pub const MAX_JSON_INT: u64 = (1 << 53) - 1;

/// Longest device name in `hello`, in characters.
pub const MAX_NAME_CHARS: usize = 64;

/// Default playout delay when `select` leaves out `targetDelayMs`.
pub const DEFAULT_TARGET_DELAY_MS: u64 = 40;

/// A control message that cannot be parsed or encoded.
#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    /// The header does not say control.
    #[error("message type {0:?} is not control")]
    NotControl(MessageType),
    /// The framing is wrong.
    #[error(transparent)]
    Wire(#[from] WireError),
    /// The JSON is malformed, has a wrong type or breaks a field rule.
    #[error("malformed control message: {0}")]
    Json(#[from] serde_json::Error),
}

/// One parsed control message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Control {
    /// Opens the session and advertises capabilities.
    Hello(Hello),
    /// Proves knowledge of the pairing token.
    Auth(Auth),
    /// The source's choice of configuration for each track.
    Select(Select),
    /// The sink's decoders are set up for a `select`.
    Ready(Ready),
    /// Heartbeat and clock probe.
    Ping(Ping),
    /// Answer to a `ping`.
    Pong(Pong),
    /// Periodic receiver report from the sink.
    Stats(Stats),
    /// The sink asks for a new KEY frame.
    Keyframe(Keyframe),
    /// Reports a problem.
    Error(ErrorMessage),
    /// Ends the session cleanly.
    Bye(Bye),
    /// A `t` value this implementation does not handle. Never sent.
    #[serde(skip)]
    Unknown(String),
}

/// `hello`: protocol version, role, name, nonce and capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Protocol version as `major.minor`.
    pub ver: String,
    /// Sender's media role.
    pub role: Role,
    /// Human-readable device name, at most 64 characters.
    #[serde(deserialize_with = "device_name")]
    pub name: String,
    /// Random nonce for the `auth` proof.
    pub nonce: Nonce,
    /// Session id from the connect URI.
    pub session: SessionId,
    /// Video capabilities in order of preference.
    pub video: Vec<VideoCapability>,
    /// Audio capabilities in order of preference.
    pub audio: Vec<AudioCapability>,
    /// Optional features the sender supports.
    pub features: Vec<String>,
}

/// One entry of the `video` array in `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoCapability {
    /// Codec name, such as `h264`.
    pub codec: String,
    /// Codec profile, such as `high`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Codec level, such as `4.2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// Widest picture supported, in pixels.
    pub max_width: u32,
    /// Tallest picture supported, in pixels.
    pub max_height: u32,
    /// Highest frame rate supported.
    pub max_fps: u32,
}

/// One entry of the `audio` array in `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioCapability {
    /// Codec name, such as `aac-lc`.
    pub codec: String,
    /// Sample rates supported, in Hz, in order of preference.
    pub rates: Vec<u32>,
    /// Most channels supported.
    pub channels: u32,
}

/// `auth`: the sender's mac.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Auth {
    /// HMAC-SHA-256 proof, see [`crate::Transcript`].
    #[serde(serialize_with = "ser_mac", deserialize_with = "de_mac")]
    pub mac: [u8; MAC_LEN],
}

/// `select`: the configuration for each track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Select {
    /// Increasing from 1.
    #[serde(deserialize_with = "json_int")]
    pub select_id: u64,
    /// Playout delay the source suggests, in milliseconds.
    #[serde(default = "default_target_delay", deserialize_with = "json_int")]
    pub target_delay_ms: u64,
    /// One entry per track.
    pub tracks: Vec<Track>,
}

fn default_target_delay() -> u64 {
    DEFAULT_TARGET_DELAY_MS
}

/// One track in `select`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Track {
    /// A video track.
    Video(VideoTrack),
    /// An audio track.
    Audio(AudioTrack),
}

impl Track {
    /// Returns the track id used in media headers.
    #[must_use]
    pub const fn id(&self) -> u8 {
        match self {
            Self::Video(v) => v.id,
            Self::Audio(a) => a.id,
        }
    }
}

/// A video track in `select`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoTrack {
    /// Track id, 1 to 255.
    #[serde(deserialize_with = "track_id")]
    pub id: u8,
    /// Codec name.
    pub codec: String,
    /// Codec profile.
    pub profile: String,
    /// Picture width in pixels.
    pub width: u32,
    /// Picture height in pixels.
    pub height: u32,
    /// Frame rate.
    pub fps: u32,
    /// Bits per second.
    pub bitrate: u32,
}

/// An audio track in `select`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioTrack {
    /// Track id, 1 to 255.
    #[serde(deserialize_with = "track_id")]
    pub id: u8,
    /// Codec name.
    pub codec: String,
    /// Sample rate in Hz.
    pub rate: u32,
    /// Channel count.
    pub channels: u32,
    /// Bits per second.
    pub bitrate: u32,
}

/// `ready`: the sink is set up for this `select`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ready {
    /// The `selectId` being acknowledged.
    #[serde(deserialize_with = "json_int")]
    pub select_id: u64,
}

/// `ping`: heartbeat and clock probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ping {
    /// Probe id, echoed in `pong`.
    #[serde(deserialize_with = "json_int")]
    pub id: u64,
    /// Sender clock at sending, in microseconds.
    #[serde(deserialize_with = "json_int")]
    pub t0: u64,
}

/// `pong`: answer to a `ping`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pong {
    /// Copied from the `ping`.
    #[serde(deserialize_with = "json_int")]
    pub id: u64,
    /// Copied from the `ping`.
    #[serde(deserialize_with = "json_int")]
    pub t0: u64,
    /// Responder clock at receipt, in microseconds.
    #[serde(deserialize_with = "json_int")]
    pub t1: u64,
}

/// `stats`: periodic receiver report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    /// Per-track counters.
    pub tracks: Vec<TrackStats>,
    /// Media buffered ahead of playout, in milliseconds.
    #[serde(deserialize_with = "json_int")]
    pub buffer_ms: u64,
    /// Time to decode one frame, in milliseconds.
    #[serde(deserialize_with = "json_int")]
    pub decode_ms: u64,
    /// Measured end-to-end latency, in milliseconds.
    #[serde(deserialize_with = "json_int")]
    pub latency_ms: u64,
}

/// One track's counters in `stats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackStats {
    /// Track id.
    #[serde(deserialize_with = "track_id")]
    pub id: u8,
    /// Last `seq` received.
    #[serde(deserialize_with = "json_int")]
    pub seq: u64,
    /// Frames decoded.
    #[serde(deserialize_with = "json_int")]
    pub decoded: u64,
    /// Frames skipped.
    #[serde(deserialize_with = "json_int")]
    pub skipped: u64,
}

/// `keyframe`: ask for a new KEY frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keyframe {
    /// Track that needs a keyframe.
    #[serde(deserialize_with = "track_id")]
    pub track: u8,
}

/// `error`: reports a problem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorMessage {
    /// Error code from the spec's table, or 9000 and up for vendors.
    #[serde(deserialize_with = "json_int")]
    pub code: u64,
    /// Human-readable description.
    pub message: String,
    /// Whether the session ends.
    pub fatal: bool,
}

/// `bye`: ends the session cleanly.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Bye {
    /// Why the session ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Deserialize)]
struct Tag {
    t: String,
}

impl Control {
    /// Parses the JSON payload of a control message.
    ///
    /// # Errors
    ///
    /// Returns [`ControlError::Json`] if the JSON is malformed, lacks `t`, or
    /// a known message breaks a field rule.
    pub fn from_json(json: &[u8]) -> Result<Self, ControlError> {
        let Tag { t } = serde_json::from_slice(json)?;
        let message = match t.as_str() {
            "hello" => Self::Hello(serde_json::from_slice(json)?),
            "auth" => Self::Auth(serde_json::from_slice(json)?),
            "select" => Self::Select(serde_json::from_slice(json)?),
            "ready" => Self::Ready(serde_json::from_slice(json)?),
            "ping" => Self::Ping(serde_json::from_slice(json)?),
            "pong" => Self::Pong(serde_json::from_slice(json)?),
            "stats" => Self::Stats(serde_json::from_slice(json)?),
            "keyframe" => Self::Keyframe(serde_json::from_slice(json)?),
            "error" => Self::Error(serde_json::from_slice(json)?),
            "bye" => Self::Bye(serde_json::from_slice(json)?),
            _ => Self::Unknown(t),
        };
        Ok(message)
    }

    /// Parses a whole control message, header included.
    ///
    /// # Errors
    ///
    /// Returns [`ControlError`] if the framing is wrong, the type is not
    /// control, or the JSON does not parse.
    pub fn decode(message: &[u8]) -> Result<Self, ControlError> {
        let (header, payload) = Header::decode(message)?;
        if header.kind != MessageType::Control {
            return Err(ControlError::NotControl(header.kind));
        }
        Self::from_json(payload)
    }

    /// Serializes the JSON payload.
    ///
    /// # Errors
    ///
    /// Returns [`ControlError::Json`] for [`Control::Unknown`], which is never
    /// sent.
    pub fn to_json(&self) -> Result<Vec<u8>, ControlError> {
        Ok(serde_json::to_vec(self)?)
    }

    /// Encodes a whole control message, header included.
    ///
    /// # Errors
    ///
    /// Returns [`ControlError`] if the message is [`Control::Unknown`] or too
    /// large.
    pub fn encode(&self) -> Result<Vec<u8>, ControlError> {
        Ok(encode_message(&Header::control(), &self.to_json()?)?)
    }
}

impl Hello {
    /// Returns the major and minor version numbers, if `ver` is well formed.
    #[must_use]
    pub fn version(&self) -> Option<(u64, u64)> {
        let (major, minor) = self.ver.split_once('.')?;
        Some((major.parse().ok()?, minor.parse().ok()?))
    }
}

fn json_int<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    let value = u64::deserialize(d)?;
    if value > MAX_JSON_INT {
        return Err(D::Error::custom("integer must be below 2^53"));
    }
    Ok(value)
}

fn track_id<'de, D: Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    match u8::deserialize(d)? {
        0 => Err(D::Error::custom("track id must be 1 to 255")),
        id => Ok(id),
    }
}

fn device_name<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let name = String::deserialize(d)?;
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(D::Error::custom("name must be at most 64 characters"));
    }
    Ok(name)
}

fn ser_mac<S: serde::Serializer>(mac: &[u8; MAC_LEN], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&mac_to_base64(mac))
}

fn de_mac<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; MAC_LEN], D::Error> {
    let text = String::deserialize(d)?;
    mac_from_base64(&text).map_err(D::Error::custom)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: &str = r#"{
        "t": "hello", "ver": "0.1", "role": "sink", "name": "Living room TV",
        "nonce": "AAECAwQFBgcICQoLDA0ODw==",
        "session": "3f2a9c0e4b7d1a6f8e5c2b9d0a7f4e1c",
        "video": [{ "codec": "h264", "profile": "high", "level": "4.2",
                    "maxWidth": 1920, "maxHeight": 1080, "maxFps": 60 }],
        "audio": [{ "codec": "aac-lc", "rates": [48000, 44100], "channels": 2 },
                  { "codec": "opus", "rates": [48000], "channels": 2 }],
        "features": ["stats", "resume"]
    }"#;

    const SELECT: &str = r#"{
        "t": "select", "selectId": 1, "targetDelayMs": 40,
        "tracks": [
            { "id": 1, "kind": "video", "codec": "h264", "profile": "high",
              "width": 1920, "height": 1080, "fps": 60, "bitrate": 8000000 },
            { "id": 2, "kind": "audio", "codec": "aac-lc", "rate": 48000, "channels": 2,
              "bitrate": 128000 }
        ]
    }"#;

    fn parse(json: &str) -> Result<Control, ControlError> {
        Control::from_json(json.as_bytes())
    }

    #[test]
    fn hello_should_parse_spec_example() {
        let Ok(Control::Hello(hello)) = parse(HELLO) else {
            panic!("expected hello, got {:?}", parse(HELLO));
        };
        assert_eq!(hello.video[0].max_height, 1080);
    }

    #[test]
    fn hello_should_reject_name_over_64_characters() {
        let long = HELLO.replace("Living room TV", &"x".repeat(65));
        assert!(parse(&long).is_err());
    }

    #[test]
    fn hello_should_accept_name_of_64_multibyte_characters() {
        let name = HELLO.replace("Living room TV", &"ä".repeat(64));
        assert!(parse(&name).is_ok());
    }

    #[test]
    fn hello_should_reject_missing_session() {
        let missing = HELLO.replace(r#""session": "3f2a9c0e4b7d1a6f8e5c2b9d0a7f4e1c","#, "");
        assert!(parse(&missing).is_err());
    }

    #[test]
    fn hello_should_reject_short_nonce() {
        let short = HELLO.replace("AAECAwQFBgcICQoLDA0ODw==", "AAECAw==");
        assert!(parse(&short).is_err());
    }

    #[test]
    fn hello_version_should_split_major_and_minor() {
        let Ok(Control::Hello(hello)) = parse(HELLO) else {
            panic!("expected hello");
        };
        assert_eq!(hello.version(), Some((0, 1)));
    }

    #[test]
    fn select_should_parse_spec_example() {
        let Ok(Control::Select(select)) = parse(SELECT) else {
            panic!("expected select, got {:?}", parse(SELECT));
        };
        assert_eq!(
            select.tracks.iter().map(Track::id).collect::<Vec<_>>(),
            [1, 2]
        );
    }

    #[test]
    fn select_should_default_target_delay_to_40() {
        let without = SELECT.replace(r#""targetDelayMs": 40,"#, "");
        let Ok(Control::Select(select)) = parse(&without) else {
            panic!("expected select");
        };
        assert_eq!(select.target_delay_ms, 40);
    }

    #[test]
    fn select_should_reject_track_id_zero() {
        assert!(parse(&SELECT.replace(r#""id": 1,"#, r#""id": 0,"#)).is_err());
    }

    #[test]
    fn select_should_reject_audio_track_without_bitrate() {
        let without = SELECT.replace(r#""bitrate": 128000"#, r#""x": 0"#);
        assert_ne!(without, SELECT);
        assert!(parse(&without).is_err());
    }

    #[test]
    fn ping_should_reject_integer_of_2_pow_53() {
        assert!(parse(r#"{"t":"ping","id":1,"t0":9007199254740992}"#).is_err());
    }

    #[test]
    fn ping_should_accept_largest_json_integer() {
        assert!(parse(r#"{"t":"ping","id":1,"t0":9007199254740991}"#).is_ok());
    }

    #[test]
    fn ping_should_reject_negative_integer() {
        assert!(parse(r#"{"t":"ping","id":-1,"t0":0}"#).is_err());
    }

    #[test]
    fn unknown_fields_should_be_ignored() {
        let ready = parse(r#"{"t":"ready","selectId":3,"x-extra":{"a":[1]}}"#).unwrap();
        assert_eq!(ready, Control::Ready(Ready { select_id: 3 }));
    }

    #[test]
    fn unknown_t_should_parse_as_unknown() {
        assert_eq!(
            parse(r#"{"t":"x-vendor","a":1}"#).unwrap(),
            Control::Unknown("x-vendor".into())
        );
    }

    #[test]
    fn deferred_limit_should_parse_as_unknown() {
        assert_eq!(
            parse(r#"{"t":"limit","maxBitrate":1}"#).unwrap(),
            Control::Unknown("limit".into())
        );
    }

    #[test]
    fn missing_t_should_be_an_error() {
        assert!(parse(r#"{"selectId":1}"#).is_err());
    }

    #[test]
    fn non_object_json_should_be_an_error() {
        assert!(parse("[1,2]").is_err());
    }

    #[test]
    fn invalid_utf8_should_be_an_error() {
        assert!(Control::from_json(b"{\"t\":\"bye\",\"reason\":\"\xff\"}").is_err());
    }

    #[test]
    fn bye_without_reason_should_parse() {
        assert_eq!(
            parse(r#"{"t":"bye"}"#).unwrap(),
            Control::Bye(Bye::default())
        );
    }

    #[test]
    fn encode_should_round_trip_select() {
        let select = parse(SELECT).unwrap();
        assert_eq!(Control::decode(&select.encode().unwrap()).unwrap(), select);
    }

    #[test]
    fn encode_should_round_trip_hello() {
        let hello = parse(HELLO).unwrap();
        assert_eq!(Control::decode(&hello.encode().unwrap()).unwrap(), hello);
    }

    #[test]
    fn encode_should_round_trip_auth() {
        let auth = Control::Auth(Auth { mac: [9; 32] });
        assert_eq!(Control::decode(&auth.encode().unwrap()).unwrap(), auth);
    }

    #[test]
    fn encode_should_write_t_first() {
        let json = Control::Ready(Ready { select_id: 1 }).to_json().unwrap();
        assert_eq!(json, br#"{"t":"ready","selectId":1}"#);
    }

    #[test]
    fn encode_should_refuse_unknown() {
        assert!(Control::Unknown("x".into()).encode().is_err());
    }

    #[test]
    fn decode_should_reject_video_message() {
        let mut message = Control::Bye(Bye::default()).encode().unwrap();
        message[0] = 0x01;
        assert!(matches!(
            Control::decode(&message),
            Err(ControlError::NotControl(MessageType::Video))
        ));
    }
}
