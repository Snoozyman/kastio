// SPDX-License-Identifier: GPL-3.0-or-later

//! How the cast is doing, measured by the receiver every 200 ms: shown in
//! the status badge and sent to the phone in the protocol's `stats`.

use std::time::Duration;

/// The spec's latency target.
pub const TARGET_LATENCY: Duration = Duration::from_millis(150);
/// Beyond this the cast is clearly struggling.
const POOR_LATENCY: Duration = Duration::from_millis(400);
/// A round trip above this means a busy or distant network.
const SLOW_RTT: Duration = Duration::from_millis(50);
/// No media for this long counts as a stall.
const STALL: Duration = Duration::from_secs(1);
/// Underruns in the last few seconds that make it poor.
const MANY_UNDERRUNS: u32 = 3;

/// One measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Health {
    /// Capture to speaker (or to screen without sound).
    pub latency: Duration,
    /// Lowest round trip to the phone, once known.
    pub rtt: Option<Duration>,
    /// Pictures received per second.
    pub fps: u32,
    /// Media received, in kilobits per second.
    pub kbps: u32,
    /// Audio queued ahead of the speaker, including the device's delay.
    pub audio_buffer: Duration,
    /// The output device's own share of that (Bluetooth adds 100-200 ms).
    pub device: Duration,
    /// Audio underruns in the last five seconds.
    pub underruns: u32,
    /// Time since the last media message.
    pub silence: Duration,
}

/// The badge colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Good,
    Fair,
    Poor,
}

impl Health {
    /// No media for a while.
    #[must_use]
    pub fn is_stalled(&self) -> bool {
        self.silence >= STALL
    }

    #[must_use]
    pub fn level(&self) -> Level {
        if self.is_stalled() || self.latency > POOR_LATENCY || self.underruns >= MANY_UNDERRUNS {
            Level::Poor
        } else if self.latency > TARGET_LATENCY
            || self.underruns > 0
            || self.rtt.is_some_and(|r| r > SLOW_RTT)
        {
            Level::Fair
        } else {
            Level::Good
        }
    }

    /// The badge text, upper case for the bitmap font.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let rtt = self
            .rtt
            .map_or_else(|| "-".to_owned(), |r| format!("{} MS", r.as_millis()));
        let mbps = f64::from(self.kbps) / 1000.0;
        vec![
            format!(
                "{}  {} MS",
                match self.level() {
                    Level::Good => "GOOD",
                    Level::Fair => "FAIR",
                    Level::Poor if self.is_stalled() => "STALLED",
                    Level::Poor => "POOR",
                },
                self.latency.as_millis()
            ),
            format!("NETWORK RTT {rtt}"),
            format!("{} FPS  {mbps:.1} MBIT/S", self.fps),
            format!(
                "AUDIO {} MS  DEVICE {} MS",
                self.audio_buffer.saturating_sub(self.device).as_millis(),
                self.device.as_millis()
            ),
            format!("UNDERRUNS {}", self.underruns),
            "I: HIDE".to_owned(),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy() -> Health {
        Health {
            latency: Duration::from_millis(120),
            rtt: Some(Duration::from_millis(3)),
            fps: 30,
            kbps: 8_000,
            audio_buffer: Duration::from_millis(60),
            device: Duration::from_millis(20),
            underruns: 0,
            silence: Duration::from_millis(20),
        }
    }

    #[test]
    fn level_should_be_good_within_target() {
        assert_eq!(healthy().level(), Level::Good);
    }

    #[test]
    fn level_should_be_fair_above_target() {
        let h = Health {
            latency: Duration::from_millis(250),
            ..healthy()
        };
        assert_eq!(h.level(), Level::Fair);
    }

    #[test]
    fn level_should_be_fair_on_slow_network() {
        let h = Health {
            rtt: Some(Duration::from_millis(80)),
            ..healthy()
        };
        assert_eq!(h.level(), Level::Fair);
    }

    #[test]
    fn level_should_be_poor_when_stalled() {
        let h = Health {
            silence: Duration::from_secs(2),
            ..healthy()
        };
        assert_eq!(h.level(), Level::Poor);
    }

    #[test]
    fn level_should_be_poor_with_many_underruns() {
        let h = Health {
            underruns: 3,
            ..healthy()
        };
        assert_eq!(h.level(), Level::Poor);
    }

    #[test]
    fn lines_should_lead_with_level_and_latency() {
        assert_eq!(healthy().lines()[0], "GOOD  120 MS");
    }

    #[test]
    fn lines_should_say_stalled() {
        let h = Health {
            silence: Duration::from_secs(3),
            ..healthy()
        };
        assert!(h.lines()[0].starts_with("STALLED"));
    }
}
