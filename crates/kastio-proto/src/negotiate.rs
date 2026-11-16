// SPDX-License-Identifier: MIT OR Apache-2.0

//! Capability matching: the source picks the `select` (spec: "Session
//! lifecycle", step 4).

use crate::control::{AudioCapability, AudioTrack, Select, Track, VideoCapability, VideoTrack};

/// Track id given to the video track.
pub const VIDEO_TRACK: u8 = 1;
/// Track id given to the audio track.
pub const AUDIO_TRACK: u8 = 2;

const PREFERRED_RATE: u32 = 48_000;

/// What the source offers, in its order of preference.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Capabilities {
    /// Video configurations the encoder can produce.
    pub video: Vec<VideoCapability>,
    /// Audio configurations the encoder can produce. Empty means no audio.
    pub audio: Vec<AudioCapability>,
}

/// Bitrates and delay the source puts in `select`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectParams {
    /// `selectId` for this choice.
    pub select_id: u64,
    /// Video bitrate in bits per second.
    pub video_bitrate: u32,
    /// Audio bitrate in bits per second.
    pub audio_bitrate: u32,
    /// Playout delay to suggest, in milliseconds.
    pub target_delay_ms: u64,
}

/// No video configuration both sides support (error 1002).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("no video codec and resolution both sides support")]
pub struct NoCommonConfig;

/// Builds the `select` for `ours` (the source) against the sink's lists.
///
/// Video takes the first source entry the sink also lists, with matching
/// codec and profile (a missing profile matches any), and the smaller of the
/// two maxima. Audio does the same, preferring 48 kHz when both list it. If no
/// audio matches, the session runs without audio rather than failing.
///
/// # Errors
///
/// Returns [`NoCommonConfig`] if no video configuration matches.
pub fn choose(
    ours: &Capabilities,
    sink_video: &[VideoCapability],
    sink_audio: &[AudioCapability],
    params: SelectParams,
) -> Result<Select, NoCommonConfig> {
    let video = ours
        .video
        .iter()
        .find_map(|src| {
            sink_video
                .iter()
                .find(|snk| video_compatible(src, snk))
                .map(|snk| video_track(src, snk, params.video_bitrate))
        })
        .ok_or(NoCommonConfig)?;
    let audio = ours.audio.iter().find_map(|src| {
        sink_audio
            .iter()
            .filter(|snk| snk.codec == src.codec)
            .find_map(|snk| audio_track(src, snk, params.audio_bitrate))
    });
    let tracks = core::iter::once(Track::Video(video))
        .chain(audio.map(Track::Audio))
        .collect();
    Ok(Select {
        select_id: params.select_id,
        target_delay_ms: params.target_delay_ms,
        tracks,
    })
}

fn video_compatible(src: &VideoCapability, snk: &VideoCapability) -> bool {
    let profiles_match = match (&src.profile, &snk.profile) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    };
    src.codec == snk.codec && profiles_match
}

fn video_track(src: &VideoCapability, snk: &VideoCapability, bitrate: u32) -> VideoTrack {
    VideoTrack {
        id: VIDEO_TRACK,
        codec: src.codec.clone(),
        profile: src
            .profile
            .clone()
            .or_else(|| snk.profile.clone())
            .unwrap_or_default(),
        width: src.max_width.min(snk.max_width),
        height: src.max_height.min(snk.max_height),
        fps: src.max_fps.min(snk.max_fps),
        bitrate,
    }
}

fn audio_track(src: &AudioCapability, snk: &AudioCapability, bitrate: u32) -> Option<AudioTrack> {
    let common = |rate: &&u32| snk.rates.contains(rate);
    let rate = src
        .rates
        .iter()
        .filter(common)
        .find(|&&r| r == PREFERRED_RATE)
        .or_else(|| src.rates.iter().find(common))?;
    Some(AudioTrack {
        id: AUDIO_TRACK,
        codec: src.codec.clone(),
        rate: *rate,
        channels: src.channels.min(snk.channels),
        bitrate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(codec: &str, profile: Option<&str>, w: u32, h: u32, fps: u32) -> VideoCapability {
        VideoCapability {
            codec: codec.into(),
            profile: profile.map(Into::into),
            level: None,
            max_width: w,
            max_height: h,
            max_fps: fps,
        }
    }

    fn audio(codec: &str, rates: &[u32], channels: u32) -> AudioCapability {
        AudioCapability {
            codec: codec.into(),
            rates: rates.to_vec(),
            channels,
        }
    }

    fn params() -> SelectParams {
        SelectParams {
            select_id: 1,
            video_bitrate: 6_000_000,
            audio_bitrate: 128_000,
            target_delay_ms: 40,
        }
    }

    fn source() -> Capabilities {
        Capabilities {
            video: vec![
                video("h264", Some("high"), 1920, 1080, 30),
                video("h264", Some("baseline"), 1920, 1080, 30),
            ],
            audio: vec![audio("aac-lc", &[44_100, 48_000], 2)],
        }
    }

    fn first_video(select: &Select) -> &VideoTrack {
        match &select.tracks[0] {
            Track::Video(v) => v,
            Track::Audio(_) => panic!("first track is audio"),
        }
    }

    fn audio_of(select: &Select) -> Option<&AudioTrack> {
        select.tracks.iter().find_map(|t| match t {
            Track::Audio(a) => Some(a),
            Track::Video(_) => None,
        })
    }

    #[test]
    fn choose_should_take_smaller_of_both_maxima() {
        let sink = [video("h264", Some("high"), 1280, 720, 60)];
        let s = choose(&source(), &sink, &[], params()).unwrap();
        assert_eq!(
            (
                first_video(&s).width,
                first_video(&s).height,
                first_video(&s).fps
            ),
            (1280, 720, 30)
        );
    }

    #[test]
    fn choose_should_fall_back_to_baseline() {
        let sink = [video("h264", Some("baseline"), 1920, 1080, 30)];
        let s = choose(&source(), &sink, &[], params()).unwrap();
        assert_eq!(first_video(&s).profile, "baseline");
    }

    #[test]
    fn choose_should_follow_source_preference() {
        let sink = [
            video("h264", Some("baseline"), 1920, 1080, 30),
            video("h264", Some("high"), 1920, 1080, 30),
        ];
        let s = choose(&source(), &sink, &[], params()).unwrap();
        assert_eq!(first_video(&s).profile, "high");
    }

    #[test]
    fn choose_should_match_sink_without_profile() {
        let sink = [video("h264", None, 1920, 1080, 30)];
        assert!(choose(&source(), &sink, &[], params()).is_ok());
    }

    #[test]
    fn choose_should_fail_without_common_video_codec() {
        let sink = [video("hevc", Some("main"), 1920, 1080, 30)];
        assert_eq!(choose(&source(), &sink, &[], params()), Err(NoCommonConfig));
    }

    #[test]
    fn choose_should_prefer_48_khz_when_both_list_it() {
        let sink_v = [video("h264", None, 1920, 1080, 30)];
        let sink_a = [audio("aac-lc", &[44_100, 48_000], 2)];
        let s = choose(&source(), &sink_v, &sink_a, params()).unwrap();
        assert_eq!(audio_of(&s).map(|a| a.rate), Some(48_000));
    }

    #[test]
    fn choose_should_use_other_common_rate_without_48_khz() {
        let sink_v = [video("h264", None, 1920, 1080, 30)];
        let sink_a = [audio("aac-lc", &[44_100], 2)];
        let s = choose(&source(), &sink_v, &sink_a, params()).unwrap();
        assert_eq!(audio_of(&s).map(|a| a.rate), Some(44_100));
    }

    #[test]
    fn choose_should_run_without_audio_when_none_matches() {
        let sink_v = [video("h264", None, 1920, 1080, 30)];
        let sink_a = [audio("opus", &[48_000], 2)];
        let s = choose(&source(), &sink_v, &sink_a, params()).unwrap();
        assert_eq!(audio_of(&s), None);
    }

    #[test]
    fn choose_should_give_tracks_ids_1_and_2() {
        let sink_v = [video("h264", None, 1920, 1080, 30)];
        let sink_a = [audio("aac-lc", &[48_000], 1)];
        let s = choose(&source(), &sink_v, &sink_a, params()).unwrap();
        assert_eq!(s.tracks.iter().map(Track::id).collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn choose_should_take_fewer_channels() {
        let sink_v = [video("h264", None, 1920, 1080, 30)];
        let sink_a = [audio("aac-lc", &[48_000], 1)];
        let s = choose(&source(), &sink_v, &sink_a, params()).unwrap();
        assert_eq!(audio_of(&s).map(|a| a.channels), Some(1));
    }
}
