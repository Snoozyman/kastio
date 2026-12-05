// SPDX-License-Identifier: GPL-3.0-or-later

//! Kastio for the desktop.
//!
//! ```text
//! kastio [--name NAME]   the app: discoverable on the local network
//! kastio play            the player for one cast, started by the app
//! kastio cast [--tv NAME]   cast this screen to a TV (see `send`)
//! kastio settings        the settings window, opened from the tray
//! ```
//!
//! `KASTIO_LOG=error|warn|info|debug` sets how much it logs (see `logging`).
//!
//! The app and the player are separate processes: the player owns a winit
//! window and the main thread, which the app's own UI toolkit also needs
//! (macOS requires it), and a crash while decoding cannot take the app down.
//!
//! On Windows it is a GUI program, so starting it opens no console window;
//! its log goes to a file instead (see `logging`).

#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod audio;
mod health;
#[cfg(windows)]
mod hwdec;
mod ipc;
mod logging;
mod overlay;
mod player;
mod receiver;
mod render;
mod send;
mod settings;
mod sync;
mod tray;
mod update;
mod video;

use std::process::ExitCode;

fn main() -> ExitCode {
    logging::init();
    let mut args = std::env::args().skip(1);
    let mut name = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "play" => return player::run(),
            "cast" => return send::run(args),
            "settings" => return settings::run(),
            "--name" => name = args.next(),
            other => {
                eprintln!("kastio: unknown argument {other}\nusage: kastio [--name NAME]");
                return ExitCode::FAILURE;
            }
        }
    }
    app::run(name)
}
