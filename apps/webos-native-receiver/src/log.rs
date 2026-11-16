// SPDX-License-Identifier: GPL-3.0-or-later

//! A plain log file. Native apps' stdout goes nowhere useful on the TV;
//! `/tmp/kastio-native-receiver.log` can be read over SSH.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const PATH: &str = "/tmp/kastio-native-receiver.log";

static FILE: OnceLock<Option<Mutex<File>>> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();

/// Writes one line with the time since start.
pub fn line(message: &str) {
    let start = START.get_or_init(Instant::now);
    let text = format!("{:>9.3} {message}\n", start.elapsed().as_secs_f64());
    eprint!("{text}");
    let file = FILE.get_or_init(|| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(PATH)
            .ok()
            .map(Mutex::new)
    });
    if let Some(file) = file {
        if let Ok(mut f) = file.lock() {
            let _ = f.write_all(text.as_bytes());
        }
    }
}

/// Formats and logs a line.
macro_rules! log {
    ($($arg:tt)*) => { $crate::log::line(&format!($($arg)*)) };
}
pub(crate) use log;
