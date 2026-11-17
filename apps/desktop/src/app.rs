// SPDX-License-Identifier: GPL-3.0-or-later

//! The app process: stays discoverable on the local network and, for each
//! cast a phone starts, runs a player process (`kastio play`) and follows its
//! reports. A tray icon shows the status and offers End cast and Quit.

use std::process::{ExitCode, Stdio};
use std::time::Duration;

use kastio_discovery::announce::{Announcer, Identity, SSDP_PORT};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::ipc::{self, LevelName, PlayerEvent};
use crate::tray::{Action, Tray};

/// How often the tray menu is checked.
const TRAY_POLL: Duration = Duration::from_millis(100);

fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "desktop".into())
}

enum Next {
    Wait,
    Quit,
}

/// Runs until interrupted.
pub fn run(name: Option<String>) -> ExitCode {
    let host = host_name();
    let name = name.unwrap_or_else(|| host.clone());
    let identity = Identity::new(
        &format!("desktop:{host}"),
        name.clone(),
        "Kastio desktop".into(),
    );
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("kastio: no runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    // Without a tray (a desktop without one) the app still works from a terminal.
    let tray = Tray::new("Starting")
        .map_err(|e| eprintln!("kastio: no tray icon: {e}"))
        .ok();
    let tray = tray.as_ref();
    runtime.block_on(async {
        let mut poll = tokio::time::interval(TRAY_POLL);
        loop {
            let announcer = match Announcer::bind(identity.clone(), SSDP_PORT).await {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("kastio: cannot announce: {e}");
                    return ExitCode::FAILURE;
                }
            };
            eprintln!("kastio: discoverable as \"{name}\"; cast from the phone");
            if let Some(t) = tray {
                t.set_status(&format!("Discoverable as {name}"));
                t.set_casting(false);
            }
            let launch = loop {
                tokio::select! {
                    launch = announcer.wait_for_launch() => break launch,
                    _ = tokio::signal::ctrl_c() => return ExitCode::SUCCESS,
                    _ = poll.tick() => {
                        if tray.and_then(Tray::poll) == Some(Action::Quit) {
                            return ExitCode::SUCCESS;
                        }
                    }
                }
            };
            // Not discoverable while a cast runs: one cast at a time.
            drop(announcer);
            let launch = match launch {
                Ok(json) => json,
                Err(e) => {
                    eprintln!("kastio: launch failed: {e}");
                    continue;
                }
            };
            match play(&launch, tray, &mut poll).await {
                Ok(Next::Wait) => {}
                Ok(Next::Quit) => return ExitCode::SUCCESS,
                Err(e) => eprintln!("kastio: player failed: {e}"),
            }
        }
    })
}

/// Runs one player for `launch` and follows it until it exits.
async fn play(
    launch: &str,
    tray: Option<&Tray>,
    poll: &mut tokio::time::Interval,
) -> Result<Next, String> {
    if let Some(t) = tray {
        t.set_status("Connecting");
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(exe)
        .arg("play")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("player has no stdin")?;
    stdin
        .write_all(format!("{}\n", launch.trim()).as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let stdout = child.stdout.take().ok_or("player has no stdout")?;
    let mut lines = BufReader::new(stdout).lines();
    let mut next = Next::Wait;
    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => match ipc::decode(&line) {
                    Some(PlayerEvent::Casting) => {
                        eprintln!("kastio: casting");
                        if let Some(t) = tray {
                            t.set_status("Casting");
                            t.set_casting(true);
                        }
                    }
                    Some(PlayerEvent::Ended { reason }) => eprintln!("kastio: cast ended: {reason}"),
                    Some(PlayerEvent::Health(h)) => {
                        if let Some(t) = tray {
                            let level = match h.level {
                                LevelName::Good => "good",
                                LevelName::Fair => "fair",
                                LevelName::Poor if h.stalled => "stalled",
                                LevelName::Poor => "poor",
                            };
                            t.set_status(&format!("Casting · {} ms · {level}", h.latency_ms));
                        }
                    }
                    None => {}
                },
                // The player closed its stdout: it is exiting.
                Ok(None) | Err(_) => break,
            },
            _ = tokio::signal::ctrl_c(), if matches!(next, Next::Wait) => {
                let _ = stdin.write_all(format!("{}\n", ipc::END).as_bytes()).await;
                next = Next::Quit;
            }
            _ = poll.tick() => match tray.and_then(Tray::poll) {
                Some(Action::EndCast) => {
                    let _ = stdin.write_all(format!("{}\n", ipc::END).as_bytes()).await;
                }
                Some(Action::Quit) => {
                    let _ = stdin.write_all(format!("{}\n", ipc::END).as_bytes()).await;
                    next = Next::Quit;
                }
                None => {}
            },
        }
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    if !status.success() {
        eprintln!("kastio: player exited with {status}");
    }
    Ok(next)
}
