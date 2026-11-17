// SPDX-License-Identifier: GPL-3.0-or-later

//! The network side of the receiver, on its own thread: announce on the local
//! network, take a launch from the phone, run the Kastio session as a sink and
//! decode what arrives. After a cast it announces again.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kastio_discovery::announce::{Announcer, Identity, SSDP_PORT};
use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{AudioCapability, Track, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::FEATURE_STATS;
use kastio_proto::{Config, Event, Flags, Role, SessionId, Token};
use kastio_transport::{random_nonce, uri};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::audio::{AudioDecoder, AudioOutput};
use crate::sync::{self, SharedClock};
use crate::video::{Frame, VideoDecoder};

/// What the receiver tells the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Discoverable under this name, no cast running.
    Waiting(String),
    /// A phone is casting.
    Casting,
    /// A new picture is in the shared queue.
    NewPicture,
}

/// What the window asks of the receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// End the current cast and wait for the next.
    EndCast,
    /// End any cast and stop.
    Quit,
}

/// Decoded pictures waiting for their time; the window takes them.
pub type Pictures = Arc<Mutex<VecDeque<Frame>>>;

/// Pictures wait for their sound, which can be a quarter of a second behind
/// on a desktop audio stack; more than this span waiting means the window is
/// not keeping up, and the oldest go.
const MAX_WAITING_US: u64 = 1_000_000;

/// Where the receiver reports to; returns false once the window is gone.
pub type Notify = Box<dyn Fn(Status) -> bool + Send>;

enum After {
    NextCast,
    Quit,
}

/// Runs until [`Command::Quit`] or the window goes away.
pub fn run(
    name: &str,
    seed: &str,
    pictures: &Pictures,
    clock: &SharedClock,
    notify: &Notify,
    mut commands: UnboundedReceiver<Command>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("receiver: no runtime: {e}");
            return;
        }
    };
    let identity = Identity::new(seed, name.to_owned(), "Kastio desktop".into());
    runtime.block_on(async {
        loop {
            if !notify(Status::Waiting(name.to_owned())) {
                return;
            }
            let announcer = match Announcer::bind(identity.clone(), SSDP_PORT).await {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("receiver: cannot announce: {e}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };
            let launch = tokio::select! {
                launch = announcer.wait_for_launch() => launch,
                command = commands.recv() => match command {
                    Some(Command::EndCast) => continue,
                    Some(Command::Quit) | None => return,
                },
            };
            drop(announcer);
            let launch = match launch {
                Ok(json) => json,
                Err(e) => {
                    eprintln!("receiver: announce failed: {e}");
                    continue;
                }
            };
            let result = cast(&launch, pictures, clock, notify, &mut commands).await;
            sync::write(clock, None);
            pictures
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
            match result {
                Ok(After::NextCast) => {}
                Ok(After::Quit) => return,
                Err(e) => eprintln!("receiver: cast failed: {e}"),
            }
        }
    });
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

async fn cast(
    launch: &str,
    pictures: &Pictures,
    clock: &SharedClock,
    notify: &Notify,
    commands: &mut UnboundedReceiver<Command>,
) -> Result<After, String> {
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
    let mut audio_track = None;
    let mut audio_decoder: Option<AudioDecoder> = None;
    let mut output: Option<AudioOutput> = None;
    let mut quitting = false;
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(Event::Select(select)) => {
                    for track in &select.tracks {
                        match track {
                            Track::Video(v) => {
                                video = Some((v.id, VideoDecoder::new().map_err(|e| e.to_string())?));
                            }
                            Track::Audio(a) => {
                                audio_track = Some(a.id);
                                // Without sound the pictures run on arrival.
                                output = AudioOutput::open(Arc::clone(clock))
                                    .map_err(|e| eprintln!("receiver: no sound: {e}"))
                                    .ok();
                            }
                        }
                    }
                    handle.ready(select.select_id).map_err(|e| e.to_string())?;
                }
                Some(Event::Frame { header, payload, .. }) if Some(header.track) == audio_track => {
                    if header.flags.contains(Flags::CONFIG) {
                        audio_decoder = AudioDecoder::new(&payload)
                            .map_err(|e| eprintln!("receiver: audio config: {e}"))
                            .ok();
                    } else if let (Some(decoder), Some(out)) = (audio_decoder.as_mut(), output.as_ref()) {
                        for (pts, samples) in decoder.decode(&payload, header.pts) {
                            out.push(pts, samples);
                        }
                    }
                }
                Some(Event::Frame { header, payload, .. }) => {
                    // CONFIG carries the parameter sets alone; the phone also puts
                    // them in front of every keyframe, which is what FFmpeg needs.
                    if let Some((id, decoder)) = video.as_mut()
                        && header.track == *id
                        && !header.flags.contains(Flags::CONFIG)
                    {
                        for frame in decoder.decode(&payload, header.pts) {
                            {
                                let mut queue = pictures.lock().unwrap_or_else(PoisonError::into_inner);
                                queue.push_back(frame);
                                while let (Some(oldest), Some(newest)) = (queue.front(), queue.back()) {
                                    if newest.pts_us.saturating_sub(oldest.pts_us) <= MAX_WAITING_US {
                                        break;
                                    }
                                    queue.pop_front();
                                }
                            }
                            if !notify(Status::NewPicture) {
                                handle.close(Some("closed on the desktop".into()));
                                quitting = true;
                            }
                        }
                    }
                }
                Some(Event::Closed(reason)) => {
                    eprintln!("receiver: cast ended: {reason:?}");
                    break;
                }
                None => break,
                Some(_) => {}
            },
            command = commands.recv(), if !quitting => match command {
                Some(Command::EndCast) => handle.close(Some("closed on the desktop".into())),
                Some(Command::Quit) | None => {
                    handle.close(Some("closed on the desktop".into()));
                    quitting = true;
                }
            },
        }
    }
    Ok(if quitting {
        After::Quit
    } else {
        After::NextCast
    })
}
