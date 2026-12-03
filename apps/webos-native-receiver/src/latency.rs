// SPDX-License-Identifier: GPL-3.0-or-later

//! What the receiver reports in `stats`: how much audio NDL still holds, and
//! how old media is by the time it plays. Audio is the master clock, so the
//! audio queue is the buffer that grows when the TV plays slower than the
//! phone captures.

use std::time::Duration;

/// PCM bytes per millisecond as fed to NDL: 48 kHz, 2 channels, 16-bit.
pub const PCM_BYTES_PER_MS: u64 = 48 * 2 * 2;

/// Milliseconds of PCM queued in NDL, from its total and available buffer
/// sizes in bytes. `None` when the figures do not make sense.
#[must_use]
pub fn queued_audio_ms(total: i32, available: i32) -> Option<u64> {
    if total <= 0 || available < 0 || available > total {
        return None;
    }
    let queued = u64::try_from(total - available).ok()?;
    Some(queued / PCM_BYTES_PER_MS)
}

/// How old a frame is when handed to NDL: `now` minus its capture time on
/// our clock (`render_at` minus the playout delay). The core never schedules
/// a frame in the past, so for a late frame this reads as `delay`.
#[must_use]
pub fn handoff_age_ms(now: Duration, render_at: Duration, delay: Duration) -> u64 {
    let captured = render_at.saturating_sub(delay);
    u64::try_from(now.saturating_sub(captured).as_millis()).unwrap_or(u64::MAX)
}

/// The most audio worth keeping queued in NDL: three AAC frames (21 ms each)
/// rides out network jitter on a LAN. NDL plays video against its audio
/// clock, so every millisecond queued here also delays the picture.
pub const MAX_QUEUED_AUDIO_MS: u64 = 64;

/// True when a decoded audio frame should be dropped instead of queued:
/// NDL already holds more than [`MAX_QUEUED_AUDIO_MS`]. Audio arrives as fast
/// as NDL plays it, so a backlog (from start-up) never drains on its own.
#[must_use]
pub fn should_trim_audio(queued_ms: Option<u64>) -> bool {
    queued_ms.is_some_and(|q| q > MAX_QUEUED_AUDIO_MS)
}

/// End-to-end latency: age at hand-off plus the audio still queued ahead of it.
#[must_use]
pub const fn latency_ms(handoff_age_ms: u64, queued_audio_ms: u64) -> u64 {
    handoff_age_ms.saturating_add(queued_audio_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_audio_ms_should_convert_bytes() {
        // 192 000 bytes is one second of 48 kHz stereo S16.
        assert_eq!(queued_audio_ms(200_000, 8_000), Some(1000));
    }

    #[test]
    fn queued_audio_ms_should_be_zero_when_empty() {
        assert_eq!(queued_audio_ms(65_536, 65_536), Some(0));
    }

    #[test]
    fn queued_audio_ms_should_reject_available_above_total() {
        assert_eq!(queued_audio_ms(100, 200), None);
    }

    #[test]
    fn should_trim_audio_when_the_queue_is_over_the_cap() {
        assert!(should_trim_audio(Some(128)));
    }

    #[test]
    fn should_not_trim_audio_at_the_cap() {
        assert!(!should_trim_audio(Some(MAX_QUEUED_AUDIO_MS)));
    }

    #[test]
    fn should_not_trim_audio_without_a_reading() {
        assert!(!should_trim_audio(None));
    }

    #[test]
    fn queued_audio_ms_should_reject_unknown_total() {
        assert_eq!(queued_audio_ms(0, 0), None);
    }

    #[test]
    fn handoff_age_should_subtract_capture_time() {
        let age = handoff_age_ms(
            Duration::from_millis(1_030),
            Duration::from_millis(1_040),
            Duration::from_millis(40),
        );
        assert_eq!(age, 30);
    }

    #[test]
    fn handoff_age_should_not_underflow() {
        assert_eq!(
            handoff_age_ms(Duration::ZERO, Duration::from_secs(5), Duration::ZERO),
            0
        );
    }

    #[test]
    fn latency_should_add_queue_to_age() {
        assert_eq!(latency_ms(30, 970), 1000);
    }
}
