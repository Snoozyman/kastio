// SPDX-License-Identifier: GPL-3.0-or-later

//! Asking a running `kastio cast` to end cleanly, so it says bye and switches
//! the TV back. On Unix that is SIGTERM. Windows has no SIGTERM, so there the
//! app gives the cast a stdin pipe and closes it.

use tokio::process::{Child, Command};

/// Set by the app on a cast it starts, so the cast ends when its stdin
/// closes. A cast run from a console keeps its console stdin and ends on
/// Ctrl+C instead.
#[cfg(windows)]
const STOP_ON_STDIN: &str = "KASTIO_STOP_ON_STDIN";

/// Prepares a `kastio cast` command so [`request`] can stop it.
pub fn prepare(command: &mut Command) {
    #[cfg(unix)]
    command.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    command
        .stdin(std::process::Stdio::piped())
        .env(STOP_ON_STDIN, "1");
}

/// Asks a cast started with [`prepare`] to end. It may already have exited.
pub fn request(child: &mut Child) {
    #[cfg(unix)]
    {
        let pid = child
            .id()
            .and_then(|pid| i32::try_from(pid).ok())
            .and_then(rustix::process::Pid::from_raw);
        if let Some(pid) = pid {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        }
    }
    #[cfg(windows)]
    drop(child.stdin.take());
}

/// Resolves when the app asks this cast to end.
pub async fn requested() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                terminate.recv().await;
            }
            Err(e) => {
                log::warn!("cast: cannot watch for SIGTERM: {e}");
                std::future::pending::<()>().await;
            }
        }
    }
    #[cfg(windows)]
    {
        use tokio::io::AsyncReadExt;
        if std::env::var_os(STOP_ON_STDIN).is_none() {
            return std::future::pending().await;
        }
        let mut stdin = tokio::io::stdin();
        let mut buf = [0_u8; 64];
        // Anything written is ignored; the end of the pipe is the request.
        while let Ok(n) = stdin.read(&mut buf).await {
            if n == 0 {
                break;
            }
        }
    }
}
