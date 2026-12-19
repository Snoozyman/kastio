// SPDX-License-Identifier: GPL-3.0-or-later

//! The app process: stays discoverable on the local network and, for each
//! cast a phone starts, runs a player process (`kastio play`) and follows its
//! reports. A tray icon shows the status and offers End cast, Settings… (the
//! `kastio settings` window) and Quit, and casts this screen to a TV it finds
//! (`kastio cast`, one process per cast).

use std::process::{ExitCode, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use kastio_discovery::announce::{Announcer, Identity, SSDP_PORT};
use kastio_discovery::search::{self, Device, DeviceKind};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};

use crate::ipc::{self, LevelName, PlayerEvent};
use crate::send::saved::Saved;
use crate::send::stop;
use crate::tray::{self, Action, Monitor, Target, Tray};
use crate::update;

/// How often the tray menu is checked.
const TRAY_POLL: Duration = Duration::from_millis(100);
/// How often the app asks itself whether an update check is due.
const UPDATE_TICK: Duration = Duration::from_secs(60 * 60);

fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .or_else(node_name)
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "desktop".into())
}

/// The Unix node name, for macOS, which has no /etc/hostname; its node name
/// ends in ".local". Windows falls through to `COMPUTERNAME`.
fn node_name() -> Option<String> {
    #[cfg(unix)]
    {
        let node = rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned();
        Some(node.trim_end_matches(".local").to_owned())
    }
    #[cfg(not(unix))]
    None
}

enum Next {
    Wait,
    Quit,
}

/// What ends the wait while discoverable.
enum Start {
    /// A phone launched this sink.
    Phone(kastio_discovery::Result<String>),
    /// The user picked a TV in the tray to cast this screen to.
    Screen(String),
}

/// How often the tray's list of TVs is refreshed while idle, and how long each search lasts.
const SEARCH_EVERY: Duration = Duration::from_secs(30);
const SEARCH_FOR: Duration = Duration::from_secs(3);

/// What the tray offers: LG TVs first, then other Kastio sinks and USB
/// iPads, never this app itself.
fn targets(devices: &[Device], own_id: &str) -> Vec<Target> {
    let mut targets: Vec<_> = devices
        .iter()
        .filter(|d| d.id != own_id)
        .map(|d| {
            let label = match d.kind {
                DeviceKind::LgTv => d.name.clone(),
                DeviceKind::KastioSink => format!("{} (Kastio)", d.name),
                DeviceKind::UsbIpad => format!("{} (iPad)", d.name),
            };
            (
                d.kind != DeviceKind::LgTv,
                Target {
                    id: d.id.clone(),
                    label,
                },
            )
        })
        .collect();
    targets.sort_by(|a, b| (a.0, &a.1.label).cmp(&(b.0, &b.1.label)));
    targets.into_iter().map(|(_, t)| t).collect()
}

/// Saves a change to `sender.json`.
fn remember(change: impl FnOnce(&mut Saved)) {
    let mut saved = Saved::load();
    change(&mut saved);
    saved.store();
}

/// The settings window while it is open; one at a time.
static SETTINGS: Mutex<Option<std::process::Child>> = Mutex::new(None);

/// Opens the settings window (`kastio settings`), unless it is open already.
fn open_settings() {
    let Ok(mut open) = SETTINGS.lock() else {
        return;
    };
    if let Some(child) = open.as_mut() {
        if matches!(child.try_wait(), Ok(None)) {
            return;
        }
    }
    let spawned = std::env::current_exe().and_then(|exe| {
        std::process::Command::new(exe)
            .arg("settings")
            .stdin(Stdio::null())
            .spawn()
    });
    match spawned {
        Ok(child) => *open = Some(child),
        Err(e) => log::warn!("kastio: cannot open settings: {e}"),
    }
}

/// Whether the settings window has closed since the last call.
fn settings_closed() -> bool {
    let Ok(mut open) = SETTINGS.lock() else {
        return false;
    };
    let closed = open
        .as_mut()
        .is_some_and(|child| !matches!(child.try_wait(), Ok(None)));
    if closed {
        *open = None;
    }
    closed
}

/// The update the tray offers: the saved latest release, while update
/// checks are on.
fn saved_offer() -> Option<(String, String)> {
    let saved = Saved::load();
    if saved.check_updates() {
        offer(saved.latest_release.as_deref())
    } else {
        None
    }
}

/// Carries out the tray choices that only open a window or a page, and
/// hands the rest back. Run on every tray poll, it also picks up an update
/// setting changed in the settings window once that closes.
fn settle(tray: Option<&Tray>, action: Option<Action>) -> Option<Action> {
    if let (true, Some(t)) = (settings_closed(), tray) {
        t.set_update(saved_offer());
    }
    match action? {
        Action::OpenSettings => open_settings(),
        Action::OpenPage(page) => open_page(&page),
        other => return Some(other),
    }
    None
}

/// Opens `url` in the default browser.
fn open_page(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        // Opens a URL in the default browser, with no console window.
        "explorer"
    } else {
        "xdg-open"
    };
    if let Err(e) = std::process::Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .spawn()
    {
        log::warn!("kastio: cannot open {url}: {e}");
    }
}

/// The update to offer, if `latest` is newer than this app: its version and
/// release page.
fn offer(latest: Option<&str>) -> Option<(String, String)> {
    let latest = update::Version::parse(latest?)?;
    (latest > update::Version::current())
        .then(|| (latest.to_string(), update::release_page(latest)))
}

/// Starts an update check in the background when one is due.
fn check_for_update(found: &tokio::sync::mpsc::UnboundedSender<update::Version>) {
    let saved = Saved::load();
    let now = update::now();
    if !saved.check_updates() || !update::due(saved.update_checked, now) {
        return;
    }
    remember(|s| s.update_checked = Some(now));
    let found = found.clone();
    tokio::spawn(async move {
        match update::latest().await {
            Ok(latest) => {
                let _ = found.send(latest);
            }
            Err(e) => log::warn!("kastio: update check failed: {e}"),
        }
    });
}

/// Runs `kastio cast --tv ID` and follows it until it exits. End cast and
/// Quit ask it to stop ([`stop::request`]), so it says bye and switches the
/// TV back.
///
/// While it runs, the tray can start one monitor of it (`kastio cast
/// --monitor NAME`, see `send`), given the device's `name`; the monitor
/// ends with the cast, or on End monitor.
async fn cast_screen(
    id: &str,
    name: Option<&str>,
    tray: Option<&Tray>,
    poll: &mut tokio::time::Interval,
) -> Result<Next, String> {
    if let Some(t) = tray {
        t.set_status("Casting the screen");
        t.set_casting(true);
        t.set_monitor(name.is_some(), false);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = Command::new(&exe);
    command.args(["cast", "--tv", id]).kill_on_drop(true);
    stop::prepare(&mut command);
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let mut monitor: Option<Child> = None;
    let mut next = Next::Wait;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status.map_err(|e| e.to_string())?,
            status = exited(&mut monitor) => {
                match status {
                    Ok(s) if !s.success() => log::warn!("kastio: monitor exited with {s}"),
                    Ok(_) => log::info!("kastio: monitor ended"),
                    Err(e) => log::warn!("kastio: monitor: {e}"),
                }
                monitor = None;
                if let Some(t) = tray {
                    t.set_monitor(name.is_some(), false);
                }
            }
            _ = tokio::signal::ctrl_c(), if matches!(next, Next::Wait) => {
                stop::request(&mut child);
                next = Next::Quit;
            }
            _ = poll.tick() => match settle(tray, tray.and_then(Tray::poll)) {
                Some(Action::EndCast) => stop::request(&mut child),
                Some(Action::Quit) => {
                    stop::request(&mut child);
                    next = Next::Quit;
                }
                Some(Action::MonitorTo(to)) => {
                    if let (Some(name), None) = (name, &monitor) {
                        match start_monitor(&exe, name, id, &to) {
                            Ok(started) => {
                                monitor = Some(started);
                                if let Some(t) = tray {
                                    t.set_monitor(true, true);
                                }
                            }
                            Err(e) => log::warn!("kastio: cannot start the monitor: {e}"),
                        }
                    }
                }
                Some(Action::EndMonitor) => {
                    if let Some(m) = monitor.as_mut() {
                        stop::request(m);
                    }
                }
                Some(_) | None => {}
            },
        }
    };
    if let Some(mut m) = monitor {
        stop::request(&mut m);
        let _ = m.wait().await;
    }
    if let Some(t) = tray {
        t.set_monitor(false, false);
    }
    if !status.success() {
        log::warn!("kastio: cast exited with {status}");
    }
    Ok(next)
}

/// Starts `kastio cast --monitor NAME` showing the cast to device `cast_id`
/// (named `name`) on `to`.
fn start_monitor(
    exe: &std::path::Path,
    name: &str,
    cast_id: &str,
    to: &Monitor,
) -> Result<Child, String> {
    let mut command = Command::new(exe);
    command.args(["cast", "--monitor", name]).kill_on_drop(true);
    match to {
        Monitor::Window => command.arg("--window"),
        Monitor::Device(id) if id == cast_id => {
            return Err("the cast already shows on that device".into());
        }
        Monitor::Device(id) => command.args(["--tv", id]),
    };
    stop::prepare(&mut command);
    command.spawn().map_err(|e| e.to_string())
}

/// Waits for the monitor to exit; never, while there is none.
async fn exited(monitor: &mut Option<Child>) -> std::io::Result<std::process::ExitStatus> {
    match monitor {
        Some(child) => child.wait().await,
        None => std::future::pending().await,
    }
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
    // D-Bus (zbus, in tokio mode for the portals) runs its tasks on this
    // runtime, and the tray connects to D-Bus before `block_on` starts, so
    // the runtime needs threads of its own and must be entered first.
    // It is leaked: it lives until the process exits, as shutting it down
    // would end the tray's D-Bus tasks under KSNI, which then panics (see
    // `tray::with_tray`). On macOS the app also runs it from another thread.
    let runtime: &'static tokio::runtime::Runtime =
        match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
        {
            Ok(rt) => Box::leak(Box::new(rt)),
            Err(e) => {
                log::error!("kastio: no runtime: {e}");
                return ExitCode::FAILURE;
            }
        };
    let _entered = runtime.enter();
    // Without a tray (a desktop without one) the app still works from a terminal.
    tray::with_tray("Starting", move |tray| {
        if let Some(t) = tray {
            // A release found by an earlier check, until the next one runs.
            t.set_update(saved_offer());
        }
        run_discoverable(runtime, tray, &identity, &name)
    })
}

/// Stays discoverable and runs casts, one at a time, until Quit or Ctrl-C.
fn run_discoverable(
    runtime: &tokio::runtime::Runtime,
    tray: Option<&Tray>,
    identity: &Identity,
    name: &str,
) -> ExitCode {
    runtime.block_on(async {
        let mut poll = tokio::time::interval(TRAY_POLL);
        let (found_tx, mut found) = tokio::sync::mpsc::unbounded_channel();
        let mut search = tokio::time::interval(SEARCH_EVERY);
        // Whether a check is due is decided from the saved time, so a
        // restart does not check again.
        let mut update_tick = tokio::time::interval(UPDATE_TICK);
        let (update_tx, mut update_found) = tokio::sync::mpsc::unbounded_channel();
        // The devices last found, for the name of the one a cast goes to.
        let mut known: Vec<Device> = Vec::new();
        loop {
            let announcer = match Announcer::bind(identity.clone(), SSDP_PORT).await {
                Ok(a) => a,
                Err(e) => {
                    log::error!("kastio: cannot announce: {e}");
                    return ExitCode::FAILURE;
                }
            };
            log::info!("kastio: discoverable as \"{name}\"; cast from the phone");
            if let Some(t) = tray {
                t.set_status(&format!("Discoverable as {name}"));
                t.set_casting(false);
            }
            let start = loop {
                tokio::select! {
                    launch = announcer.wait_for_launch() => break Start::Phone(launch),
                    _ = tokio::signal::ctrl_c() => return ExitCode::SUCCESS,
                    // Only with a tray: the terminal has `kastio cast`.
                    _ = search.tick(), if tray.is_some() => {
                        let tx = found_tx.clone();
                        tokio::spawn(async move {
                            let ipads = tokio::task::spawn_blocking(crate::send::usb::ipads);
                            let (found, ipads) = tokio::join!(search::scan(SEARCH_FOR), ipads);
                            match found {
                                // The app is gone if nobody receives.
                                Ok(mut devices) => {
                                    devices.extend(ipads.unwrap_or_default());
                                    let _ = tx.send(devices);
                                }
                                Err(e) => log::warn!("kastio: cannot search for TVs: {e}"),
                            }
                        });
                    }
                    Some(devices) = found.recv() => {
                        if let Some(t) = tray {
                            t.set_targets(&targets(&devices, &identity.uuid));
                        }
                        known = devices;
                    }
                    _ = update_tick.tick() => check_for_update(&update_tx),
                    Some(latest) = update_found.recv() => {
                        remember(|s| s.latest_release = Some(latest.to_string()));
                        let update = offer(Some(&latest.to_string()));
                        if let Some((version, page)) = &update {
                            log::info!("kastio: version {version} is available: {page}");
                        }
                        if let Some(t) = tray {
                            t.set_update(update);
                        }
                    }
                    _ = poll.tick() => match settle(tray, tray.and_then(Tray::poll)) {
                        Some(Action::Quit) => return ExitCode::SUCCESS,
                        Some(Action::CastTo(id)) => break Start::Screen(id),
                        Some(_) | None => {}
                    },
                }
            };
            // Not discoverable while a cast runs: one cast at a time.
            drop(announcer);
            let result = match start {
                Start::Phone(Ok(launch)) => play(&launch, tray, &mut poll).await,
                Start::Phone(Err(e)) => {
                    log::warn!("kastio: launch failed: {e}");
                    continue;
                }
                Start::Screen(id) => {
                    let name = known.iter().find(|d| d.id == id).map(|d| d.name.clone());
                    cast_screen(&id, name.as_deref(), tray, &mut poll).await
                }
            };
            match result {
                Ok(Next::Wait) => {}
                Ok(Next::Quit) => return ExitCode::SUCCESS,
                Err(e) => log::warn!("kastio: player failed: {e}"),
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
                        log::info!("kastio: casting");
                        if let Some(t) = tray {
                            t.set_status("Casting");
                            t.set_casting(true);
                        }
                    }
                    Some(PlayerEvent::Ended { reason }) => log::info!("kastio: cast ended: {reason}"),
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
            _ = poll.tick() => match settle(tray, tray.and_then(Tray::poll)) {
                Some(Action::EndCast) => {
                    let _ = stdin.write_all(format!("{}\n", ipc::END).as_bytes()).await;
                }
                Some(Action::Quit) => {
                    let _ = stdin.write_all(format!("{}\n", ipc::END).as_bytes()).await;
                    next = Next::Quit;
                }
                // Casting the screen is disabled while a cast runs.
                Some(_) | None => {}
            },
        }
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    if !status.success() {
        log::warn!("kastio: player exited with {status}");
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: &str, kind: DeviceKind) -> Device {
        Device {
            id: id.into(),
            kind,
            name: name.into(),
            model: None,
            host: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            location: String::new(),
        }
    }

    #[test]
    fn only_a_newer_release_is_offered() {
        let current = update::Version::current();
        assert_eq!(offer(Some(&current.to_string())), None);
        assert_eq!(offer(Some("0.0.1")), None);
        assert_eq!(offer(Some("not a version")), None);
        assert_eq!(offer(None), None);
        let (version, page) = offer(Some("99.0.0")).unwrap_or_default();
        assert_eq!(version, "99.0.0");
        assert!(page.ends_with("/releases/tag/v99.0.0"), "{page}");
    }

    #[test]
    fn targets_list_tvs_first_and_leave_out_this_app() {
        let devices = [
            device("uuid:me", "desk", DeviceKind::KastioSink),
            device("uuid:laptop", "laptop", DeviceKind::KastioSink),
            device("uuid:tv", "Living Room", DeviceKind::LgTv),
        ];
        let labels: Vec<_> = targets(&devices, "uuid:me")
            .into_iter()
            .map(|t| t.label)
            .collect();
        assert_eq!(labels, vec!["Living Room", "laptop (Kastio)"]);
    }
}
