// SPDX-License-Identifier: GPL-3.0-or-later

//! The sender: casts this desktop's screen and sound to an LG TV (or another
//! Kastio sink), the way the phone does.
//!
//! ```text
//! kastio cast [--tv NAME] [--resolution 720p|1080p|1440p|4k] [--fps 30|60]
//!             [--sound output|mirror]
//!                           one cast, until Ctrl-C, SIGTERM or the TV ends it
//! kastio cast --list        the TVs found on the network
//! ```
//!
//! Without `--resolution`, `--fps` and `--sound`, the choice saved from the
//! tray is used. `--sound output` (the default) adds an output device named
//! after the TV and makes it the default while the cast runs; `--sound
//! mirror` copies whatever the current output plays.
//!
//! Like the player, one cast is one process: the tray starts `kastio cast`
//! and ends it with SIGTERM. The sender listens and the TV dials in.

mod capture;
mod default_sink;
mod encode;
mod hwenc;
pub mod quality;
pub mod saved;

pub use capture::Sound;

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use kastio_discovery::search::{self, Device, DeviceKind};
use kastio_discovery::ssap::{self, SsapClient};
use kastio_proto::control::{AudioCapability, Track, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::FEATURE_STATS;
use kastio_proto::{Config, Event, Flags, Role, State};
use kastio_transport::{Handle, now, random_nonce, random_session_id, random_token, uri};

use capture::{AudioChunk, ScreenFrame};
use encode::{AudioEncoder, Encoded, VideoEncoder, VideoSettings};
use quality::{Resolution, bitrate_limits, parse_fps, sink_frame, tv_frame};
use saved::{Saved, SavedTv};

type Result<T = ()> = std::result::Result<T, String>;

/// How long the network is searched for TVs.
const SCAN: Duration = Duration::from_secs(3);
const USAGE: &str = "usage: kastio cast [--tv NAME] [--resolution 720p|1080p|1440p|4k] \
                     [--fps 30|60] [--sound output|mirror] [--list]";
const AUDIO_BITRATE: u32 = 128_000;
/// How long the cast waits for PipeWire to report the screen's real size.
const SIZE_WAIT: Duration = Duration::from_secs(2);
const TARGET_DELAY_MS: u64 = 40;
/// A still screen sends no frames; the last one is sent again this often.
const REPEAT: Duration = Duration::from_millis(500);
/// How long `bye` gets to leave before the process exits.
const BYE_GRACE: Duration = Duration::from_millis(200);

#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
    tv: Option<String>,
    list: bool,
    resolution: Option<Resolution>,
    fps: Option<u32>,
    sound: Option<Sound>,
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
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    Ok(parsed)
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

fn capabilities(size: (u32, u32), fps: u32) -> Capabilities {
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
        audio: vec![AudioCapability {
            codec: "aac-lc".into(),
            rates: vec![capture::AUDIO_RATE],
            channels: capture::AUDIO_CHANNELS,
        }],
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
                    eprintln!("cast: allow Kastio on {} with the remote", device.name);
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
            eprintln!(
                "cast: launched {receiver} on {}; it showed {previous:?}",
                device.name
            );
            tv.close().await;
            Ok(Launched { previous })
        }
    }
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
        eprintln!(
            "cast: could not switch {} back to {previous}: {e}",
            device.name
        );
    }
}

async fn cast(args: Args) -> Result {
    let mut saved = Saved::load();
    let devices = search::scan(SCAN)
        .await
        .map_err(|e| format!("search failed: {e}"))?;
    if args.list {
        for d in &devices {
            let kind = match d.kind {
                DeviceKind::LgTv => "LG TV",
                DeviceKind::KastioSink => "Kastio",
            };
            println!("{}\t{kind}\t{}\t{}", d.name, d.host, d.id);
        }
        return Ok(());
    }
    let device = choose(&devices, args.tv.as_deref(), saved.last.as_deref())?.clone();
    eprintln!("cast: casting to {} at {}", device.name, device.host);

    let sound = args.sound.unwrap_or_else(|| saved.sound());
    let capture = capture::start(saved.restore_token.as_deref(), sound, &device.name)
        .await
        .map_err(|e| e.to_string())?;
    if capture.restore_token.is_some() {
        saved.restore_token.clone_from(&capture.restore_token);
    }
    saved.last = Some(device.id.clone());
    saved.store();

    let screen = capture.screen_size(SIZE_WAIT);
    let resolution = args.resolution.unwrap_or_else(|| saved.resolution());
    let fps = args.fps.unwrap_or_else(|| saved.fps());
    let frame = match device.kind {
        DeviceKind::LgTv => tv_frame(resolution, screen),
        DeviceKind::KastioSink => sink_frame(resolution, screen),
    };
    let bitrate = bitrate_limits(frame, fps);
    eprintln!(
        "cast: offering {}x{} at {fps} fps (chose {}; screen {:?}), up to {} kbit/s",
        frame.0,
        frame.1,
        resolution.key(),
        screen,
        bitrate.max / 1000
    );
    let session = random_session_id().map_err(|e| e.to_string())?;
    let token = random_token().map_err(|e| e.to_string())?;
    let config = Config {
        role: Role::Source,
        name: host_name(),
        token: token.clone(),
        session: session.clone(),
        nonce: random_nonce().map_err(|e| e.to_string())?,
        capabilities: capabilities(frame, fps),
        features: vec![FEATURE_STATS.into()],
        bitrate,
        audio_bitrate: AUDIO_BITRATE,
        target_delay_ms: TARGET_DELAY_MS,
    };
    let (source, mut events) = kastio_transport::listen(config, 0)
        .await
        .map_err(|e| e.to_string())?;
    let host = address_towards(device.host).ok_or("no route to the TV")?;
    let params = serde_json::json!({
        "uri": uri::build(&host.to_string(), source.local_port(), &session),
        "token": token.to_base64url(),
    });
    let launched = match launch(&device, &params, &mut saved).await {
        Ok(launched) => launched,
        Err(e) => {
            source.close(None);
            return Err(e);
        }
    };

    let mut capture = capture;
    let frames = capture.take_video().ok_or("capture has no video")?;
    let chunks = capture.take_audio().ok_or("capture has no sound")?;
    let (video_control, video_thread) = spawn("kastio-video", source.clone(), move |c, s| {
        video_loop(&frames, &c, &s);
    })?;
    let (audio_control, audio_thread) = spawn("kastio-audio", source.clone(), move |c, s| {
        audio_loop(&chunks, &c, &s);
    })?;
    let ended = follow(&source, &mut events, &video_control, &audio_control).await;
    drop(video_control);
    drop(audio_control);
    drop(capture);
    let _ = video_thread.join();
    let _ = audio_thread.join();
    if matches!(device.kind, DeviceKind::LgTv) {
        restore(&device, &launched, &saved).await;
    }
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
) -> Result {
    let mut video_track = None;
    // The core refuses frames until the sink is ready, so the encoders start
    // only once the session streams; a mid-session select applies at once.
    let mut streaming = false;
    let mut waiting: Option<kastio_proto::control::Select> = None;
    let mut report = tokio::time::interval(Duration::from_secs(10));
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| e.to_string())?;
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(Event::StateChanged(State::Streaming)) => {
                    eprintln!("cast: streaming");
                    streaming = true;
                    if let Some(select) = waiting.take() {
                        video_track = start_encoders(&select, video, audio);
                    }
                }
                Some(Event::PeerHello { name }) => eprintln!("cast: {name} connected"),
                Some(Event::Select(select)) => {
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
                Some(Event::PeerError(e)) => eprintln!("cast: the TV reported {e:?}"),
                Some(Event::Closed(reason)) => {
                    eprintln!("cast: ended: {reason:?}");
                    return Ok(());
                }
                None => return Ok(()),
                Some(_) => {}
            },
            _ = report.tick() => {
                let s = source.stats();
                eprintln!(
                    "cast: bitrate {} sent {} dropped {} rtt {:?} tv latency {} ms",
                    s.bitrate, s.frames_sent, s.frames_dropped, s.rtt, s.latency_ms
                );
            }
            _ = tokio::signal::ctrl_c() => break,
            _ = terminate.recv() => break,
        }
    }
    source.close(Some("the desktop stopped casting".into()));
    tokio::time::sleep(BYE_GRACE).await;
    Ok(())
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
                    eprintln!("cast: video config refused ({err}); retrying at the next keyframe");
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
                eprintln!(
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
                        eprintln!("cast: no usable H.264 encoder: {e}");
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
        let wait = encoder.as_ref().map_or(REPEAT, |(e, _)| {
            Duration::from_millis(1000 / u64::from(e.settings().fps.max(1)))
        });
        let frame = match frames.recv_timeout(wait) {
            Ok(frame) => frame,
            Err(RecvTimeoutError::Timeout) => {
                // A still screen: send the last picture again now and then.
                let Some(mut again) = last.clone() else {
                    continue;
                };
                if now().saturating_sub(sent_at) < REPEAT {
                    continue;
                }
                again.captured = now();
                again
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if let Some((e, track)) = encoder.as_mut() {
            let started = now();
            match e.encode(&frame) {
                Ok(encoded) => send_video(source, *track, encoded, &mut accepted, e),
                Err(err) => eprintln!("cast: {} failed on a frame: {err}", e.name()),
            }
            sent_at = now();
            times.add(sent_at.saturating_sub(started), e.name());
        }
        last = Some(frame);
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
                Err(e) => eprintln!("cast: no AAC encoder, casting without sound: {e}"),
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
                        eprintln!("cast: sound config not sent yet: {err}");
                        continue;
                    }
                }
            }
            match e.encode(&chunk.samples, chunk.captured) {
                Ok(encoded) => send_all(source, *track, encoded),
                Err(err) => eprintln!("cast: AAC failed: {err}"),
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
        let caps = capabilities((1920, 1080), 30);
        let profiles: Vec<_> = caps.video.iter().map(|v| v.profile.as_deref()).collect();
        assert_eq!(profiles, vec![Some("high"), Some("baseline")]);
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
    fn parse_args_rejects_an_unknown_sound_choice() {
        assert!(parse(&["--sound", "speakers"]).is_err());
    }

    #[test]
    fn parse_args_rejects_an_unsupported_frame_rate() {
        assert!(parse(&["--fps", "120"]).is_err());
    }
}
