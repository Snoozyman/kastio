// SPDX-License-Identifier: GPL-3.0-or-later

//! Between the app and the player process it starts for each cast: the
//! player writes one JSON object per line on stdout, the app writes commands
//! on the player's stdin. Plain lines keep both ends easy to debug by hand.

use serde::{Deserialize, Serialize};

use crate::health::{Health, Level};

/// What the player reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum PlayerEvent {
    /// Connected to the phone; picture and sound follow.
    Casting,
    /// The latest measurement.
    Health(HealthReport),
    /// The cast is over; the player exits next.
    Ended { reason: String },
}

/// [`Health`] in plain numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthReport {
    pub level: LevelName,
    pub latency_ms: u64,
    pub rtt_ms: Option<u64>,
    pub fps: u32,
    pub kbps: u32,
    pub audio_ms: u64,
    pub underruns: u32,
    pub stalled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LevelName {
    Good,
    Fair,
    Poor,
}

impl From<&Health> for HealthReport {
    fn from(h: &Health) -> Self {
        let ms = |d: std::time::Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        Self {
            level: match h.level() {
                Level::Good => LevelName::Good,
                Level::Fair => LevelName::Fair,
                Level::Poor => LevelName::Poor,
            },
            latency_ms: ms(h.latency),
            rtt_ms: h.rtt.map(ms),
            fps: h.fps,
            kbps: h.kbps,
            audio_ms: ms(h.audio_buffer),
            underruns: h.underruns,
            stalled: h.is_stalled(),
        }
    }
}

/// The command the app sends to end the cast.
pub const END: &str = "end";

/// One line for stdout.
#[must_use]
pub fn encode(event: &PlayerEvent) -> String {
    serde_json::to_string(event).unwrap_or_default()
}

/// Reads a line from the player; anything else (a stray log line) is `None`.
#[must_use]
pub fn decode(line: &str) -> Option<PlayerEvent> {
    serde_json::from_str(line.trim()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn casting_should_round_trip() {
        assert_eq!(
            decode(&encode(&PlayerEvent::Casting)),
            Some(PlayerEvent::Casting)
        );
    }

    #[test]
    fn ended_should_carry_reason() {
        assert_eq!(
            encode(&PlayerEvent::Ended {
                reason: "closed on the phone".into()
            }),
            r#"{"event":"ended","reason":"closed on the phone"}"#
        );
    }

    #[test]
    fn health_should_round_trip() {
        let event = PlayerEvent::Health(HealthReport::from(&Health::default()));
        assert_eq!(decode(&encode(&event)), Some(event));
    }

    #[test]
    fn decode_should_ignore_other_lines() {
        assert_eq!(decode("audio: 236 callbacks"), None);
    }
}
