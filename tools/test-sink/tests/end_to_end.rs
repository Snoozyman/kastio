// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs the test-sink binary against an in-process source that plays the
//! kastio-media fixture clip, and checks the recording.

#![cfg(test)]

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use kastio_media::annexb::{nal_type, nal_units, parameter_sets};
use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{AudioCapability, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::FEATURE_STATS;
use kastio_proto::{Config, Event, Flags, Role, SessionId, State, Token};
use kastio_transport::{listen, now, random_nonce, uri};

const VIDEO_FRAMES: usize = 30;

fn fixture(name: &str) -> Vec<u8> {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../crates/kastio-media/tests/fixtures");
    std::fs::read(dir.join(name)).unwrap()
}

/// Access units of an Annex B stream (see kastio-media's fixture test).
fn access_units(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut units: Vec<Vec<u8>> = Vec::new();
    let mut has_slice = false;
    for nal in nal_units(stream) {
        let t = nal_type(nal).unwrap();
        let is_slice = matches!(t, 1 | 5);
        if units.is_empty() || (has_slice && (matches!(t, 6..=8) || is_slice)) {
            units.push(Vec::new());
            has_slice = false;
        }
        let unit = units.last_mut().unwrap();
        unit.extend_from_slice(&[0, 0, 0, 1]);
        unit.extend_from_slice(nal);
        has_slice |= is_slice;
    }
    units
}

fn adts_frames(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut pos = 0;
    while pos + 7 <= stream.len() {
        let h = &stream[pos..pos + 7];
        let header = if h[1] & 1 == 1 { 7 } else { 9 };
        let len = (usize::from(h[3] & 3) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
        frames.push(stream[pos + header..pos + len].to_vec());
        pos += len;
    }
    frames
}

fn source_config(session: &SessionId, token: &Token) -> Config {
    Config {
        role: Role::Source,
        name: "fixture source".into(),
        token: token.clone(),
        session: session.clone(),
        nonce: random_nonce().unwrap(),
        capabilities: Capabilities {
            video: vec![VideoCapability {
                codec: "h264".into(),
                profile: Some("high".into()),
                level: None,
                max_width: 160,
                max_height: 90,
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
        audio_bitrate: 64_000,
        target_delay_ms: 40,
    }
}

/// Plays the fixture through a real source while the sink binary records it.
async fn record(out: &PathBuf) -> std::process::Output {
    let session = SessionId::from_bytes([0x11; 16]);
    let token = Token::from_bytes([0x22; 32]);
    let (source, mut events) = listen(source_config(&session, &token), 0).await.unwrap();
    let launch = serde_json::json!({
        "uri": uri::build("127.0.0.1", source.local_port(), &session),
        "token": token.to_base64url(),
    });
    let sink = tokio::process::Command::new(env!("CARGO_BIN_EXE_kastio-test-sink"))
        .arg("--launch")
        .arg(launch.to_string())
        .arg("--out")
        .arg(out)
        .output();
    let play = async {
        while events.recv().await != Some(Event::StateChanged(State::Streaming)) {}
        let video = fixture("clip.h264");
        let units = access_units(&video);
        let (sps, pps) = parameter_sets(&video).unwrap();
        let config = [&[0, 0, 0, 1][..], sps, &[0, 0, 0, 1], pps].concat();
        source.send_frame(1, Flags::CONFIG, 0, &config).unwrap();
        source
            .send_frame(2, Flags::CONFIG, 0, &[0x11, 0x90])
            .unwrap();
        let audio = adts_frames(&fixture("clip.aac"));
        let start = now().as_micros() as u64;
        let (mut v, mut a) = (0, 0);
        while v < units.len() || a < audio.len() {
            let tv = start + v as u64 * 33_333;
            let ta = start + a as u64 * 1_000_000 * 1024 / 48_000;
            if v < units.len() && (a >= audio.len() || tv <= ta) {
                let key = nal_units(&units[v]).any(|n| nal_type(n) == Some(5));
                let flags = if key { Flags::KEY } else { Flags::NONE };
                source.send_frame(1, flags, tv, &units[v]).unwrap();
                v += 1;
            } else {
                source.send_frame(2, Flags::KEY, ta, &audio[a]).unwrap();
                a += 1;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        source.close(Some("done".into()));
    };
    let (output, ()) = tokio::join!(sink, play);
    output.unwrap()
}

fn out_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "kastio-test-sink-{name}-{}.mp4",
        std::process::id()
    ))
}

#[tokio::test(flavor = "multi_thread")]
async fn sink_should_record_every_video_frame() {
    let out = out_path("count");
    let output = record(&out).await;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stderr.contains(&format!("wrote {VIDEO_FRAMES} video")),
        "{stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg on PATH"]
async fn recording_should_decode_without_errors() {
    let out = out_path("decode");
    record(&out).await;
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-count_frames", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"])
        .arg(&out)
        .output()
        .unwrap();
    let decode = Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i"])
        .arg(&out)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert_eq!(
        (
            String::from_utf8_lossy(&probe.stdout).trim().to_owned(),
            String::from_utf8_lossy(&decode.stderr).into_owned()
        ),
        (VIDEO_FRAMES.to_string(), String::new())
    );
}
