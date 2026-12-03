// SPDX-License-Identifier: GPL-3.0-or-later

//! Kastio native receiver for LG webOS TVs.
//!
//! The session runs on its own thread with the Rust core and transport as a
//! sink, and feeds video straight to NDL as it arrives and audio after
//! decoding AAC to PCM. The main thread owns the SDL window and the remote.

mod audio;
mod latency;
mod launch;
mod log;
mod ndl;
mod sdl;

use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{AudioCapability, Track, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::{FEATURE_STATS, ReceiverReport};
use kastio_proto::{Config, Event, Flags, Role, Token};
use kastio_transport::{Handle, now, random_nonce, uri};

use crate::audio::{AacDecoder, to_s16le};
use crate::launch::LaunchParams;
use crate::log::log;
use crate::ndl::Ndl;
use crate::sdl::{Input, Sdl};

const DEFAULT_APP_ID: &str = "app.kastio.receiver.native";

fn sink_config(params: &LaunchParams) -> Result<Config, String> {
    let target = uri::parse(&params.uri).map_err(|e| e.to_string())?;
    // Up to 4K for desktop sources (spec, approved 2026-12-03); phones
    // advertise 1080p, which select keeps. The display area stays the
    // 1920x1080 UI plane; the hardware scales the picture into it.
    let video = |profile: &str| VideoCapability {
        codec: "h264".into(),
        profile: Some(profile.into()),
        level: None,
        max_width: 3840,
        max_height: 2160,
        max_fps: 60,
    };
    Ok(Config {
        role: Role::Sink,
        name: "LG TV".into(),
        token: Token::from_base64url(&params.token).map_err(|e| e.to_string())?,
        session: target.session,
        nonce: random_nonce().map_err(|e| e.to_string())?,
        capabilities: Capabilities {
            video: vec![video("high"), video("baseline")],
            audio: vec![AudioCapability {
                codec: "aac-lc".into(),
                rates: vec![48_000],
                channels: 2,
            }],
        },
        features: vec![FEATURE_STATS.into()],
        bitrate: BitrateLimits::default(),
        audio_bitrate: 0,
        target_delay_ms: 0,
    })
}

/// Converts a source timestamp to the unit NDL is fed, relative to the first.
fn scale_pts(unit: &str, pts_us: u64, origin_us: u64) -> i64 {
    let rel = i64::try_from(pts_us.saturating_sub(origin_us)).unwrap_or(i64::MAX);
    match unit {
        "ns" => rel.saturating_mul(1000),
        "ms" => rel / 1000,
        "zero" => 0,
        _ => rel,
    }
}

/// Runs one cast. Sends the handle to the main thread once connected.
fn run_session(
    params: &LaunchParams,
    app_id: &str,
    handles: &mpsc::Sender<Handle>,
) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let config = sink_config(params)?;
        let (handle, mut events) = kastio_transport::connect(&params.uri, config)
            .await
            .map_err(|e| e.to_string())?;
        let _ = handles.send(handle.clone());
        log!("connected to {}", params.uri);
        let mut ndl = Ndl::open(app_id).map_err(|e| e.to_string())?;
        let mut aac: Option<AacDecoder> = None;
        let mut origin: Option<u64> = None;
        let (mut video_track, mut audio_track) = (0u8, 0u8);
        let (mut video_frames, mut audio_frames, mut errors) = (0u64, 0u64, 0u64);
        let mut last_report = Instant::now();
        let mut last_log = Instant::now();
        let mut delay = Duration::ZERO;
        let mut audio_age_ms = 0u64;
        // Audio frames dropped to keep NDL's queue short.
        let mut trimmed_audio = 0u64;
        // Stall diagnostics, reset every log line: the longest NDL call (the
        // socket is not read meanwhile) and the longest wait for an event.
        let mut slowest_ndl = Duration::ZERO;
        let mut longest_wait = Duration::ZERO;
        let mut waiting_since = Instant::now();
        while let Some(event) = events.recv().await {
            longest_wait = longest_wait.max(waiting_since.elapsed());
            match event {
                Event::Select(select) => {
                    delay = Duration::from_millis(select.target_delay_ms);
                    for track in &select.tracks {
                        match track {
                            Track::Video(v) => {
                                video_track = v.id;
                                let (w, h) = (
                                    i32::try_from(v.width).unwrap_or(1920),
                                    i32::try_from(v.height).unwrap_or(1080),
                                );
                                ndl.load(w, h).map_err(|e| e.to_string())?;
                                log!("ndl loaded {w}x{h} h264 + pcm 48k stereo");
                            }
                            Track::Audio(a) => audio_track = a.id,
                        }
                    }
                    handle.ready(select.select_id).map_err(|e| e.to_string())?;
                }
                Event::Frame {
                    header,
                    payload,
                    render_at,
                } => {
                    let origin = *origin.get_or_insert(header.pts);
                    let pts = scale_pts(&params.pts_unit, header.pts, origin);
                    let config = header.flags.contains(Flags::CONFIG);
                    if header.track == video_track {
                        video_frames += 1;
                        let started = Instant::now();
                        let played = ndl.video(&payload, pts);
                        slowest_ndl = slowest_ndl.max(started.elapsed());
                        if let Err(e) = played {
                            errors += 1;
                            if errors < 20 {
                                log!("video: {e}");
                            }
                        }
                    } else if header.track == audio_track {
                        if config {
                            aac = AacDecoder::new(&payload)
                                .map_err(|e| log!("aac config: {e}"))
                                .ok();
                        } else if let Some(decoder) = aac.as_mut() {
                            audio_frames += 1;
                            if let Some(at) = render_at {
                                audio_age_ms = latency::handoff_age_ms(now(), at, delay);
                            }
                            let queued = ndl
                                .audio_buffer()
                                .and_then(|(total, available)| latency::queued_audio_ms(total, available));
                            match decoder.decode(&payload) {
                                // Decoded either way so AAC's state stays right.
                                Ok(_) if latency::should_trim_audio(queued) => {
                                    trimmed_audio += 1;
                                }
                                Ok(pcm) => {
                                    let started = Instant::now();
                                    let played = ndl.audio(&to_s16le(pcm), pts);
                                    slowest_ndl = slowest_ndl.max(started.elapsed());
                                    if let Err(e) = played {
                                        errors += 1;
                                        if errors < 20 {
                                            log!("audio: {e}");
                                        }
                                    }
                                }
                                Err(e) => log!("aac decode: {e}"),
                            }
                        }
                    }
                }
                Event::StateChanged(state) => log!("state {state:?}"),
                Event::Closed(reason) => {
                    log!("closed: {reason:?}");
                    break;
                }
                _ => {}
            }
            // The spec's stats cadence.
            if last_report.elapsed() >= Duration::from_millis(200) {
                last_report = Instant::now();
                let audio = ndl.audio_buffer();
                let queued = audio.and_then(|(total, available)| latency::queued_audio_ms(total, available));
                let latency = latency::latency_ms(audio_age_ms, queued.unwrap_or(0));
                let _ = handle.set_receiver_report(ReceiverReport {
                    buffer_ms: queued.unwrap_or(0),
                    decode_ms: 0,
                    latency_ms: latency,
                });
                if last_log.elapsed() >= Duration::from_secs(2) {
                    last_log = Instant::now();
                    let s = handle.stats();
                    log!(
                        "video {video_frames} audio {audio_frames} trimmed {trimmed_audio} errors {errors} rtt {:?} audio_buf {audio:?} queued_ms {queued:?} age_ms {audio_age_ms} latency_ms {latency} video_render_buf {:?} slowest_ndl_ms {} longest_wait_ms {}",
                        s.rtt,
                        ndl.video_render_buffer(),
                        slowest_ndl.as_millis(),
                        longest_wait.as_millis()
                    );
                    slowest_ndl = Duration::ZERO;
                    longest_wait = Duration::ZERO;
                }
            }
            waiting_since = Instant::now();
        }
        Ok(())
    })
}

/// Opened from the home screen instead of by a phone: explain how to cast,
/// until the user presses Back.
fn show_info(window: &Sdl) {
    // The binary is <app>/bin/kastio-receiver; the image sits in <app>.
    let image = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("info.bmp")));
    match image.as_deref().map(|path| window.show_bmp(path)) {
        Some(Ok(())) => {}
        Some(Err(e)) => log!("info screen: {e}"),
        None => log!("info screen: no app directory"),
    }
    while window.poll() != Some(Input::Exit) {
        thread::sleep(Duration::from_millis(50));
    }
    log!("info screen closed");
}

fn main() -> ExitCode {
    let argv1 = std::env::args().nth(1);
    log!("start, argv[1] present: {}", argv1.is_some());
    let app_id = std::env::var("APPID").unwrap_or_else(|_| DEFAULT_APP_ID.into());
    let window = match Sdl::open("Kastio") {
        Ok(w) => w,
        Err(e) => {
            log!("sdl: {e}");
            return ExitCode::FAILURE;
        }
    };
    let Some(params) = launch::parse(argv1.as_deref()) else {
        log!("opened without a cast; showing how to cast");
        show_info(&window);
        return ExitCode::SUCCESS;
    };
    let (tx, rx) = mpsc::channel();
    let session = thread::spawn(move || {
        if let Err(e) = run_session(&params, &app_id, &tx) {
            log!("session failed: {e}");
        }
    });
    let mut handle: Option<Handle> = None;
    while !session.is_finished() {
        if handle.is_none() {
            handle = rx.try_recv().ok();
        }
        if window.poll() == Some(Input::Exit) {
            log!("exit requested");
            if let Some(h) = &handle {
                h.close(Some("closed on the TV".into()));
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    let _ = session.join();
    drop(window);
    log!("exit");
    ExitCode::SUCCESS
}
