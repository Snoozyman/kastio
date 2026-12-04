// SPDX-License-Identifier: GPL-3.0-or-later

//! Kastio's log lines on stderr, at the level `KASTIO_LOG` sets: `error`,
//! `warn`, `info` (the default), `debug`, `trace` or `off`. Debug adds what
//! repeats: each discovery search answered and the per-second cast stats.
//!
//! Only Kastio's own lines are printed; the libraries it uses (wgpu, egui,
//! rustls) log a great deal that is not meant for the user. The player, the
//! settings window and `kastio cast` inherit the variable from the app.

use log::{LevelFilter, Log, Metadata, Record};

/// The environment variable that sets the level.
pub const VARIABLE: &str = "KASTIO_LOG";

struct Stderr;

impl Log for Stderr {
    fn enabled(&self, metadata: &Metadata) -> bool {
        is_ours(metadata.target()) && metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record) {
        if self.enabled(record.metadata()) {
            eprintln!("{}", record.args());
        }
    }

    fn flush(&self) {}
}

static LOGGER: Stderr = Stderr;

/// Kastio's own crates: this app (the `kastio` binary) and `kastio_*`.
fn is_ours(target: &str) -> bool {
    target == "kastio" || target.starts_with("kastio::") || target.starts_with("kastio_")
}

/// The level a value of [`VARIABLE`] asks for; unset or unknown is `info`.
fn level(value: Option<&str>) -> LevelFilter {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("off") => LevelFilter::Off,
        Some("error") => LevelFilter::Error,
        Some("warn" | "warning") => LevelFilter::Warn,
        Some("debug") => LevelFilter::Debug,
        Some("trace") => LevelFilter::Trace,
        _ => LevelFilter::Info,
    }
}

/// Starts logging at the level [`VARIABLE`] sets. Call once, first thing.
pub fn init() {
    let value = std::env::var(VARIABLE).ok();
    // Fails only if a logger is set already, and then that one stays.
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(level(value.as_deref()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_reads_each_name_in_any_case() {
        assert_eq!(level(Some("DEBUG")), LevelFilter::Debug);
        assert_eq!(level(Some(" warn ")), LevelFilter::Warn);
        assert_eq!(level(Some("warning")), LevelFilter::Warn);
        assert_eq!(level(Some("off")), LevelFilter::Off);
        assert_eq!(level(Some("trace")), LevelFilter::Trace);
    }

    #[test]
    fn level_is_info_when_unset_or_unknown() {
        assert_eq!(level(None), LevelFilter::Info);
        assert_eq!(level(Some("loud")), LevelFilter::Info);
    }

    #[test]
    fn only_kastio_lines_are_ours() {
        assert!(is_ours("kastio"));
        assert!(is_ours("kastio::send::encode"));
        assert!(is_ours("kastio_discovery::announce"));
        assert!(!is_ours("wgpu_core::device"));
        assert!(!is_ours("rustls::client"));
        assert!(!is_ours("kastiofake"));
    }

    #[test]
    fn this_apps_own_lines_are_ours() {
        // log's target is the module path, which starts with the binary's crate name.
        assert!(is_ours(module_path!()), "{}", module_path!());
    }
}
