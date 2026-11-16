// SPDX-License-Identifier: MIT OR Apache-2.0

//! Send-queue-age congestion control (spec: "Latency and congestion
//! control"). Implements the MVP rows: raise, cut, drop and re-key.

use core::time::Duration;

/// Queue age below which the link counts as idle.
pub const LOW_AGE: Duration = Duration::from_millis(20);
/// How long the queue must stay below [`LOW_AGE`] before a raise.
pub const LOW_HOLD: Duration = Duration::from_secs(1);
/// Queue age above which the bitrate is cut to 70%.
pub const CUT_AGE: Duration = Duration::from_millis(60);
/// Queue age above which video is dropped and the bitrate halved.
pub const DROP_AGE: Duration = Duration::from_millis(150);
/// Minimum time between two cuts, so one backlog is not cut repeatedly
/// before the encoder has reacted.
pub const CUT_INTERVAL: Duration = Duration::from_millis(500);

/// Bitrate bounds for the video encoder, in bits per second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitrateLimits {
    /// Bitrate at the start of a session.
    pub start: u32,
    /// Floor.
    pub min: u32,
    /// Ceiling.
    pub max: u32,
}

impl Default for BitrateLimits {
    /// The MVP profile: start at 6 Mbit/s, floor 1 Mbit/s, ceiling 12 Mbit/s.
    fn default() -> Self {
        Self {
            start: 6_000_000,
            min: 1_000_000,
            max: 12_000_000,
        }
    }
}

/// What the source must do after a queue-age sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Nothing changes.
    Hold,
    /// Set the encoder to this higher bitrate.
    Raise(u32),
    /// Set the encoder to this lower bitrate.
    Cut(u32),
    /// Drop every queued video frame, set this bitrate and encode a keyframe.
    DropAndRekey(u32),
}

/// Decides bitrate changes from the age of the oldest queued media message.
#[derive(Debug, Clone)]
pub struct Controller {
    limits: BitrateLimits,
    bitrate: u32,
    low_since: Option<Duration>,
    last_cut: Option<Duration>,
}

impl Controller {
    /// Starts at `limits.start`, clamped into `[min, max]`.
    #[must_use]
    pub fn new(limits: BitrateLimits) -> Self {
        let max = limits.max.max(limits.min);
        let limits = BitrateLimits { max, ..limits };
        Self {
            bitrate: limits.start.clamp(limits.min, max),
            limits,
            low_since: None,
            last_cut: None,
        }
    }

    /// Current target bitrate in bits per second.
    #[must_use]
    pub const fn bitrate(&self) -> u32 {
        self.bitrate
    }

    /// Feeds one sample: the age of the oldest queued media message at `now`.
    pub fn on_sample(&mut self, age: Duration, now: Duration) -> Action {
        if age > DROP_AGE {
            self.low_since = None;
            self.last_cut = Some(now);
            self.bitrate = self.scaled(50);
            return Action::DropAndRekey(self.bitrate);
        }
        if age > CUT_AGE {
            self.low_since = None;
            let cooled = self
                .last_cut
                .is_none_or(|t| now.saturating_sub(t) >= CUT_INTERVAL);
            if !cooled || self.bitrate == self.limits.min {
                return Action::Hold;
            }
            self.last_cut = Some(now);
            self.bitrate = self.scaled(70);
            return Action::Cut(self.bitrate);
        }
        if age >= LOW_AGE {
            self.low_since = None;
            return Action::Hold;
        }
        let since = *self.low_since.get_or_insert(now);
        if now.saturating_sub(since) < LOW_HOLD || self.bitrate == self.limits.max {
            return Action::Hold;
        }
        self.low_since = Some(now);
        self.bitrate = self.scaled(105);
        Action::Raise(self.bitrate)
    }

    fn scaled(&self, percent: u64) -> u32 {
        let scaled = u64::from(self.bitrate) * percent / 100;
        let clamped = scaled.clamp(u64::from(self.limits.min), u64::from(self.limits.max));
        u32::try_from(clamped).unwrap_or(self.limits.max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    fn controller() -> Controller {
        Controller::new(BitrateLimits::default())
    }

    #[test]
    fn new_should_clamp_start_into_limits() {
        let c = Controller::new(BitrateLimits {
            start: 50,
            min: 100,
            max: 200,
        });
        assert_eq!(c.bitrate(), 100);
    }

    #[test]
    fn short_idle_should_hold() {
        let mut c = controller();
        c.on_sample(MS(5), MS(0));
        assert_eq!(c.on_sample(MS(5), MS(999)), Action::Hold);
    }

    #[test]
    fn one_second_idle_should_raise_five_percent() {
        let mut c = controller();
        c.on_sample(MS(5), MS(0));
        assert_eq!(c.on_sample(MS(5), MS(1000)), Action::Raise(6_300_000));
    }

    #[test]
    fn raise_should_wait_another_second() {
        let mut c = controller();
        c.on_sample(MS(5), MS(0));
        c.on_sample(MS(5), MS(1000));
        assert_eq!(c.on_sample(MS(5), MS(1500)), Action::Hold);
    }

    #[test]
    fn moderate_age_should_reset_idle_timer() {
        let mut c = controller();
        c.on_sample(MS(5), MS(0));
        c.on_sample(MS(30), MS(500));
        assert_eq!(c.on_sample(MS(5), MS(1000)), Action::Hold);
    }

    #[test]
    fn raise_should_stop_at_max() {
        let mut c = Controller::new(BitrateLimits {
            start: 1000,
            min: 100,
            max: 1020,
        });
        c.on_sample(MS(0), MS(0));
        assert_eq!(c.on_sample(MS(0), MS(1000)), Action::Raise(1020));
    }

    #[test]
    fn at_max_should_hold_when_idle() {
        let mut c = Controller::new(BitrateLimits {
            start: 1000,
            min: 100,
            max: 1000,
        });
        c.on_sample(MS(0), MS(0));
        assert_eq!(c.on_sample(MS(0), MS(1000)), Action::Hold);
    }

    #[test]
    fn age_over_60_ms_should_cut_to_70_percent() {
        assert_eq!(
            controller().on_sample(MS(61), MS(0)),
            Action::Cut(4_200_000)
        );
    }

    #[test]
    fn age_of_exactly_60_ms_should_hold() {
        assert_eq!(controller().on_sample(MS(60), MS(0)), Action::Hold);
    }

    #[test]
    fn second_cut_should_wait_500_ms() {
        let mut c = controller();
        c.on_sample(MS(61), MS(0));
        assert_eq!(c.on_sample(MS(61), MS(499)), Action::Hold);
    }

    #[test]
    fn second_cut_should_follow_after_500_ms() {
        let mut c = controller();
        c.on_sample(MS(61), MS(0));
        assert_eq!(c.on_sample(MS(61), MS(500)), Action::Cut(2_940_000));
    }

    #[test]
    fn cut_should_stop_at_min() {
        let mut c = Controller::new(BitrateLimits {
            start: 1100,
            min: 1000,
            max: 2000,
        });
        assert_eq!(c.on_sample(MS(61), MS(0)), Action::Cut(1000));
    }

    #[test]
    fn age_over_150_ms_should_drop_and_halve() {
        assert_eq!(
            controller().on_sample(MS(151), MS(0)),
            Action::DropAndRekey(3_000_000)
        );
    }

    #[test]
    fn drop_should_apply_even_right_after_a_cut() {
        let mut c = controller();
        c.on_sample(MS(61), MS(0));
        assert_eq!(
            c.on_sample(MS(151), MS(10)),
            Action::DropAndRekey(2_100_000)
        );
    }

    #[test]
    fn drop_should_respect_min() {
        let mut c = Controller::new(BitrateLimits {
            start: 1500,
            min: 1000,
            max: 2000,
        });
        assert_eq!(c.on_sample(MS(151), MS(0)), Action::DropAndRekey(1000));
    }
}
