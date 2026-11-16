// SPDX-License-Identifier: MIT OR Apache-2.0

//! Turns timestamped frames into a fragmented MP4 stream.

use crate::MediaError;
use crate::annexb::to_length_prefixed;
use crate::mp4::{Sample, TrackConfig, fragment, init_segment};

/// AAC frames hold 1024 samples.
const AAC_FRAME: u32 = 1024;

#[derive(Debug)]
struct Pending {
    pts_us: u64,
    key: bool,
    data: Vec<u8>,
}

#[derive(Debug)]
struct MuxTrack {
    config: TrackConfig,
    pending: Option<Pending>,
    /// Default duration for the last sample, in timescale ticks.
    default_duration: u32,
}

/// Writes one fragment per frame. A frame is emitted when the next one on
/// its track arrives, since its duration is the gap between the two.
///
/// In live mode ([`Muxer::live`]) each frame is emitted at once with its
/// nominal duration (1/fps, or 1024 samples), so a player gets it a frame
/// sooner; its start time still comes from its own timestamp.
#[derive(Debug)]
pub struct Muxer {
    tracks: Vec<MuxTrack>,
    sequence: u32,
    origin_us: Option<u64>,
    live: bool,
}

impl Muxer {
    /// A muxer for these tracks; `video_fps` sets the last video frame's
    /// duration.
    #[must_use]
    pub fn new(tracks: Vec<TrackConfig>, video_fps: u32) -> Self {
        let tracks = tracks
            .into_iter()
            .map(|config| {
                let default_duration = match &config {
                    TrackConfig::Video { .. } => config.timescale() / video_fps.max(1),
                    TrackConfig::Audio { .. } => AAC_FRAME,
                };
                MuxTrack {
                    config,
                    pending: None,
                    default_duration,
                }
            })
            .collect();
        Self {
            tracks,
            sequence: 0,
            origin_us: None,
            live: false,
        }
    }

    /// A muxer that emits every frame as soon as it arrives.
    #[must_use]
    pub fn live(tracks: Vec<TrackConfig>, video_fps: u32) -> Self {
        Self {
            live: true,
            ..Self::new(tracks, video_fps)
        }
    }

    /// Timestamps are relative to the first frame, or to this time if set
    /// before it, so separate muxers can share one origin.
    pub fn set_origin(&mut self, origin_us: u64) {
        self.origin_us = Some(origin_us);
    }

    /// The time origin in microseconds, once fixed.
    #[must_use]
    pub const fn origin(&self) -> Option<u64> {
        self.origin_us
    }

    /// Sets the origin unless one is already fixed.
    pub fn set_origin_once(&mut self, origin_us: u64) {
        self.origin_us.get_or_insert(origin_us);
    }

    /// The init segment for all tracks.
    #[must_use]
    pub fn init_segment(&self) -> Vec<u8> {
        let configs: Vec<_> = self.tracks.iter().map(|t| t.config.clone()).collect();
        init_segment(&configs)
    }

    /// Adds one frame. Video is Annex B; audio is a raw AAC frame. Returns
    /// the bytes to append, which may be empty.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError`] for an unknown track or an oversized frame.
    pub fn push(
        &mut self,
        track_id: u32,
        pts_us: u64,
        key: bool,
        payload: &[u8],
    ) -> Result<Vec<u8>, MediaError> {
        let origin = *self.origin_us.get_or_insert(pts_us);
        let index = self
            .tracks
            .iter()
            .position(|t| t.config.id() == track_id)
            .ok_or(MediaError::UnknownTrack(track_id))?;
        let data = match self.tracks[index].config {
            TrackConfig::Video { .. } => to_length_prefixed(payload)?,
            TrackConfig::Audio { .. } => payload.to_vec(),
        };
        let next = Pending {
            pts_us: pts_us.max(origin),
            key,
            data,
        };
        if self.live {
            return self.emit(index, next, None);
        }
        let previous = self.tracks[index].pending.replace(next);
        match previous {
            Some(p) => self.emit(index, p, Some(pts_us)),
            None => Ok(Vec::new()),
        }
    }

    /// Emits every frame still waiting for its successor.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::TooLarge`] for an oversized fragment.
    pub fn finish(&mut self) -> Result<Vec<u8>, MediaError> {
        let mut out = Vec::new();
        for index in 0..self.tracks.len() {
            if let Some(p) = self.tracks[index].pending.take() {
                out.extend(self.emit(index, p, None)?);
            }
        }
        Ok(out)
    }

    fn emit(
        &mut self,
        index: usize,
        sample: Pending,
        next_pts_us: Option<u64>,
    ) -> Result<Vec<u8>, MediaError> {
        let origin = self.origin_us.unwrap_or(0);
        let track = &self.tracks[index];
        let scale = u64::from(track.config.timescale());
        let ticks = |us: u64| us.saturating_sub(origin) * scale / 1_000_000;
        let start = ticks(sample.pts_us);
        let duration = next_pts_us
            .map(ticks)
            .and_then(|end| end.checked_sub(start))
            .and_then(|d| u32::try_from(d).ok())
            .filter(|d| *d > 0)
            .unwrap_or(track.default_duration);
        self.sequence = self.sequence.wrapping_add(1);
        let samples = [Sample {
            duration,
            key: sample.key,
            data: sample.data,
        }];
        fragment(self.sequence, track.config.id(), start, &samples)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio() -> TrackConfig {
        TrackConfig::Audio {
            id: 2,
            sample_rate: 48_000,
            channels: 2,
            asc: vec![0x11, 0x90],
        }
    }

    #[test]
    fn default_mode_should_hold_first_frame() {
        let mut m = Muxer::new(vec![audio()], 30);
        assert!(m.push(2, 0, true, &[1]).unwrap().is_empty());
    }

    #[test]
    fn live_mode_should_emit_first_frame_at_once() {
        let mut m = Muxer::live(vec![audio()], 30);
        assert_eq!(&m.push(2, 0, true, &[1]).unwrap()[4..8], b"moof");
    }

    #[test]
    fn live_mode_should_have_nothing_left_to_finish() {
        let mut m = Muxer::live(vec![audio()], 30);
        m.push(2, 0, true, &[1]).unwrap();
        assert!(m.finish().unwrap().is_empty());
    }

    #[test]
    fn unknown_track_should_be_rejected() {
        let mut m = Muxer::new(vec![audio()], 30);
        assert_eq!(m.push(9, 0, true, &[1]), Err(MediaError::UnknownTrack(9)));
    }
}
