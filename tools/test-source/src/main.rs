// SPDX-License-Identifier: MIT OR Apache-2.0

//! Desktop test source: listens like the phone and plays an H.264 and AAC
//! clip on a loop, so a sink (the TV receiver, the test sink, a browser) can
//! be tested without a phone.
//!
//! ```text
//! kastio-test-source [--port 47001 | --dial-usb 47001] [--host 192.168.0.10] [--video clip.h264] [--audio clip.aac]
//! ```
//!
//! It prints the launch parameters to hand to the sink. The clips are Annex B
//! H.264 without B-frames and ADTS AAC at 48 kHz; the defaults are the tiny
//! kastio-media fixtures.
//!
//! With `--dial-usb PORT` it dials a sink listening with the USB profile
//! (spec: "USB profile"), such as an iPad behind `iproxy PORT:PORT`.

#![forbid(unsafe_code)]

use std::error::Error;
use std::net::{IpAddr, UdpSocket};
use std::process::ExitCode;
use std::time::Duration;

use kastio_media::adts;
use kastio_media::annexb::{access_units, is_idr, parameter_sets};
use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{AudioCapability, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::FEATURE_STATS;
use kastio_proto::{Config, Event, Flags, Role, State, usb_session, usb_token};
use kastio_transport::{connect, listen, now, random_nonce, random_session_id, random_token, uri};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../crates/kastio-media/tests/fixtures"
);
const FRAME_US: u64 = 33_333;
const AAC_FRAME_US: u64 = 1_000_000 * 1024 / 48_000;

struct Args {
    port: u16,
    /// Dial a USB-profile sink at 127.0.0.1:<port> instead of listening.
    dial_usb: Option<u16>,
    host: Option<String>,
    video: String,
    audio: String,
}

fn parse_args() -> Result<Args> {
    let mut args = Args {
        port: 47001,
        dial_usb: None,
        host: None,
        video: format!("{FIXTURES}/clip.h264"),
        audio: format!("{FIXTURES}/clip.aac"),
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--port" => args.port = value()?.parse()?,
            "--dial-usb" => args.dial_usb = Some(value()?.parse()?),
            "--host" => args.host = Some(value()?),
            "--video" => args.video = value()?,
            "--audio" => args.audio = value()?,
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    Ok(args)
}

/// The address other machines on the LAN reach this one at. Connecting a
/// UDP socket sends nothing; it only picks the outgoing interface.
fn lan_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

fn config(session: kastio_proto::SessionId, token: kastio_proto::Token) -> Result<Config> {
    Ok(Config {
        role: Role::Source,
        name: "Kastio test source".into(),
        token,
        session,
        nonce: random_nonce()?,
        capabilities: Capabilities {
            video: vec![VideoCapability {
                codec: "h264".into(),
                profile: Some("high".into()),
                level: None,
                max_width: 1920,
                max_height: 1080,
                max_fps: 30,
            }],
            audio: vec![AudioCapability {
                codec: "aac-lc".into(),
                rates: vec![48_000],
                channels: 2,
            }],
        },
        features: vec![FEATURE_STATS.into()],
        bitrate: BitrateLimits::default(),
        audio_bitrate: 128_000,
        target_delay_ms: 40,
    })
}

async fn run(args: Args) -> Result {
    let video_stream = std::fs::read(&args.video)?;
    let (asc, audio) = adts::frames(&std::fs::read(&args.audio)?);
    let units = access_units(&video_stream);
    let (sps, pps) = parameter_sets(&video_stream).ok_or("video has no SPS and PPS")?;
    let video_config = [&[0, 0, 0, 1][..], sps, &[0, 0, 0, 1], pps].concat();
    if units.is_empty() || audio.is_empty() {
        return Err("empty clip".into());
    }

    let (source, mut events) = if let Some(port) = args.dial_usb {
        let session = usb_session();
        let target = uri::build("127.0.0.1", port, &session);
        eprintln!("dialing {target} with the USB profile");
        connect(&target, config(session, usb_token())?).await?
    } else {
        let session = random_session_id()?;
        let token = random_token()?;
        let (source, events) = listen(config(session.clone(), token.clone())?, args.port).await?;
        let host = args
            .host
            .or_else(|| lan_address().map(|a| a.to_string()))
            .unwrap_or_else(|| "127.0.0.1".into());
        let connect = uri::build(&host, source.local_port(), &session);
        println!(
            "{{\"uri\":\"{connect}\",\"token\":\"{}\"}}",
            token.to_base64url()
        );
        eprintln!("waiting for a sink; Ctrl-C to stop");
        (source, events)
    };

    loop {
        match events.recv().await {
            Some(Event::StateChanged(State::Streaming)) => break,
            Some(Event::Closed(reason)) => {
                return Err(format!("closed before streaming: {reason:?}").into());
            }
            None => return Err("session ended".into()),
            Some(_) => {}
        }
    }
    eprintln!("streaming");
    let start = now().as_micros() as u64;
    source.send_frame(1, Flags::CONFIG, start, &video_config)?;
    source.send_frame(2, Flags::CONFIG, start, &asc)?;

    let (mut v, mut a) = (0u64, 0u64);
    let mut want_key = true;
    let mut report = tokio::time::interval(Duration::from_secs(5));
    loop {
        let tv = start + v * FRAME_US;
        let ta = start + a * AAC_FRAME_US;
        let next = tv.min(ta);
        let wait = Duration::from_micros(next.saturating_sub(now().as_micros() as u64));
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            event = events.recv() => match event {
                Some(Event::KeyframeRequest { .. }) => { want_key = true; continue; }
                Some(Event::Closed(reason)) => { eprintln!("closed: {reason:?}"); return Ok(()); }
                None => return Ok(()),
                Some(_) => continue,
            },
            _ = report.tick() => {
                let s = source.stats();
                eprintln!("sent {} frames, dropped {}, bitrate {}, latency {} ms", s.frames_sent, s.frames_dropped, s.bitrate, s.latency_ms);
                continue;
            }
            _ = tokio::signal::ctrl_c() => {
                source.close(Some("test source stopped".into()));
                // Let bye go out.
                tokio::time::sleep(Duration::from_millis(200)).await;
                return Ok(());
            }
        }
        if tv <= ta {
            let mut index = usize::try_from(v % units.len() as u64)?;
            if want_key {
                // Jump to the next keyframe in the clip, as an encoder would make one.
                while !is_idr(&units[index]) {
                    v += 1;
                    index = usize::try_from(v % units.len() as u64)?;
                }
                want_key = false;
            }
            let flags = if is_idr(&units[index]) {
                Flags::KEY
            } else {
                Flags::NONE
            };
            let _ = source.send_frame(1, flags, start + v * FRAME_US, &units[index]);
            v += 1;
        } else {
            let index = usize::try_from(a % audio.len() as u64)?;
            let _ = source.send_frame(2, Flags::KEY, ta, &audio[index]);
            a += 1;
        }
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
            eprintln!("kastio-test-source: {e}");
            ExitCode::FAILURE
        }
    }
}
