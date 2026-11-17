// SPDX-License-Identifier: GPL-3.0-or-later

//! The app process: stays discoverable on the local network and, for each
//! cast a phone starts, runs a player process (`kastio play`) and follows its
//! reports. Its own window comes with gpui-kit; until then it logs.

use std::process::{ExitCode, Stdio};

use kastio_discovery::announce::{Announcer, Identity, SSDP_PORT};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::ipc::{self, PlayerEvent};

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
    runtime.block_on(async {
        loop {
            let announcer = match Announcer::bind(identity.clone(), SSDP_PORT).await {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("kastio: cannot announce: {e}");
                    return ExitCode::FAILURE;
                }
            };
            eprintln!("kastio: discoverable as \"{name}\"; cast from the phone");
            let launch = tokio::select! {
                launch = announcer.wait_for_launch() => launch,
                _ = tokio::signal::ctrl_c() => return ExitCode::SUCCESS,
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
            match play(&launch).await {
                Ok(Next::Wait) => {}
                Ok(Next::Quit) => return ExitCode::SUCCESS,
                Err(e) => eprintln!("kastio: player failed: {e}"),
            }
        }
    })
}

/// Runs one player for `launch` and follows it until it exits.
async fn play(launch: &str) -> Result<Next, String> {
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
                    Some(PlayerEvent::Casting) => eprintln!("kastio: casting"),
                    Some(PlayerEvent::Ended { reason }) => eprintln!("kastio: cast ended: {reason}"),
                    Some(PlayerEvent::Health(_)) | None => {}
                },
                // The player closed its stdout: it is exiting.
                Ok(None) | Err(_) => break,
            },
            _ = tokio::signal::ctrl_c(), if matches!(next, Next::Wait) => {
                let _ = stdin.write_all(format!("{}\n", ipc::END).as_bytes()).await;
                next = Next::Quit;
            }
        }
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    if !status.success() {
        eprintln!("kastio: player exited with {status}");
    }
    Ok(next)
}
