// SPDX-License-Identifier: GPL-3.0-or-later

//! The sender: casts this desktop's screen and sound to an LG TV (or another
//! Kastio sink), the way the phone does.
//!
//! ```text
//! kastio cast [--tv NAME] [--resolution 720p|1080p|1440p|4k] [--fps 30|60]
//!             [--sound output|mirror|off] [--move-playing on|off] [--pick-screen]
//!                           one cast, until Ctrl-C, SIGTERM or the TV ends it
//! kastio cast --list        the TVs found on the network
//! kastio cast --monitor NAME (--tv NAME | --window)
//!                           a picture-only copy of the cast to NAME
//! ```
//!
//! Without the options, the choices saved from the tray are used. `--sound
//! output` (the default) adds an output device named after the TV and makes
//! it the default while the cast runs; `--move-playing on` (the default) also
//! moves the apps already playing to it, and back afterwards. `--sound
//! mirror` copies whatever the current output plays. `--pick-screen` asks
//! the desktop which screen to share again instead of reusing the last
//! choice; the new choice is then remembered.
//!
//! Like the player, one cast is one process: the tray starts `kastio cast`
//! and ends it with SIGTERM. The sender listens and the TV dials in.
//!
//! A monitor is a second, independent cast that shows what a running cast
//! to NAME shows, on another device or in a window here, so the TV can be
//! watched from where the computer is. It is picture only (no sound, no
//! pointer from the monitor), at most 1080p, and changes no saved choice
//! but the screen-share permission it renews. On KDE it streams the display
//! the cast to NAME added, through KWin and without asking; otherwise it
//! shares the screen the casts share by default.

mod capture;
#[cfg(target_os = "linux")]
mod default_sink;
mod encode;
mod hwenc;
mod input;
pub mod quality;
pub mod saved;
pub mod stop;
pub mod usb;

pub use capture::{Screen, Sound, can_extend};

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use kastio_discovery::search::{self, Device, DeviceKind};
use kastio_discovery::ssap::{self, SsapClient};
use kastio_proto::control::{AudioCapability, Track, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::{FEATURE_INPUT, FEATURE_STATS};
use kastio_proto::{Config, Event, Flags, Role, State};
use kastio_proto::{usb_session, usb_token};
use kastio_transport::{Handle, now, random_nonce, random_session_id, random_token, uri};

use capture::{AudioChunk, Capture, ScreenFrame, SoundSetup};
use encode::{AudioEncoder, Encoded, VideoEncoder, VideoSettings};
use quality::{Resolution, bitrate_limits, ipad_frame, parse_fps, sink_frame, tv_frame};
use saved::{Saved, SavedTv};

type Result<T = ()> = std::result::Result<T, String>;

/// How long the network is searched for TVs.
const SCAN: Duration = Duration::from_secs(3);
const USAGE: &str = "usage: kastio cast [--tv NAME] [--screen mirror|extend] \
                     [--resolution 720p|1080p|1440p|4k] [--fps 30|60] [--sound output|mirror] \
                     [--move-playing on|off] [--pick-screen] [--list] \
                     | --monitor NAME (--tv NAME | --window)";
const AUDIO_BITRATE: u32 = 128_000;
/// How long the cast waits for PipeWire to report the screen's real size.
const SIZE_WAIT: Duration = Duration::from_secs(2);
const TARGET_DELAY_MS: u64 = 40;
/// The playout delay asked of an iPad: a USB cable has next to no jitter.
const USB_TARGET_DELAY_MS: u64 = 15;
/// A still screen sends no frames; the last one is sent again this often.
const REPEAT: Duration = Duration::from_millis(500);
/// How long `bye` gets to leave before the process exits.
const BYE_GRACE: Duration = Duration::from_millis(200);

#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
    tv: Option<String>,
    list: bool,
    screen: Option<Screen>,
    resolution: Option<Resolution>,
    fps: Option<u32>,
    sound: Option<Sound>,
    move_playing: Option<bool>,
    /// Ask the portal for a screen again instead of reusing the saved one.
    pick_screen: bool,
    /// Monitor the cast to this device, by its name.
    monitor: Option<String>,
    /// Show the monitor in a window here rather than on a device.
    window: bool,
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Args> {
    let mut parsed = Args::default();
    let mut args = args;
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("{arg} needs a value\n{USAGE}"))
        };
        match arg.as_str() {
            "--tv" => parsed.tv = Some(value()?),
            "--list" => parsed.list = true,
            "--pick-screen" => parsed.pick_screen = true,
            "--monitor" => parsed.monitor = Some(value()?),
            "--window" => parsed.window = true,
            "--screen" => {
                let v = value()?;
                parsed.screen =
                    Some(Screen::parse(&v).ok_or_else(|| format!("unknown screen {v}\n{USAGE}"))?);
            }
            "--resolution" => {
                let v = value()?;
                parsed.resolution = Some(
                    Resolution::parse(&v)
                        .ok_or_else(|| format!("unknown resolution {v}\n{USAGE}"))?,
                );
            }
            "--fps" => {
                let v = value()?;
                parsed.fps = Some(
                    parse_fps(&v).ok_or_else(|| format!("unsupported frame rate {v}\n{USAGE}"))?,
                );
            }
            "--sound" => {
                let v = value()?;
                parsed.sound =
                    Some(Sound::parse(&v).ok_or_else(|| format!("unknown sound {v}\n{USAGE}"))?);
            }
            "--move-playing" => {
                let v = value()?;
                parsed.move_playing = Some(match v.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => return Err(format!("--move-playing takes on or off\n{USAGE}")),
                });
            }
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    match (&parsed.monitor, &parsed.tv, parsed.window) {
        (Some(_), Some(_), true) => Err(format!("--tv or --window, not both\n{USAGE}")),
        (Some(_), None, false) => Err(format!("--monitor needs --tv or --window\n{USAGE}")),
        (None, _, true) => Err(format!("--window is for --monitor\n{USAGE}")),
        _ => Ok(parsed),
    }
}

/// `kastio cast …`.
pub fn run(args: impl Iterator<Item = String>) -> ExitCode {
    let result = parse_args(args).and_then(|args| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("no runtime: {e}"))?
            .block_on(cast(args))
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kastio cast: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Picks the device named on the command line, else the one used last, else
/// the only one found. LG TVs come before other sinks.
fn choose<'a>(
    devices: &'a [Device],
    wanted: Option<&str>,
    last: Option<&str>,
) -> Result<&'a Device> {
    if let Some(wanted) = wanted {
        let lower = wanted.to_lowercase();
        return devices
            .iter()
            .find(|d| d.id == wanted || d.name.to_lowercase() == lower)
            .or_else(|| {
                devices
                    .iter()
                    .find(|d| d.name.to_lowercase().contains(&lower))
            })
            .ok_or_else(|| format!("no TV called {wanted} found"));
    }
    if let Some(device) = last.and_then(|id| devices.iter().find(|d| d.id == id)) {
        return Ok(device);
    }
    let tvs: Vec<_> = devices
        .iter()
        .filter(|d| d.kind == DeviceKind::LgTv)
        .collect();
    match (tvs.as_slice(), devices) {
        ([tv], _) => Ok(tv),
        ([], [only]) => Ok(only),
        ([], []) => Err("no TV found on the network".into()),
        _ => Err("several TVs found; pick one with --tv NAME (see --list)".into()),
    }
}

/// The address the device reaches this machine at. Connecting a UDP socket
/// sends nothing; it only picks the outgoing interface.
fn address_towards(host: IpAddr) -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((host, 9)).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "Desktop".into())
}

/// What the source can send; no audio when `sound` is false.
fn capabilities(size: (u32, u32), fps: u32, sound: bool) -> Capabilities {
    let video = |profile: &str| VideoCapability {
        codec: "h264".into(),
        profile: Some(profile.into()),
        level: None,
        max_width: size.0,
        max_height: size.1,
        max_fps: fps,
    };
    Capabilities {
        video: vec![video("high"), video("baseline")],
        audio: if sound {
            vec![AudioCapability {
                codec: "aac-lc".into(),
                rates: vec![capture::AUDIO_RATE],
                channels: capture::AUDIO_CHANNELS,
            }]
        } else {
            Vec::new()
        },
    }
}

/// The app the TV showed before, to switch back to when the cast ends.
struct Launched {
    previous: Option<String>,
}

fn ssap_app() -> ssap::App {
    ssap::App {
        id: "app.kastio.desktop".into(),
        version: env!("CARGO_PKG_VERSION").into(),
    }
}

async fn launch(
    device: &Device,
    params: &serde_json::Value,
    saved: &mut Saved,
) -> Result<Launched> {
    match device.kind {
        DeviceKind::KastioSink => {
            search::post_launch(device, &params.to_string())
                .await
                .map_err(|e| format!("{} refused the launch: {e}", device.name))?;
            Ok(Launched { previous: None })
        }
        DeviceKind::LgTv => {
            let mut tv = SsapClient::connect(device.host)
                .await
                .map_err(|e| format!("cannot reach {}: {e}", device.name))?;
            let known = saved.tvs.get(&device.id).and_then(|t| t.client_key.clone());
            let key = tv
                .register(&ssap_app(), known.as_deref(), || {
                    log::info!("cast: allow Kastio on {} with the remote", device.name);
                })
                .await
                .map_err(|e| e.to_string())?;
            saved.tvs.insert(
                device.id.clone(),
                SavedTv {
                    name: device.name.clone(),
                    client_key: Some(key),
                },
            );
            saved.store();
            let receiver = tv
                .receiver_id()
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| {
                    format!("the Kastio receiver is not installed on {}", device.name)
                })?;
            let previous = tv.foreground_app().await.map_err(|e| e.to_string())?;
            tv.launch(receiver, Some(params))
                .await
                .map_err(|e| e.to_string())?;
            log::info!(
                "cast: launched {receiver} on {}; it showed {previous:?}",
                device.name
            );
            tv.close().await;
            Ok(Launched { previous })
        }
        DeviceKind::UsbIpad => Err("an iPad is dialled, not launched".into()),
    }
}

/// Dials the receiver app on a USB iPad through a forwarded local port; the
/// iPad listens, as usbmuxd lets only the computer connect.
async fn dial_ipad(
    device: &Device,
    config: Config,
) -> Result<(Handle, kastio_transport::Events, usb::Forward)> {
    let udid = usb::udid(device).ok_or("not a USB iPad")?.to_owned();
    let forward = tokio::task::spawn_blocking(move || usb::forward(&udid, usb::DEVICE_PORT))
        .await
        .map_err(|e| e.to_string())??;
    let target = uri::build("127.0.0.1", forward.port, &config.session);
    let (source, events) = kastio_transport::connect(&target, config)
        .await
        .map_err(|e| {
            format!(
                "cannot reach Kastio on {}; is the app open? ({e})",
                device.name
            )
        })?;
    Ok((source, events, forward))
}

/// Switches the TV back to what it showed before. Best effort.
async fn restore(device: &Device, launched: &Launched, saved: &Saved) {
    let Some(previous) = launched
        .previous
        .as_deref()
        .filter(|p| ssap::is_restorable(Some(p)))
    else {
        return;
    };
    let Some(key) = saved
        .tvs
        .get(&device.id)
        .and_then(|t| t.client_key.as_deref())
    else {
        return;
    };
    let result = async {
        let mut tv = SsapClient::connect(device.host).await?;
        tv.register(&ssap_app(), Some(key), || {}).await?;
        tv.launch(previous, None).await?;
        tv.close().await;
        Ok::<_, kastio_discovery::Error>(())
    };
    if let Err(e) = result.await {
        log::warn!(
            "cast: could not switch {} back to {previous}: {e}",
            device.name
        );
    }
}

/// Mirror or extend: `--screen` as given, else the saved choice. A saved
/// "extend" made on a desktop that could add a display mirrors on one that
/// cannot, where the tray offers no way to change it back.
fn choose_screen(asked: Option<Screen>, saved: Screen, can_extend: bool) -> Screen {
    match (asked, saved) {
        (Some(screen), _) => screen,
        (None, Screen::Extend) if !can_extend => Screen::Mirror,
        (None, screen) => screen,
    }
}

async fn cast(args: Args) -> Result {
    if let Some(of) = &args.monitor {
        return monitor(&args, of).await;
    }
    let mut saved = Saved::load();
    let (found, ipads) = tokio::join!(search::scan(SCAN), tokio::task::spawn_blocking(usb::ipads));
    let mut devices = found.map_err(|e| format!("search failed: {e}"))?;
    devices.extend(ipads.unwrap_or_default());
    if args.list {
        for d in &devices {
            let kind = match d.kind {
                DeviceKind::LgTv => "LG TV",
                DeviceKind::KastioSink => "Kastio",
                DeviceKind::UsbIpad => "iPad (USB)",
            };
            println!("{}\t{kind}\t{}\t{}", d.name, d.host, d.id);
        }
        return Ok(());
    }
    let device = choose(&devices, args.tv.as_deref(), saved.last.as_deref())?.clone();
    log::info!("cast: casting to {} at {}", device.name, device.host);

    let sound = SoundSetup {
        sound: args.sound.unwrap_or_else(|| saved.sound()),
        move_playing: args.move_playing.unwrap_or_else(|| saved.move_playing()),
    };
    let ipad = device.kind == DeviceKind::UsbIpad;
    let can_extend = capture::can_extend().await;
    let screen = if ipad {
        // An iPad is a second screen: extend unless told otherwise, or the
        // desktop cannot.
        args.screen.unwrap_or(if can_extend {
            Screen::Extend
        } else {
            Screen::Mirror
        })
    } else {
        choose_screen(args.screen, saved.screen(), can_extend)
    };
    let resolution = args.resolution.unwrap_or_else(|| saved.resolution());
    let fps = args.fps.unwrap_or_else(|| saved.fps());
    // Without a token the portal shows its picker. Extending on KDE and the
    // macOS and Windows captures have no picker, so there the flag changes
    // nothing.
    let restore_token = if args.pick_screen {
        None
    } else {
        saved.restore_token_for(screen).clone()
    };
    // Capture that can scale (macOS) delivers no more than the chosen frame.
    let capture = capture::start(
        restore_token.as_deref(),
        screen,
        sound,
        &device.name,
        resolution.frame(),
        fps,
        // The display added when extending is the size it is sent at, from
        // the chosen resolution: 4:3 for an iPad like its screen, 16:9 for a
        // TV. Left to the portal, KWin made a TV's display 1920x1080 whatever
        // was chosen.
        Some(if ipad {
            resolution.ipad_frame()
        } else {
            resolution.frame()
        }),
    )
    .await
    .map_err(|e| e.to_string())?;
    if capture.restore_token.is_some() {
        saved
            .restore_token_for(screen)
            .clone_from(&capture.restore_token);
    }
    saved.last = Some(device.id.clone());
    saved.store();

    let screen = capture.screen_size(SIZE_WAIT);
    let frame = match device.kind {
        DeviceKind::LgTv => tv_frame(resolution, screen),
        DeviceKind::KastioSink => sink_frame(resolution, screen),
        DeviceKind::UsbIpad => ipad_frame(resolution, screen),
    };
    // The sink may work the shared screen's pointer, where it can be replayed.
    let replayer = capture
        .area
        .clone()
        .filter(|_| input::available())
        .and_then(|area| {
            input::Replayer::start(area)
                .map_err(|e| log::info!("cast: no input from the device: {e}"))
                .ok()
        });
    let bitrate = bitrate_limits(frame, fps);
    log::info!(
        "cast: offering {}x{} at {fps} fps (chose {}; screen {:?}), up to {} kbit/s",
        frame.0,
        frame.1,
        resolution.key(),
        screen,
        bitrate.max / 1000
    );
    // An iPad cannot be handed a token, so it uses the spec's USB profile.
    let (session, token) = if ipad {
        (usb_session(), usb_token())
    } else {
        (
            random_session_id().map_err(|e| e.to_string())?,
            random_token().map_err(|e| e.to_string())?,
        )
    };
    let config = Config {
        role: Role::Source,
        name: host_name(),
        token: token.clone(),
        session: session.clone(),
        nonce: random_nonce().map_err(|e| e.to_string())?,
        capabilities: capabilities(frame, fps, sound.sound != Sound::Off),
        features: if replayer.is_some() {
            vec![FEATURE_STATS.into(), FEATURE_INPUT.into()]
        } else {
            vec![FEATURE_STATS.into()]
        },
        bitrate,
        audio_bitrate: AUDIO_BITRATE,
        target_delay_ms: if ipad {
            USB_TARGET_DELAY_MS
        } else {
            TARGET_DELAY_MS
        },
    };
    let reached = reach(&device, config, &mut saved).await?;
    let ended = stream(&reached.source, reached.events, capture, replayer.as_ref()).await;
    if matches!(device.kind, DeviceKind::LgTv) {
        restore(&device, &reached.launched, &saved).await;
    }
    ended
}

/// Where a monitor shows the cast.
enum MonitorTo {
    /// The player, in a window on this computer.
    Window,
    Device(Device),
}

/// The highest resolution a monitor is sent at: enough to watch, and
/// within what every receiver decodes.
const MONITOR_MAX: Resolution = Resolution::P1080;

/// `kastio cast --monitor OF`: a picture-only copy of the cast to the
/// device named `OF` (see the module docs).
async fn monitor(args: &Args, of: &str) -> Result {
    let saved = Saved::load();
    let to = if args.window {
        MonitorTo::Window
    } else {
        let (found, ipads) =
            tokio::join!(search::scan(SCAN), tokio::task::spawn_blocking(usb::ipads));
        let mut devices = found.map_err(|e| format!("search failed: {e}"))?;
        devices.extend(ipads.unwrap_or_default());
        MonitorTo::Device(choose(&devices, args.tv.as_deref(), None)?.clone())
    };
    let fps = args.fps.unwrap_or_else(|| saved.fps());
    let chosen = args.resolution.unwrap_or_else(|| saved.resolution());
    let resolution = if chosen.frame().1 > MONITOR_MAX.frame().1 {
        MONITOR_MAX
    } else {
        chosen
    };
    let capture = monitor_capture(of, resolution, fps, &saved).await?;
    let screen = capture.screen_size(SIZE_WAIT);
    let frame = match &to {
        MonitorTo::Window => sink_frame(resolution, screen),
        MonitorTo::Device(d) => match d.kind {
            DeviceKind::LgTv => tv_frame(resolution, screen),
            DeviceKind::KastioSink => sink_frame(resolution, screen),
            DeviceKind::UsbIpad => ipad_frame(resolution, screen),
        },
    };
    let usb = matches!(&to, MonitorTo::Device(d) if d.kind == DeviceKind::UsbIpad);
    log::info!(
        "cast: monitoring the cast to {of} at {}x{} {fps} fps",
        frame.0,
        frame.1
    );
    let (session, token) = if usb {
        (usb_session(), usb_token())
    } else {
        (
            random_session_id().map_err(|e| e.to_string())?,
            random_token().map_err(|e| e.to_string())?,
        )
    };
    let config = Config {
        role: Role::Source,
        name: host_name(),
        token,
        session,
        nonce: random_nonce().map_err(|e| e.to_string())?,
        capabilities: capabilities(frame, fps, false),
        features: vec![FEATURE_STATS.into()],
        bitrate: bitrate_limits(frame, fps),
        audio_bitrate: AUDIO_BITRATE,
        target_delay_ms: if usb {
            USB_TARGET_DELAY_MS
        } else {
            TARGET_DELAY_MS
        },
    };
    match to {
        MonitorTo::Window => {
            let (source, events, _player) = open_window(config).await?;
            stream(&source, events, capture, None).await
        }
        MonitorTo::Device(device) => {
            // Launching a TV may save its pairing key; nothing else is kept.
            // Loaded again, as the capture may have renewed the restore
            // token on disk, and storing the old copy would undo that.
            let mut saved = Saved::load();
            let reached = reach(&device, config, &mut saved).await?;
            let ended = stream(&reached.source, reached.events, capture, None).await;
            if device.kind == DeviceKind::LgTv {
                restore(&device, &reached.launched, &saved).await;
            }
            ended
        }
    }
}

/// What a monitor shows: on KDE the display the cast to `of` added, as it
/// is; otherwise the screen mirror casts share, through the portal's saved
/// permission. That permission is good for one use, so its renewal is kept.
async fn monitor_capture(
    of: &str,
    resolution: Resolution,
    fps: u32,
    saved: &Saved,
) -> Result<Capture> {
    let added = format!("Virtual-{}", capture::added_display(of));
    if let Some(capture) = capture::start_output(&added, fps)
        .await
        .map_err(|e| e.to_string())?
    {
        log::info!("cast: monitoring {added}");
        return Ok(capture);
    }
    let quiet = SoundSetup {
        sound: Sound::Off,
        move_playing: false,
    };
    let capture = capture::start(
        saved.restore_token.as_deref(),
        Screen::Mirror,
        quiet,
        of,
        resolution.frame(),
        fps,
        None,
    )
    .await
    .map_err(|e| e.to_string())?;
    if capture.restore_token.is_some() {
        let mut fresh = Saved::load();
        fresh.restore_token.clone_from(&capture.restore_token);
        fresh.store();
    }
    Ok(capture)
}

/// Listens on loopback and starts `kastio play` to dial in, as a phone's
/// launch would. The player ends when the session does, or when the
/// returned child (holding its stdin) is dropped.
async fn open_window(
    config: Config,
) -> Result<(Handle, kastio_transport::Events, tokio::process::Child)> {
    use tokio::io::AsyncWriteExt;
    let session = config.session.clone();
    let token = config.token.to_base64url();
    let (source, events) = kastio_transport::listen_on(config, (Ipv4Addr::LOCALHOST, 0).into())
        .await
        .map_err(|e| e.to_string())?;
    let launch = serde_json::json!({
        "uri": uri::build("127.0.0.1", source.local_port(), &session),
        "token": token,
    });
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut player = tokio::process::Command::new(exe)
        .arg("play")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot open the monitor window: {e}"))?;
    // The token goes over stdin, where other users cannot read it.
    let stdin = player.stdin.as_mut().ok_or("the player has no stdin")?;
    stdin
        .write_all(format!("{launch}\n").as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    Ok((source, events, player))
}

/// A session with a device, and what has to live as long as it does.
struct Reached {
    source: Handle,
    events: kastio_transport::Events,
    launched: Launched,
    /// The forward to an iPad lives until the cast ends.
    _forward: Option<usb::Forward>,
}

/// Opens the session with `device`: dials an iPad, or listens and has a TV
/// or another Kastio sink launched to dial in. `config` carries the session
/// id and token the device is handed.
async fn reach(device: &Device, config: Config, saved: &mut Saved) -> Result<Reached> {
    if device.kind == DeviceKind::UsbIpad {
        let (source, events, forward) = dial_ipad(device, config).await?;
        return Ok(Reached {
            source,
            events,
            launched: Launched { previous: None },
            _forward: Some(forward),
        });
    }
    let session = config.session.clone();
    let token = config.token.to_base64url();
    let (source, events) = kastio_transport::listen(config, 0)
        .await
        .map_err(|e| e.to_string())?;
    let host = address_towards(device.host).ok_or("no route to the TV")?;
    let params = serde_json::json!({
        "uri": uri::build(&host.to_string(), source.local_port(), &session),
        "token": token,
    });
    match launch(device, &params, saved).await {
        Ok(launched) => Ok(Reached {
            source,
            events,
            launched,
            _forward: None,
        }),
        Err(e) => {
            source.close(None);
            Err(e)
        }
    }
}

/// Streams `capture` over the session until it ends or the cast is asked
/// to stop, replaying the sink's pointer with `replayer` if given.
async fn stream(
    source: &Handle,
    mut events: kastio_transport::Events,
    mut capture: Capture,
    replayer: Option<&input::Replayer>,
) -> Result {
    let frames = capture.take_video().ok_or("capture has no video")?;
    let chunks = capture.take_audio().ok_or("capture has no sound")?;
    let (video_control, video_thread) = spawn("kastio-video", source.clone(), move |c, s| {
        video_loop(&frames, &c, &s);
    })?;
    let (audio_control, audio_thread) = spawn("kastio-audio", source.clone(), move |c, s| {
        audio_loop(&chunks, &c, &s);
    })?;
    let ended = follow(
        source,
        &mut events,
        &video_control,
        &audio_control,
        replayer,
    )
    .await;
    drop(video_control);
    drop(audio_control);
    capture.close().await;
    let _ = video_thread.join();
    let _ = audio_thread.join();
    ended
}

/// What the video thread is told.
enum VideoControl {
    Select {
        settings: VideoSettings,
        profile: String,
        track: u8,
    },
    Keyframe,
    Bitrate(u32),
}

/// What the audio thread is told.
enum AudioControl {
    Select { track: u8, bitrate: u32 },
}

/// Follows the session until it closes or the user stops the cast.
async fn follow(
    source: &Handle,
    events: &mut kastio_transport::Events,
    video: &Sender<VideoControl>,
    audio: &Sender<AudioControl>,
    replayer: Option<&input::Replayer>,
) -> Result {
    let mut video_track = None;
    // The picture size in the select in force, which input positions span.
    let mut picture = None;
    // The core refuses frames until the sink is ready, so the encoders start
    // only once the session streams; a mid-session select applies at once.
    let mut streaming = false;
    let mut waiting: Option<kastio_proto::control::Select> = None;
    let mut report = tokio::time::interval(Duration::from_secs(10));
    let stop = stop::requested();
    tokio::pin!(stop);
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(Event::StateChanged(State::Streaming)) => {
                    log::info!("cast: streaming");
                    streaming = true;
                    if let Some(select) = waiting.take() {
                        video_track = start_encoders(&select, video, audio);
                    }
                }
                Some(Event::PeerHello { name }) => log::info!("cast: {name} connected"),
                Some(Event::Select(select)) => {
                    picture = picture_size(&select).or(picture);
                    if streaming {
                        video_track = start_encoders(&select, video, audio);
                    } else {
                        waiting = Some(select);
                    }
                }
                Some(Event::KeyframeRequest { track }) if Some(track) == video_track => {
                    let _ = video.send(VideoControl::Keyframe);
                }
                Some(Event::Bitrate { track, bits_per_second }) if Some(track) == video_track => {
                    let _ = video.send(VideoControl::Bitrate(bits_per_second));
                }
                Some(Event::Input(pointer)) => {
                    if let (Some(r), Some(size)) = (replayer, picture) {
                        r.replay(pointer, size);
                    }
                }
                Some(Event::PeerError(e)) => log::warn!("cast: the TV reported {e:?}"),
                Some(Event::Closed(reason)) => {
                    log::info!("cast: ended: {reason:?}");
                    return Ok(());
                }
                None => return Ok(()),
                Some(_) => {}
            },
            _ = report.tick() => {
                let s = source.stats();
                log::debug!(
                    "cast: bitrate {} sent {} dropped {} rtt {:?} tv latency {} ms",
                    s.bitrate, s.frames_sent, s.frames_dropped, s.rtt, s.latency_ms
                );
            }
            _ = tokio::signal::ctrl_c() => break,
            () = &mut stop => break,
        }
    }
    source.close(Some("the desktop stopped casting".into()));
    tokio::time::sleep(BYE_GRACE).await;
    Ok(())
}

/// The video track's size in a `select`.
fn picture_size(select: &kastio_proto::control::Select) -> Option<(u32, u32)> {
    select.tracks.iter().find_map(|t| match t {
        Track::Video(v) => Some((v.width, v.height)),
        Track::Audio(_) => None,
    })
}

/// Hands a `select` to the encoder threads; returns the video track id.
fn start_encoders(
    select: &kastio_proto::control::Select,
    video: &Sender<VideoControl>,
    audio: &Sender<AudioControl>,
) -> Option<u8> {
    let mut video_track = None;
    for track in &select.tracks {
        // A thread is gone only if the cast is ending.
        match track {
            Track::Video(v) => {
                video_track = Some(v.id);
                let _ = video.send(VideoControl::Select {
                    settings: VideoSettings {
                        width: v.width,
                        height: v.height,
                        fps: v.fps,
                        bitrate: v.bitrate,
                    },
                    profile: v.profile.clone(),
                    track: v.id,
                });
            }
            Track::Audio(a) => {
                let _ = audio.send(AudioControl::Select {
                    track: a.id,
                    bitrate: a.bitrate,
                });
            }
        }
    }
    video_track
}

fn send_all(source: &Handle, track: u8, encoded: Vec<Encoded>) {
    for e in encoded {
        // Before streaming, or after the TV left, frames have nowhere to go.
        let _ = source.send_frame(track, e.flags, e.pts_us, &e.data);
    }
}

/// Starts an encoder thread that takes commands of type `C`.
fn spawn<C: Send + 'static>(
    name: &str,
    source: Handle,
    body: impl FnOnce(Receiver<C>, Handle) + Send + 'static,
) -> Result<(Sender<C>, std::thread::JoinHandle<()>)> {
    let (control, commands) = channel();
    let thread = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || body(commands, source))
        .map_err(|e| e.to_string())?;
    Ok((control, thread))
}

/// Sends a video encoder's output. A CONFIG goes out only when it differs
/// from the one the sink last accepted; when the core refuses one, the
/// encoder makes a fresh keyframe so the next try carries it again.
fn send_video(
    source: &Handle,
    track: u8,
    encoded: Vec<Encoded>,
    accepted: &mut Vec<u8>,
    encoder: &mut VideoEncoder,
) {
    for e in encoded {
        if e.flags == Flags::CONFIG {
            if e.data == *accepted {
                continue;
            }
            match source.send_frame(track, e.flags, e.pts_us, &e.data) {
                Ok(()) => accepted.clone_from(&e.data),
                Err(err) => {
                    log::warn!("cast: video config refused ({err}); retrying at the next keyframe");
                    encoder.request_keyframe();
                }
            }
            continue;
        }
        // Before streaming, or after the TV left, frames have nowhere to go.
        let _ = source.send_frame(track, e.flags, e.pts_us, &e.data);
    }
}

/// Encode time per frame, reported with the session stats so the cost of a
/// resolution and frame rate shows.
#[derive(Default)]
struct EncodeTimes {
    frames: u32,
    total: Duration,
    worst: Duration,
    since: Duration,
}

impl EncodeTimes {
    fn add(&mut self, took: Duration, name: &str) {
        self.frames += 1;
        self.total += took;
        self.worst = self.worst.max(took);
        let now = now();
        if now.saturating_sub(self.since) >= Duration::from_secs(10) {
            if self.frames > 0 {
                log::debug!(
                    "cast: {name} {} frames, {:.1} ms average, {:.1} ms worst",
                    self.frames,
                    self.total.as_secs_f64() * 1000.0 / f64::from(self.frames),
                    self.worst.as_secs_f64() * 1000.0
                );
            }
            *self = Self {
                since: now,
                ..Self::default()
            };
        }
    }
}

fn video_loop(frames: &Receiver<ScreenFrame>, commands: &Receiver<VideoControl>, source: &Handle) {
    let mut encoder: Option<(VideoEncoder, u8)> = None;
    let mut last: Option<ScreenFrame> = None;
    let mut sent_at = Duration::ZERO;
    let mut accepted = Vec::new();
    let mut times = EncodeTimes::default();
    let mut pacer = Pacer::default();
    // The newest picture not yet encoded, waiting for its slot.
    let mut pending: Option<ScreenFrame> = None;
    loop {
        loop {
            match commands.try_recv() {
                Ok(VideoControl::Select {
                    settings,
                    profile,
                    track,
                }) => match VideoEncoder::new(settings, &profile) {
                    Ok(e) => {
                        encoder = Some((e, track));
                        // A new select needs its config sent even if unchanged.
                        accepted.clear();
                    }
                    Err(e) => {
                        log::error!("cast: no usable H.264 encoder: {e}");
                        source.close(Some("the desktop has no H.264 encoder".into()));
                        return;
                    }
                },
                Ok(VideoControl::Keyframe) => {
                    if let Some((e, _)) = encoder.as_mut() {
                        e.request_keyframe();
                    }
                }
                Ok(VideoControl::Bitrate(rate)) => {
                    if let Some((e, _)) = encoder.as_mut() {
                        e.set_bitrate(rate);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
            }
        }
        let Some(fps) = encoder.as_ref().map(|(e, _)| e.settings().fps) else {
            // Nothing to encode with yet: keep the newest picture for later.
            match frames.recv_timeout(REPEAT) {
                Ok(frame) => last = Some(newest(frame, frames)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            continue;
        };
        pacer.set_fps(fps);
        let wait = if pending.is_some() {
            pacer.wait(now())
        } else {
            pacer.interval()
        };
        match frames.recv_timeout(wait) {
            // Screens refresh faster than the cast's frame rate (144 Hz here);
            // only the newest picture is worth encoding.
            Ok(frame) => pending = Some(newest(frame, frames)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let frame = if pending.is_some() {
            if !pacer.ready(now()) {
                continue;
            }
            pending.take()
        } else {
            // A still screen: send the last picture again now and then.
            last.clone()
                .filter(|_| now().saturating_sub(sent_at) >= REPEAT)
                .map(|mut again| {
                    again.captured = now();
                    again
                })
        };
        let Some(frame) = frame else { continue };
        if let Some((e, track)) = encoder.as_mut() {
            let started = now();
            match e.encode(&frame) {
                Ok(encoded) => send_video(source, *track, encoded, &mut accepted, e),
                Err(err) => log::warn!("cast: {} failed on a frame: {err}", e.name()),
            }
            sent_at = now();
            pacer.sent(sent_at);
            times.add(sent_at.saturating_sub(started), e.name());
        }
        last = Some(frame);
    }
}

/// The newest picture waiting, `frame` if none is newer; older ones are dropped.
fn newest(frame: ScreenFrame, frames: &Receiver<ScreenFrame>) -> ScreenFrame {
    frames.try_iter().last().unwrap_or(frame)
}

/// A picture this close to its slot is encoded now rather than a refresh later.
const PACE_SLACK: Duration = Duration::from_millis(2);

/// Spaces encoded pictures at the cast's frame rate, on a fixed grid so a
/// faster screen (144 Hz) still averages exactly that rate.
#[derive(Debug, Default)]
struct Pacer {
    interval: Duration,
    /// When the next picture is due, on the session clock.
    next: Option<Duration>,
}

impl Pacer {
    fn set_fps(&mut self, fps: u32) {
        let interval = Duration::from_secs(1) / fps.max(1);
        if interval != self.interval {
            *self = Self {
                interval,
                next: None,
            };
        }
    }

    const fn interval(&self) -> Duration {
        self.interval
    }

    /// True when a picture may be encoded at `now`.
    fn ready(&self, now: Duration) -> bool {
        self.next.is_none_or(|due| now + PACE_SLACK >= due)
    }

    /// How long until a picture may be encoded.
    fn wait(&self, now: Duration) -> Duration {
        self.next
            .map_or(Duration::ZERO, |due| due.saturating_sub(now + PACE_SLACK))
    }

    /// A picture went out at `now`.
    fn sent(&mut self, now: Duration) {
        // Behind by a whole slot (a still screen, a slow encode): restart the
        // grid instead of bursting to catch up.
        let base = self
            .next
            .filter(|&due| now < due + self.interval)
            .unwrap_or(now);
        self.next = Some(base + self.interval);
    }
}

fn audio_loop(chunks: &Receiver<AudioChunk>, commands: &Receiver<AudioControl>, source: &Handle) {
    let mut encoder: Option<(AudioEncoder, u8)> = None;
    // The sink cannot decode AAC frames without the config, and the core
    // refuses them until it has gone out, so it is retried until accepted.
    let mut config_sent = false;
    loop {
        match commands.try_recv() {
            Ok(AudioControl::Select { track, bitrate }) => match AudioEncoder::new(bitrate) {
                Ok(e) => {
                    encoder = Some((e, track));
                    config_sent = false;
                    // Sound queued during negotiation is stale; start from now.
                    while chunks.try_recv().is_ok() {}
                }
                Err(e) => log::warn!("cast: no AAC encoder, casting without sound: {e}"),
            },
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        let chunk = match chunks.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => chunk,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if let Some((e, track)) = encoder.as_mut() {
            if !config_sent {
                let pts = u64::try_from(now().as_micros()).unwrap_or(u64::MAX);
                match source.send_frame(*track, Flags::CONFIG, pts, &e.config()) {
                    Ok(()) => config_sent = true,
                    Err(err) => {
                        log::debug!("cast: sound config not sent yet: {err}");
                        continue;
                    }
                }
            }
            match e.encode(&chunk.samples, chunk.captured) {
                Ok(encoded) => send_all(source, *track, encoded),
                Err(err) => log::warn!("cast: AAC failed: {err}"),
            }
        }
    }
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
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            location: String::new(),
        }
    }

    fn devices() -> Vec<Device> {
        vec![
            device("uuid:a", "Living Room TV", DeviceKind::LgTv),
            device("uuid:b", "Bedroom TV", DeviceKind::LgTv),
            device("uuid:c", "laptop", DeviceKind::KastioSink),
        ]
    }

    #[test]
    fn choose_finds_a_tv_by_part_of_its_name() {
        assert_eq!(
            choose(&devices(), Some("bedroom"), None).map(|d| d.id.as_str()),
            Ok("uuid:b")
        );
    }

    #[test]
    fn choose_prefers_the_tv_used_last() {
        assert_eq!(
            choose(&devices(), None, Some("uuid:a")).map(|d| d.id.as_str()),
            Ok("uuid:a")
        );
    }

    #[test]
    fn choose_refuses_to_guess_between_tvs() {
        assert!(choose(&devices(), None, None).is_err());
    }

    #[test]
    fn choose_takes_the_only_tv_over_a_sink() {
        let found = vec![devices().swap_remove(0), devices().swap_remove(2)];
        assert_eq!(
            choose(&found, None, None).map(|d| d.id.as_str()),
            Ok("uuid:a")
        );
    }

    #[test]
    fn capabilities_offer_high_then_baseline() {
        let caps = capabilities((1920, 1080), 30, true);
        let profiles: Vec<_> = caps.video.iter().map(|v| v.profile.as_deref()).collect();
        assert_eq!(profiles, vec![Some("high"), Some("baseline")]);
    }

    #[test]
    fn capabilities_without_sound_offer_no_audio() {
        assert!(capabilities((1920, 1080), 30, false).audio.is_empty());
        assert_eq!(capabilities((1920, 1080), 30, true).audio.len(), 1);
    }

    #[test]
    fn parse_args_reads_sound_off() {
        let args = parse(&["--sound", "off"]).expect("args");
        assert_eq!(args.sound, Some(Sound::Off));
    }

    fn parse(args: &[&str]) -> Result<Args> {
        parse_args(args.iter().map(|a| (*a).to_owned()))
    }

    #[test]
    fn parse_args_reads_resolution_and_fps() {
        let args = parse(&["--resolution", "720p", "--fps", "60"]).expect("args");
        assert_eq!(
            (args.resolution, args.fps),
            (Some(Resolution::P720), Some(60))
        );
    }

    #[test]
    fn parse_args_reads_the_sound_choice() {
        let args = parse(&["--sound", "mirror"]).expect("args");
        assert_eq!(args.sound, Some(Sound::Mirror));
    }

    #[test]
    fn parse_args_reads_screen_extend() {
        let args = parse(&["--screen", "extend"]).expect("args");
        assert_eq!(args.screen, Some(Screen::Extend));
    }

    #[test]
    fn a_saved_extend_mirrors_where_the_desktop_cannot_extend() {
        assert_eq!(choose_screen(None, Screen::Extend, false), Screen::Mirror);
    }

    #[test]
    fn an_asked_extend_is_kept_so_the_capture_reports_why_it_cannot() {
        assert_eq!(
            choose_screen(Some(Screen::Extend), Screen::Mirror, false),
            Screen::Extend
        );
    }

    #[test]
    fn a_saved_extend_is_kept_where_the_desktop_can_extend() {
        assert_eq!(choose_screen(None, Screen::Extend, true), Screen::Extend);
    }

    #[test]
    fn parse_args_reads_pick_screen() {
        let args = parse(&["--pick-screen"]).expect("args");
        assert!(args.pick_screen);
    }

    #[test]
    fn parse_args_reads_a_monitor_in_a_window() {
        let args = parse(&["--monitor", "Living Room", "--window"]).expect("args");
        assert_eq!(
            (args.monitor.as_deref(), args.window),
            (Some("Living Room"), true)
        );
    }

    #[test]
    fn parse_args_reads_a_monitor_on_a_device() {
        let args = parse(&["--monitor", "Living Room", "--tv", "iPad"]).expect("args");
        assert_eq!(args.tv.as_deref(), Some("iPad"));
    }

    #[test]
    fn parse_args_rejects_a_monitor_with_nowhere_to_show() {
        assert!(parse(&["--monitor", "Living Room"]).is_err());
    }

    #[test]
    fn parse_args_rejects_a_window_and_a_device_at_once() {
        assert!(parse(&["--monitor", "Living Room", "--tv", "iPad", "--window"]).is_err());
    }

    #[test]
    fn parse_args_rejects_a_window_without_a_monitor() {
        assert!(parse(&["--window"]).is_err());
    }

    #[test]
    fn parse_args_rejects_an_unknown_screen() {
        assert!(parse(&["--screen", "span"]).is_err());
    }

    #[test]
    fn parse_args_reads_move_playing_off() {
        let args = parse(&["--move-playing", "off"]).expect("args");
        assert_eq!(args.move_playing, Some(false));
    }

    #[test]
    fn parse_args_rejects_a_move_playing_other_than_on_or_off() {
        assert!(parse(&["--move-playing", "yes"]).is_err());
    }

    #[test]
    fn parse_args_rejects_an_unknown_sound_choice() {
        assert!(parse(&["--sound", "speakers"]).is_err());
    }

    #[test]
    fn parse_args_rejects_an_unsupported_frame_rate() {
        assert!(parse(&["--fps", "120"]).is_err());
    }

    /// Pictures encoded in one second from a screen refreshing every `refresh`.
    fn paced(fps: u32, refresh: Duration) -> u32 {
        let mut pacer = Pacer::default();
        pacer.set_fps(fps);
        let mut at = Duration::ZERO;
        let mut sent = 0;
        while at < Duration::from_secs(1) {
            if pacer.ready(at) {
                pacer.sent(at);
                sent += 1;
            }
            at += refresh;
        }
        sent
    }

    #[test]
    fn pacer_holds_a_144_hz_screen_to_60_fps() {
        let sent = paced(60, Duration::from_micros(6_944));
        assert!((59..=61).contains(&sent), "sent {sent}");
    }

    #[test]
    fn pacer_takes_every_other_picture_for_30_fps_from_60_hz() {
        let sent = paced(30, Duration::from_micros(16_683));
        assert!((29..=31).contains(&sent), "sent {sent}");
    }

    #[test]
    fn pacer_passes_every_picture_of_a_screen_at_the_cast_rate() {
        let sent = paced(60, Duration::from_micros(16_683));
        assert!((59..=61).contains(&sent), "sent {sent}");
    }

    #[test]
    fn pacer_waits_until_the_next_slot() {
        let mut pacer = Pacer::default();
        pacer.set_fps(50);
        pacer.sent(Duration::ZERO);
        assert_eq!(
            pacer.wait(Duration::from_millis(8)),
            Duration::from_millis(10)
        );
    }
}
