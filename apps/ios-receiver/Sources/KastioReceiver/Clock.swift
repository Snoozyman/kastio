// SPDX-License-Identifier: GPL-3.0-or-later

import Darwin

/// Microseconds on `CLOCK_MONOTONIC`, the clock the Rust core reads and the
/// one `render_at_us` is expressed on.
func monotonicMicros() -> UInt64 {
    var t = timespec()
    clock_gettime(CLOCK_MONOTONIC, &t)
    return UInt64(t.tv_sec) * 1_000_000 + UInt64(t.tv_nsec) / 1_000
}
