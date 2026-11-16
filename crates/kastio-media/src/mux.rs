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
#[derive(Debug)]
pub struct Muxer {
    tracks: Vec<MuxTrack>,
    sequence: u32,
    origin_us: Option<u64>,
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
        }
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
