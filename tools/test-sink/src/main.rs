// SPDX-License-Identifier: MIT OR Apache-2.0

//! Desktop test sink: dials a Kastio source and saves what it sends to one
//! fragmented MP4 file that any player opens.
//!
//! ```text
//! kastio-test-sink --adb [--out cast.mp4]
//! kastio-test-sink --launch '{"uri":"cast://...","token":"..."}' [--host H] [--out cast.mp4]
//! kastio-test-sink --discoverable [--name NAME] [--out cast.mp4]
//! kastio-test-sink --listen-usb PORT [--out cast.mp4]
//! ```
//!
//! `--adb` reads the launch parameters a debug build of the Android app logs,
//! forwards the port over USB with `adb forward`, and dials 127.0.0.1.
//!
//! `--discoverable` shows the sink in the phone's device list (SSDP on UDP
//! port 1900) and waits until the phone launches it.
//!
//! `--listen-usb` listens on loopback with the USB profile (spec: "USB
//! profile"), the way the iPad receiver does; a source dials it.

#![forbid(unsafe_code)]

use std::error::Error;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::process::{Command, ExitCode};
use std::time::Duration;

use kastio_discovery::announce;
use kastio_media::Muxer;
use kastio_media::aac::AudioConfig;
use kastio_media::annexb::parameter_sets;
use kastio_media::avc::decoder_config;
use kastio_media::mp4::TrackConfig;
use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{AudioCapability, Select, Track, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::{CloseReason, FEATURE_STATS};
use kastio_proto::{Config, Event, Flags, Header, Role, Token, usb_session, usb_token};
use kastio_transport::uri;
use serde_json::Value;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// The log line prefix the Android debug build writes before the JSON.
const LOG_MARKER: &str = "kastio-launch-params ";

struct Args {
    launch: Option<String>,
    host: Option<String>,
    adb: bool,
    discoverable: bool,
    name: Option<String>,
    /// Listen on 127.0.0.1:<port> with the USB profile; a source dials in.
    listen_usb: Option<u16>,
    out: String,
}

fn parse_args() -> Result<Args> {
    let mut args = Args {
        launch: None,
        host: None,
        adb: false,
        discoverable: false,
        name: None,
        listen_usb: None,
        out: "cast.mp4".into(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--launch" => args.launch = Some(it.next().ok_or("--launch needs JSON")?),
            "--host" => args.host = Some(it.next().ok_or("--host needs a value")?),
            "--out" => args.out = it.next().ok_or("--out needs a path")?,
            "--adb" => args.adb = true,
            "--discoverable" => args.discoverable = true,
            "--name" => args.name = Some(it.next().ok_or("--name needs a value")?),
            "--listen-usb" => {
                args.listen_usb = Some(it.next().ok_or("--listen-usb needs a port")?.parse()?);
            }
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    let modes = usize::from(args.adb)
        + usize::from(args.discoverable)
        + usize::from(args.launch.is_some())
        + usize::from(args.listen_usb.is_some());
    if modes != 1 {
        return Err(
            "use one of --adb, --discoverable, --listen-usb PORT or --launch '<json>'".into(),
        );
    }
    Ok(args)
}

/// Finds the most recent launch parameters in the phone's log.
fn launch_from_adb() -> Result<String> {
    let log = Command::new("adb")
        .args(["logcat", "-d", "-s", "Kastio:I"])
        .output()?;
    let text = String::from_utf8_lossy(&log.stdout);
    let line = text
        .lines()
        .rev()
        .find_map(|l| {
            l.split_once(LOG_MARKER)
                .map(|(_, json)| json.trim().to_owned())
        })
        .ok_or("no launch parameters in logcat; tap the tile on a debug build first")?;
    Ok(line)
}

/// Waits until a phone picks this sink from its device list.
async fn launch_from_phone(name: Option<&str>) -> Result<String> {
    let host = std::fs::read_to_string("/etc/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "desktop".into());
    let mut identity = announce::Identity::for_host(&host);
    if let Some(name) = name {
        identity.name = name.to_owned();
    }
    let announcer = announce::Announcer::bind(identity.clone(), announce::SSDP_PORT).await?;
    eprintln!(
        "discoverable as \"{}\" (SSDP on UDP port {}); pick it on the phone",
        identity.name,
        announcer.ssdp_port()?
    );
    Ok(announcer.wait_for_launch().await?)
}

fn adb_forward(port: u16) -> Result {
    let spec = format!("tcp:{port}");
    let status = Command::new("adb")
        .args(["forward", &spec, &spec])
        .status()?;
    if !status.success() {
        return Err("adb forward failed".into());
    }
    Ok(())
}

fn sink_config(token: Token, session: kastio_proto::SessionId) -> Result<Config> {
    let video = |profile: &str| VideoCapability {
        codec: "h264".into(),
        profile: Some(profile.into()),
        level: None,
        max_width: 1920,
        max_height: 1080,
        max_fps: 60,
    };
    Ok(Config {
        role: Role::Sink,
        name: "Kastio test sink".into(),
        token,
        session,
        nonce: kastio_transport::random_nonce()?,
        capabilities: Capabilities {
            video: vec![video("high"), video("baseline")],
            audio: vec![AudioCapability {
                codec: "aac-lc".into(),
                rates: vec![48_000, 44_100],
                channels: 2,
            }],
        },
        features: vec![FEATURE_STATS.into()],
        bitrate: BitrateLimits::default(),
        audio_bitrate: 0,
        target_delay_ms: 40,
    })
}

/// Collects decoder configurations until the init segment can be written.
struct Recorder {
    select: Option<Select>,
    avcc: Option<Vec<u8>>,
    asc: Option<Vec<u8>>,
    muxer: Option<Muxer>,
    waiting: Vec<(u32, u64, bool, Vec<u8>)>,
    out: BufWriter<File>,
    video_frames: u64,
    audio_frames: u64,
}

impl Recorder {
    fn track(&self, id: u8) -> Option<&Track> {
        self.select.as_ref()?.tracks.iter().find(|t| t.id() == id)
    }

    fn on_frame(&mut self, header: Header, payload: Vec<u8>) -> Result {
        let config = header.flags.contains(Flags::CONFIG);
        match (self.track(header.track), config) {
            (Some(Track::Video(_)), true) => {
                let (sps, pps) = parameter_sets(&payload).ok_or("video CONFIG without SPS/PPS")?;
                self.avcc = Some(decoder_config(sps, pps)?);
            }
            (Some(Track::Audio(_)), true) => self.asc = Some(payload),
            (Some(Track::Video(_)), false) => {
                self.video_frames += 1;
                self.waiting.push((
                    u32::from(header.track),
                    header.pts,
                    header.flags.contains(Flags::KEY),
                    payload,
                ));
            }
            (Some(Track::Audio(_)), false) => {
                self.audio_frames += 1;
                self.waiting
                    .push((u32::from(header.track), header.pts, true, payload));
            }
            (None, _) => {}
        }
        self.try_start()?;
        if let Some(muxer) = self.muxer.as_mut() {
            for (track, pts, key, data) in self.waiting.drain(..) {
                self.out.write_all(&muxer.push(track, pts, key, &data)?)?;
            }
        }
        Ok(())
    }

    fn try_start(&mut self) -> Result {
        if self.muxer.is_some() {
            return Ok(());
        }
        let Some(select) = &self.select else {
            return Ok(());
        };
        let mut tracks = Vec::new();
        let mut fps = 30;
        for track in &select.tracks {
            match track {
                Track::Video(v) => {
                    let Some(avcc) = self.avcc.clone() else {
                        return Ok(());
                    };
                    fps = v.fps;
                    tracks.push(TrackConfig::Video {
                        id: u32::from(v.id),
                        width: u16::try_from(v.width)?,
                        height: u16::try_from(v.height)?,
                        avcc,
                    });
                }
                Track::Audio(a) => {
                    let Some(asc) = self.asc.clone() else {
                        return Ok(());
                    };
                    let parsed = AudioConfig::parse(&asc)?;
                    tracks.push(TrackConfig::Audio {
                        id: u32::from(a.id),
                        sample_rate: parsed.sample_rate,
                        channels: u16::from(parsed.channels),
                        asc,
                    });
                }
            }
        }
        let muxer = Muxer::new(tracks, fps);
        self.out.write_all(&muxer.init_segment())?;
        self.muxer = Some(muxer);
        Ok(())
    }

    fn finish(mut self) -> Result<(u64, u64)> {
        if let Some(muxer) = self.muxer.as_mut() {
            self.out.write_all(&muxer.finish()?)?;
        }
        self.out.flush()?;
        Ok((self.video_frames, self.audio_frames))
    }
}

async fn run(args: Args) -> Result {
    let (handle, mut events) = if let Some(port) = args.listen_usb {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        eprintln!("listening on {addr} with the USB profile");
        kastio_transport::listen_on(sink_config(usb_token(), usb_session())?, addr).await?
    } else {
        dial(&args).await?
    };
    record(&args, handle, &mut events).await
}

async fn dial(args: &Args) -> Result<(kastio_transport::Handle, kastio_transport::Events)> {
    let launch = match (&args.launch, args.discoverable) {
        (Some(json), _) => json.clone(),
        (None, true) => launch_from_phone(args.name.as_deref()).await?,
        (None, false) => launch_from_adb()?,
    };
    let params: Value = serde_json::from_str(&launch)?;
    let connect_uri = params["uri"].as_str().ok_or("launch parameters lack uri")?;
    let token = Token::from_base64url(
        params["token"]
            .as_str()
            .ok_or("launch parameters lack token")?,
    )?;
    let target = uri::parse(connect_uri)?;
    let host = match (&args.host, args.adb) {
        (Some(h), _) => h.clone(),
        (None, true) => "127.0.0.1".into(),
        (None, false) => target.host.clone(),
    };
    if args.adb {
        adb_forward(target.port)?;
    }
    let dial = uri::build(&host, target.port, &target.session);
    eprintln!("dialing {dial}");
    Ok(kastio_transport::connect(&dial, sink_config(token, target.session)?).await?)
}

async fn record(
    args: &Args,
    handle: kastio_transport::Handle,
    events: &mut kastio_transport::Events,
) -> Result {
    let mut recorder = Recorder {
        select: None,
        avcc: None,
        asc: None,
        muxer: None,
        waiting: Vec::new(),
        out: BufWriter::new(File::create(&args.out)?),
        video_frames: 0,
        audio_frames: 0,
    };
    let mut report = tokio::time::interval(Duration::from_secs(2));
    let reason = loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(Event::Select(select)) => {
                    eprintln!("select: {}", serde_json::to_string(&select.tracks)?);
                    let id = select.select_id;
                    recorder.select = Some(select);
                    handle.ready(id)?;
                }
                Some(Event::StateChanged(state)) => eprintln!("state: {state:?}"),
                Some(Event::Frame { header, payload, .. }) => recorder.on_frame(header, payload)?,
                Some(Event::Closed(reason)) => break Some(reason),
                Some(_) => {}
                None => break None,
            },
            _ = report.tick() => {
                let s = handle.stats();
                eprintln!(
                    "received {} frames ({} video, {} audio), rtt {:?}",
                    s.frames_received, recorder.video_frames, recorder.audio_frames, s.rtt
                );
            }
            _ = tokio::signal::ctrl_c() => {
                eprintln!("stopping");
                handle.close(Some("test sink stopped".into()));
            }
        }
    };
    let (video, audio) = recorder.finish()?;
    eprintln!("closed: {reason:?}");
    eprintln!(
        "wrote {video} video and {audio} audio frames to {}",
        args.out
    );
    match reason {
        Some(CloseReason::PeerBye(_) | CloseReason::LocalClose) => Ok(()),
        other => Err(format!("session ended abnormally: {other:?}").into()),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let result = match parse_args() {
        Ok(args) => run(args).await,
        Err(e) => Err(e),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kastio-test-sink: {e}");
            ExitCode::FAILURE
        }
    }
}
