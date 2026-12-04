// SPDX-License-Identifier: GPL-3.0-or-later

//! The network side of the player, on its own thread: run one Kastio session
//! as a sink and decode what arrives. Every 200 ms it measures how the cast is
//! doing and reports it to the phone and the window.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{AudioCapability, Track, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::{FEATURE_STATS, ReceiverReport};
use kastio_proto::{Config, Event, Flags, Role, SessionId, Token};
use kastio_transport::{Handle, now, random_nonce, uri};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::audio::{AudioDecoder, AudioOutput};
use crate::health::Health;
use crate::sync::{self, SharedClock};
use crate::video::{Frame, VideoDecoder};

/// What the receiver tells the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// A phone is casting.
    Casting,
    /// A new picture is in the shared queue.
    NewPicture,
    /// A new measurement is in the shared slot.
    Health,
    /// The cast is over, for this reason.
    Ended(String),
}

/// What the window asks of the receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// End the cast.
    EndCast,
}

/// State the receiver and the window share.
#[derive(Clone, Default)]
pub struct Shared {
    /// Decoded pictures waiting for their time; the window takes them.
    pub pictures: Arc<Mutex<VecDeque<Frame>>>,
    /// The audio clock pictures follow.
    pub clock: SharedClock,
    /// The latest measurement, while casting.
    pub health: Arc<Mutex<Option<Health>>>,
}

/// Pictures wait for their sound, which can be a quarter of a second behind
/// on a desktop audio stack; more than this span waiting means the window is
/// not keeping up, and the oldest go.
const MAX_WAITING_US: u64 = 1_000_000;
/// The spec's `stats` cadence.
const REPORT_EVERY: Duration = Duration::from_millis(200);
/// Underruns are counted over this span.
const UNDERRUN_SPAN: Duration = Duration::from_secs(5);

/// Where the receiver reports to; returns false once the window is gone.
pub type Notify = Box<dyn Fn(Status) -> bool + Send>;

/// Plays the cast the launch parameters describe, then reports
/// [`Status::Ended`].
pub fn play(
    launch: &str,
    shared: &Shared,
    notify: &Notify,
    mut commands: UnboundedReceiver<Command>,
) {
    let reason = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime
            .block_on(cast(launch, shared, notify, &mut commands))
            .unwrap_or_else(|e| format!("cast failed: {e}")),
        Err(e) => format!("no runtime: {e}"),
    };
    sync::write(&shared.clock, None);
    notify(Status::Ended(reason));
}

fn sink_config(token: Token, session: SessionId) -> Result<Config, String> {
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
        name: "Kastio desktop".into(),
        token,
        session,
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
        target_delay_ms: 40,
    })
}

/// Counts what arrives between measurements.
struct Meter {
    since: Instant,
    pictures: u32,
    bytes: u64,
    fps: u32,
    kbps: u32,
    last_media: Instant,
    /// Capture to hand-off of the newest frame, from its `render_at`.
    age: Duration,
    underruns: VecDeque<(Instant, u64)>,
}

impl Meter {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            pictures: 0,
            bytes: 0,
            fps: 0,
            kbps: 0,
            last_media: now,
            age: Duration::ZERO,
            underruns: VecDeque::new(),
        }
    }

    fn media(&mut self, bytes: usize, render_at: Option<Duration>, delay: Duration) {
        self.bytes += bytes as u64;
        self.last_media = Instant::now();
        if let Some(at) = render_at {
            // render_at is capture plus the playout delay on our clock (never
            // in the past), so this is the age at hand-off, at most `delay`.
            self.age = now().saturating_sub(at.saturating_sub(delay));
        }
    }

    fn measure(
        &mut self,
        now: Instant,
        rtt: Option<Duration>,
        output: Option<&AudioOutput>,
    ) -> Health {
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed >= Duration::from_secs(1) {
            let secs = elapsed.as_secs_f64();
            self.fps = (f64::from(self.pictures) / secs).round() as u32;
            self.kbps = (self.bytes as f64 * 8.0 / 1000.0 / secs).round() as u32;
            self.pictures = 0;
            self.bytes = 0;
            self.since = now;
        }
        let audio_buffer = output.map_or(Duration::ZERO, AudioOutput::queued);
        let device = output.map_or(Duration::ZERO, AudioOutput::device_latency);
        let total = output.map_or(0, AudioOutput::underruns);
        self.underruns.push_back((now, total));
        while self
            .underruns
            .front()
            .is_some_and(|&(t, _)| now.saturating_duration_since(t) > UNDERRUN_SPAN)
        {
            self.underruns.pop_front();
        }
        let first = self.underruns.front().map_or(total, |&(_, n)| n);
        Health {
            latency: self.age + audio_buffer,
            rtt,
            fps: self.fps,
            kbps: self.kbps,
            audio_buffer,
            device,
            underruns: u32::try_from(total - first).unwrap_or(u32::MAX),
            silence: now.saturating_duration_since(self.last_media),
        }
    }
}

fn report(handle: &Handle, health: &Health) {
    let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let _ = handle.set_receiver_report(ReceiverReport {
        buffer_ms: ms(health.audio_buffer),
        decode_ms: 0,
        latency_ms: ms(health.latency),
    });
}

async fn cast(
    launch: &str,
    shared: &Shared,
    notify: &Notify,
    commands: &mut UnboundedReceiver<Command>,
) -> Result<String, String> {
    let params: serde_json::Value = serde_json::from_str(launch).map_err(|e| e.to_string())?;
    let connect_uri = params["uri"].as_str().ok_or("launch parameters lack uri")?;
    let token = Token::from_base64url(
        params["token"]
            .as_str()
            .ok_or("launch parameters lack token")?,
    )
    .map_err(|e| e.to_string())?;
    let target = uri::parse(connect_uri).map_err(|e| e.to_string())?;
    let (handle, mut events) =
        kastio_transport::connect(connect_uri, sink_config(token, target.session)?)
            .await
            .map_err(|e| e.to_string())?;
    notify(Status::Casting);
    let mut video: Option<(u8, VideoDecoder)> = None;
    let mut last_select = None;
    let mut audio_track = None;
    let mut audio_decoder: Option<AudioDecoder> = None;
    let mut output: Option<AudioOutput> = None;
    let mut delay = Duration::ZERO;
    let mut meter = Meter::new(Instant::now());
    let mut tick = tokio::time::interval(REPORT_EVERY);
    let mut ending = false;
    let reason = loop {
        tokio::select! {
            _ = tick.tick() => {
                let health = meter.measure(Instant::now(), handle.stats().rtt, output.as_ref());
                report(&handle, &health);
                *shared.health.lock().unwrap_or_else(PoisonError::into_inner) = Some(health);
                notify(Status::Health);
            }
            event = events.recv() => match event {
                Some(Event::Select(select)) => {
                    delay = Duration::from_millis(select.target_delay_ms);
                    // A mid-cast select (the phone rotated) only changes some
                    // tracks; the rest, usually the sound, carry on untouched.
                    let unchanged = |t: &Track| {
                        last_select.as_ref().is_some_and(|old: &kastio_proto::control::Select| old.tracks.contains(t))
                    };
                    for track in select.tracks.iter().filter(|t| !unchanged(t)) {
                        match track {
                            Track::Video(v) => {
                                video = Some((v.id, VideoDecoder::new().map_err(|e| e.to_string())?));
                            }
                            Track::Audio(a) => {
                                audio_track = Some(a.id);
                                // Without sound the pictures run on arrival.
                                output = AudioOutput::open(Arc::clone(&shared.clock))
                                    .map_err(|e| log::warn!("receiver: no sound: {e}"))
                                    .ok();
                            }
                        }
                    }
                    handle.ready(select.select_id).map_err(|e| e.to_string())?;
                    last_select = Some(select);
                }
                Some(Event::Frame { header, payload, render_at }) if Some(header.track) == audio_track => {
                    if header.flags.contains(Flags::CONFIG) {
                        audio_decoder = AudioDecoder::new(&payload)
                            .map_err(|e| log::warn!("receiver: audio config: {e}"))
                            .ok();
                    } else if let (Some(decoder), Some(out)) = (audio_decoder.as_mut(), output.as_ref()) {
                        meter.media(payload.len(), render_at, delay);
                        for (pts, samples) in decoder.decode(&payload, header.pts) {
                            out.push(pts, samples);
                        }
                    }
                }
                Some(Event::Frame { header, payload, render_at }) => {
                    // CONFIG carries the parameter sets alone; the phone also puts
                    // them in front of every keyframe, which is what FFmpeg needs.
                    if let Some((id, decoder)) = video.as_mut()
                        && header.track == *id
                        && !header.flags.contains(Flags::CONFIG)
                    {
                        // Without sound, latency is measured on the pictures.
                        let age_at = if output.is_none() { render_at } else { None };
                        meter.media(payload.len(), age_at, delay);
                        for frame in decoder.decode(&payload, header.pts) {
                            meter.pictures += 1;
                            {
                                let mut queue = shared.pictures.lock().unwrap_or_else(PoisonError::into_inner);
                                queue.push_back(frame);
                                while let (Some(oldest), Some(newest)) = (queue.front(), queue.back()) {
                                    if newest.pts_us.saturating_sub(oldest.pts_us) <= MAX_WAITING_US {
                                        break;
                                    }
                                    queue.pop_front();
                                }
                            }
                            if !notify(Status::NewPicture) && !ending {
                                handle.close(Some("closed on the desktop".into()));
                                ending = true;
                            }
                        }
                    }
                }
                Some(Event::Closed(reason)) => break format!("{reason:?}"),
                None => break "connection closed".to_owned(),
                Some(_) => {}
            },
            _ = commands.recv(), if !ending => {
                // An explicit end, or the window and app went away.
                handle.close(Some("closed on the desktop".into()));
                ending = true;
            }
        }
    };
    Ok(reason)
}
