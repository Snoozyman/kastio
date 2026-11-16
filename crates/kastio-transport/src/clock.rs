// SPDX-License-Identifier: MIT OR Apache-2.0

//! The session clock.

use std::time::Duration;

/// Time on `CLOCK_MONOTONIC`, the clock behind Android's `System.nanoTime`
/// and so behind `MediaCodec` timestamps. Source `pts` values must use it.
#[cfg(unix)]
#[must_use]
pub fn now() -> Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let secs = u64::try_from(t.tv_sec).unwrap_or(0);
    let nanos = u32::try_from(t.tv_nsec).unwrap_or(0);
    Duration::new(secs, nanos)
}

/// Time since the first call, where no monotonic system clock is exposed.
#[cfg(not(unix))]
#[must_use]
pub fn now() -> Duration {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}
