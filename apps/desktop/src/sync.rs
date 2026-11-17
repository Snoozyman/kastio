// SPDX-License-Identifier: GPL-3.0-or-later

//! Audio-led timing, as the spec's "Timing and A/V sync" asks: the audio
//! being heard is the clock, a picture is shown once that clock reaches its
//! timestamp, and the audio buffer never grows past twice its target.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The smallest playout buffer the receiver aims for (the spec's default).
pub const MIN_TARGET_MS: u64 = 40;
/// The largest it grows to on a jittery network.
pub const MAX_TARGET_MS: u64 = 200;
/// Growth after each underrun.
const GROW_MS: u64 = 20;
/// Shrink step after a quiet period.
const SHRINK_MS: u64 = 5;
/// How long the buffer must stay without underruns before it shrinks.
const QUIET: Duration = Duration::from_secs(10);
/// The window over which the buffer's low point is measured.
const WINDOW: Duration = Duration::from_secs(1);

/// Keeps the audio buffer as small as the network allows. The target grows
/// after an underrun and shrinks after a quiet spell. Drift is judged by the
/// buffer's low point over a second, not its peaks, so a burst of packets
/// from Wi-Fi is not mistaken for drift; the spec's rule (never let the
/// buffer settle above twice the target) then drops back to the target.
#[derive(Debug, Clone)]
pub struct Buffer {
    target_ms: u64,
    low_ms: u64,
    window_start: Instant,
    last_underrun: Instant,
}

impl Buffer {
    #[must_use]
    pub fn new(now: Instant) -> Self {
        Self {
            target_ms: MIN_TARGET_MS,
            low_ms: u64::MAX,
            window_start: now,
            last_underrun: now,
        }
    }

    #[must_use]
    pub const fn target_ms(&self) -> u64 {
        self.target_ms
    }

    /// The queue ran dry.
    pub fn underrun(&mut self, now: Instant) {
        self.target_ms = (self.target_ms + GROW_MS).min(MAX_TARGET_MS);
        self.last_underrun = now;
        self.low_ms = u64::MAX;
        self.window_start = now;
    }

    /// Notes the buffer level; returns how many milliseconds to drop now.
    pub fn observe(&mut self, queued_ms: u64, now: Instant) -> u64 {
        self.low_ms = self.low_ms.min(queued_ms);
        if now.saturating_duration_since(self.window_start) < WINDOW {
            return 0;
        }
        let low = self.low_ms;
        self.low_ms = u64::MAX;
        self.window_start = now;
        if now.saturating_duration_since(self.last_underrun) >= QUIET
            && self.target_ms > MIN_TARGET_MS
        {
            self.target_ms = (self.target_ms - SHRINK_MS).max(MIN_TARGET_MS);
            self.last_underrun = now;
        }
        if low > 2 * self.target_ms {
            low - self.target_ms
        } else {
            0
        }
    }
}

/// The source timestamp being heard at a moment on our clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockSample {
    pub pts_us: u64,
    pub at: Instant,
}

impl ClockSample {
    /// The source timestamp being heard at `now`.
    #[must_use]
    pub fn pts_at(&self, now: Instant) -> u64 {
        let elapsed = now.saturating_duration_since(self.at);
        self.pts_us
            .saturating_add(u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX))
    }
}

/// The audio clock, written by the audio callback and read by the window;
/// `None` while no audio is playing.
pub type SharedClock = Arc<Mutex<Option<ClockSample>>>;

#[must_use]
pub fn read(clock: &SharedClock) -> Option<ClockSample> {
    *clock.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn write(clock: &SharedClock, sample: Option<ClockSample>) {
    *clock.lock().unwrap_or_else(PoisonError::into_inner) = sample;
}

/// What to do with the queued pictures at clock time `now_us`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    /// Show the picture at this index; the ones before it are superseded.
    pub show: Option<usize>,
    /// How long until the next queued picture is due.
    pub wait_us: Option<u64>,
}

/// Picks the newest picture whose time has come. `pts` are the queued
/// pictures' timestamps in arrival order (rising). Late pictures are shown at
/// once; older due pictures are dropped in favour of the newest, so a backlog
/// is never played out slowly.
#[must_use]
pub fn choose(pts: &[u64], now_us: u64) -> Choice {
    let due = pts.iter().take_while(|&&p| p <= now_us).count();
    Choice {
        show: due.checked_sub(1),
        wait_us: pts.get(due).map(|&p| p - now_us),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choose_should_wait_for_future_picture() {
        assert_eq!(
            choose(&[1_000_000], 990_000),
            Choice {
                show: None,
                wait_us: Some(10_000)
            }
        );
    }

    #[test]
    fn choose_should_show_newest_due_picture() {
        assert_eq!(
            choose(&[100, 200, 300, 400], 350),
            Choice {
                show: Some(2),
                wait_us: Some(50)
            }
        );
    }

    #[test]
    fn choose_should_show_late_picture_at_once() {
        assert_eq!(choose(&[100], 1_000_000).show, Some(0));
    }

    #[test]
    fn choose_should_do_nothing_when_empty() {
        assert_eq!(
            choose(&[], 5),
            Choice {
                show: None,
                wait_us: None
            }
        );
    }

    #[test]
    fn clock_should_advance_with_time() {
        let at = Instant::now();
        let sample = ClockSample { pts_us: 1_000, at };
        assert_eq!(sample.pts_at(at + Duration::from_millis(5)), 6_000);
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn buffer_should_ignore_a_burst() {
        let t = Instant::now();
        let mut b = Buffer::new(t);
        b.observe(30, t);
        // A burst raises the level briefly; the low point over the window stays low.
        b.observe(150, t + ms(500));
        assert_eq!(b.observe(30, t + ms(1000)), 0);
    }

    #[test]
    fn buffer_should_drop_sustained_excess_back_to_target() {
        let t = Instant::now();
        let mut b = Buffer::new(t);
        b.observe(130, t);
        assert_eq!(b.observe(120, t + ms(1000)), 80);
    }

    #[test]
    fn buffer_should_grow_after_underrun() {
        let t = Instant::now();
        let mut b = Buffer::new(t);
        b.underrun(t);
        b.underrun(t);
        assert_eq!(b.target_ms(), 80);
    }

    #[test]
    fn buffer_should_not_grow_past_maximum() {
        let t = Instant::now();
        let mut b = Buffer::new(t);
        for _ in 0..50 {
            b.underrun(t);
        }
        assert_eq!(b.target_ms(), MAX_TARGET_MS);
    }

    #[test]
    fn buffer_should_shrink_after_quiet_spell() {
        let t = Instant::now();
        let mut b = Buffer::new(t);
        b.underrun(t);
        b.observe(60, t + ms(10_000));
        assert_eq!(b.target_ms(), 55);
    }
}
