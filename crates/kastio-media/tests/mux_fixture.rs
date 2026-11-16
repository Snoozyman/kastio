// SPDX-License-Identifier: MIT OR Apache-2.0

//! Muxes a real H.264 and AAC clip and checks the result.

#![cfg(test)]

use std::path::PathBuf;
use std::process::Command;

use kastio_media::Muxer;
use kastio_media::aac::AudioConfig;
use kastio_media::annexb::{nal_type, nal_units, parameter_sets};
use kastio_media::avc::decoder_config;
use kastio_media::mp4::TrackConfig;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

/// Splits an Annex B stream into access units: a new one starts at an SPS,
/// an SEI, or a slice once the current unit already holds a slice.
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

/// Raw AAC frames and the AudioSpecificConfig from an ADTS stream.
fn adts_frames(stream: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut frames = Vec::new();
    let mut asc = Vec::new();
    let mut pos = 0;
    while pos + 7 <= stream.len() {
        let h = &stream[pos..pos + 7];
        let header_len = if h[1] & 1 == 1 { 7 } else { 9 };
        let len =
            ((usize::from(h[3] & 3)) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
        if asc.is_empty() {
            let object = u16::from((h[2] >> 6) + 1);
            let rate = u16::from((h[2] >> 2) & 0xf);
            let channels = u16::from(((h[2] & 1) << 2) | (h[3] >> 6));
            asc = ((object << 11) | (rate << 7) | (channels << 3))
                .to_be_bytes()
                .to_vec();
        }
        frames.push(stream[pos + header_len..pos + len].to_vec());
        pos += len;
    }
    (asc, frames)
}

/// Muxes the fixture clip as a phone would send it: video at 30 fps and
/// audio at 1024 samples per frame, interleaved by time.
fn mux() -> Vec<u8> {
    let video = fixture("clip.h264");
    let (sps, pps) = parameter_sets(&video).unwrap();
    let (asc, audio_frames) = adts_frames(&fixture("clip.aac"));
    let audio = AudioConfig::parse(&asc).unwrap();
    let mut muxer = Muxer::new(
        vec![
            TrackConfig::Video {
                id: 1,
                width: 160,
                height: 90,
                avcc: decoder_config(sps, pps).unwrap(),
            },
            TrackConfig::Audio {
                id: 2,
                sample_rate: audio.sample_rate,
                channels: u16::from(audio.channels),
                asc,
            },
        ],
        30,
    );
    let mut out = muxer.init_segment();
    let start = 5_000_000u64;
    let mut events: Vec<(u64, u32, bool, Vec<u8>)> = access_units(&video)
        .into_iter()
        .enumerate()
        .map(|(i, au)| {
            let key = nal_units(&au).any(|n| nal_type(n) == Some(5));
            (start + i as u64 * 33_333, 1, key, au)
        })
        .collect();
    events.extend(
        audio_frames
            .into_iter()
            .enumerate()
            .map(|(i, f)| (start + i as u64 * 1_000_000 * 1024 / 48_000, 2, true, f)),
    );
    events.sort_by_key(|e| e.0);
    for (pts, track, key, data) in events {
        out.extend(muxer.push(track, pts, key, &data).unwrap());
    }
    out.extend(muxer.finish().unwrap());
    out
}

#[test]
fn fixture_should_split_into_30_video_frames() {
    assert_eq!(access_units(&fixture("clip.h264")).len(), 30);
}

#[test]
fn fixture_should_hold_two_keyframes() {
    let keys = access_units(&fixture("clip.h264"))
        .iter()
        .filter(|au| nal_units(au).any(|n| nal_type(n) == Some(5)))
        .count();
    assert_eq!(keys, 2);
}

#[test]
fn muxed_stream_should_start_with_init_segment() {
    assert_eq!(&mux()[4..8], b"ftyp");
}

/// Needs ffprobe and ffmpeg: `cargo test -p kastio-media -- --ignored`.
#[test]
#[ignore = "needs ffmpeg on PATH"]
fn ffmpeg_should_decode_every_frame() {
    let path = std::env::temp_dir().join("kastio-media-fixture.mp4");
    std::fs::write(&path, mux()).unwrap();
    let count = |stream: &str| {
        let out = Command::new("ffprobe")
            .args(["-v", "error", "-count_frames", "-select_streams", stream])
            .args(["-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"])
            .arg(&path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let decode = Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i"])
        .arg(&path)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert_eq!(
        (
            count("v:0"),
            count("a:0"),
            decode.status.success(),
            String::from_utf8_lossy(&decode.stderr).into_owned()
        ),
        ("30".to_owned(), audio_count(), true, String::new())
    );
}

fn audio_count() -> String {
    adts_frames(&fixture("clip.aac")).1.len().to_string()
}
