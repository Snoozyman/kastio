// SPDX-License-Identifier: MIT OR Apache-2.0

//! Fragmented MP4 (ISO/IEC 14496-12): one init segment, then `moof` and
//! `mdat` pairs. Enough for MSE and for files players open.

use crate::MediaError;

/// Timescale of video tracks (90 kHz, as is usual for video).
pub const VIDEO_TIMESCALE: u32 = 90_000;

/// One track of the init segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackConfig {
    /// H.264 video.
    Video {
        /// Track id, from 1.
        id: u32,
        /// Picture width in pixels.
        width: u16,
        /// Picture height in pixels.
        height: u16,
        /// The `avcC` record.
        avcc: Vec<u8>,
    },
    /// AAC audio.
    Audio {
        /// Track id, from 1.
        id: u32,
        /// Sample rate in Hz, also the track's timescale.
        sample_rate: u32,
        /// Channel count.
        channels: u16,
        /// The AudioSpecificConfig.
        asc: Vec<u8>,
    },
}

impl TrackConfig {
    /// The track id.
    #[must_use]
    pub const fn id(&self) -> u32 {
        match self {
            Self::Video { id, .. } | Self::Audio { id, .. } => *id,
        }
    }

    /// Ticks per second of this track's media time.
    #[must_use]
    pub const fn timescale(&self) -> u32 {
        match self {
            Self::Video { .. } => VIDEO_TIMESCALE,
            Self::Audio { sample_rate, .. } => *sample_rate,
        }
    }
}

/// One sample of a fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// Duration in track timescale ticks.
    pub duration: u32,
    /// Whether it decodes on its own.
    pub key: bool,
    /// The sample bytes (length-prefixed NAL units for H.264).
    pub data: Vec<u8>,
}

/// Writes boxes into a buffer, patching each size when the box closes.
struct Writer {
    out: Vec<u8>,
}

impl Writer {
    fn new() -> Self {
        Self { out: Vec::new() }
    }

    fn boxed(&mut self, kind: &[u8; 4], body: impl FnOnce(&mut Self)) {
        let start = self.out.len();
        self.u32(0);
        self.out.extend_from_slice(kind);
        body(self);
        let size = u32::try_from(self.out.len() - start).unwrap_or(u32::MAX);
        self.out[start..start + 4].copy_from_slice(&size.to_be_bytes());
    }

    fn full(&mut self, kind: &[u8; 4], version: u8, flags: u32, body: impl FnOnce(&mut Self)) {
        self.boxed(kind, |w| {
            w.u32((u32::from(version) << 24) | (flags & 0x00ff_ffff));
            body(w);
        });
    }

    fn u8(&mut self, v: u8) {
        self.out.push(v);
    }

    fn u16(&mut self, v: u16) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    fn u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.out.extend_from_slice(&v.to_be_bytes());
    }

    fn zeros(&mut self, n: usize) {
        self.out.resize(self.out.len() + n, 0);
    }

    fn bytes(&mut self, b: &[u8]) {
        self.out.extend_from_slice(b);
    }

    fn matrix(&mut self) {
        for v in [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
            self.u32(v);
        }
    }
}

/// Builds the init segment: `ftyp` and `moov` with one `trak` per track.
#[must_use]
pub fn init_segment(tracks: &[TrackConfig]) -> Vec<u8> {
    let mut w = Writer::new();
    w.boxed(b"ftyp", |w| {
        w.bytes(b"isom");
        w.u32(0x200);
        for brand in [b"isom", b"iso6", b"avc1", b"mp41"] {
            w.bytes(brand);
        }
    });
    w.boxed(b"moov", |w| {
        let next_id = tracks.iter().map(TrackConfig::id).max().unwrap_or(0) + 1;
        w.full(b"mvhd", 0, 0, |w| {
            w.zeros(8);
            w.u32(1000);
            w.u32(0);
            w.u32(0x0001_0000);
            w.u16(0x0100);
            w.zeros(10);
            w.matrix();
            w.zeros(24);
            w.u32(next_id);
        });
        for track in tracks {
            trak(w, track);
        }
        w.boxed(b"mvex", |w| {
            for track in tracks {
                w.full(b"trex", 0, 0, |w| {
                    w.u32(track.id());
                    w.u32(1);
                    w.zeros(12);
                });
            }
        });
    });
    w.out
}

fn trak(w: &mut Writer, track: &TrackConfig) {
    let (is_video, width, height) = match track {
        TrackConfig::Video { width, height, .. } => (true, *width, *height),
        TrackConfig::Audio { .. } => (false, 0, 0),
    };
    w.boxed(b"trak", |w| {
        w.full(b"tkhd", 0, 0x3, |w| {
            w.zeros(8);
            w.u32(track.id());
            w.zeros(4);
            w.u32(0);
            w.zeros(8);
            w.u16(0);
            w.u16(0);
            w.u16(if is_video { 0 } else { 0x0100 });
            w.zeros(2);
            w.matrix();
            w.u32(u32::from(width) << 16);
            w.u32(u32::from(height) << 16);
        });
        w.boxed(b"mdia", |w| {
            w.full(b"mdhd", 0, 0, |w| {
                w.zeros(8);
                w.u32(track.timescale());
                w.u32(0);
                w.u16(0x55c4); // "und"
                w.u16(0);
            });
            w.full(b"hdlr", 0, 0, |w| {
                w.u32(0);
                w.bytes(if is_video { b"vide" } else { b"soun" });
                w.zeros(12);
                w.bytes(if is_video {
                    b"Kastio video\0"
                } else {
                    b"Kastio audio\0"
                });
            });
            w.boxed(b"minf", |w| {
                if is_video {
                    w.full(b"vmhd", 0, 1, |w| w.zeros(8));
                } else {
                    w.full(b"smhd", 0, 0, |w| w.zeros(4));
                }
                w.boxed(b"dinf", |w| {
                    w.full(b"dref", 0, 0, |w| {
                        w.u32(1);
                        w.full(b"url ", 0, 1, |_| {});
                    });
                });
                w.boxed(b"stbl", |w| {
                    w.full(b"stsd", 0, 0, |w| {
                        w.u32(1);
                        sample_entry(w, track);
                    });
                    w.full(b"stts", 0, 0, |w| w.u32(0));
                    w.full(b"stsc", 0, 0, |w| w.u32(0));
                    w.full(b"stsz", 0, 0, |w| w.zeros(8));
                    w.full(b"stco", 0, 0, |w| w.u32(0));
                });
            });
        });
    });
}

fn sample_entry(w: &mut Writer, track: &TrackConfig) {
    match track {
        TrackConfig::Video {
            width,
            height,
            avcc,
            ..
        } => w.boxed(b"avc1", |w| {
            w.zeros(6);
            w.u16(1);
            w.zeros(16);
            w.u16(*width);
            w.u16(*height);
            w.u32(0x0048_0000);
            w.u32(0x0048_0000);
            w.u32(0);
            w.u16(1);
            w.zeros(32);
            w.u16(0x0018);
            w.u16(0xffff);
            w.boxed(b"avcC", |w| w.bytes(avcc));
        }),
        TrackConfig::Audio {
            sample_rate,
            channels,
            asc,
            ..
        } => w.boxed(b"mp4a", |w| {
            w.zeros(6);
            w.u16(1);
            w.zeros(8);
            w.u16(*channels);
            w.u16(16);
            w.zeros(4);
            // 16.16 fixed point; rates above 65535 Hz do not fit and read 0.
            w.u32(if *sample_rate <= 0xffff {
                *sample_rate << 16
            } else {
                0
            });
            esds(w, asc);
        }),
    }
}

fn esds(w: &mut Writer, asc: &[u8]) {
    let descriptor = |w: &mut Writer, tag: u8, body: Vec<u8>| {
        w.u8(tag);
        // Four-byte size form, valid for any body under 256 MiB.
        let len = u32::try_from(body.len()).unwrap_or(0);
        w.bytes(&[
            0x80 | ((len >> 21) & 0x7f) as u8,
            0x80 | ((len >> 14) & 0x7f) as u8,
            0x80 | ((len >> 7) & 0x7f) as u8,
            (len & 0x7f) as u8,
        ]);
        w.bytes(&body);
    };
    let mut specific = Writer::new();
    descriptor(&mut specific, 0x05, asc.to_vec());
    let mut decoder = Writer::new();
    decoder.u8(0x40); // MPEG-4 audio
    decoder.u8(0x15); // audio stream
    decoder.zeros(3);
    decoder.zeros(8);
    decoder.bytes(&specific.out);
    let mut es = Writer::new();
    es.u16(0);
    es.u8(0);
    descriptor(&mut es, 0x04, decoder.out);
    descriptor(&mut es, 0x06, vec![0x02]);
    w.full(b"esds", 0, 0, |w| descriptor(w, 0x03, es.out));
}

/// Builds one `moof` and `mdat` pair carrying `samples` of one track,
/// starting at `base_time` in the track's timescale.
///
/// # Errors
///
/// Returns [`MediaError::TooLarge`] if the fragment exceeds 4 GiB.
pub fn fragment(
    sequence: u32,
    track_id: u32,
    base_time: u64,
    samples: &[Sample],
) -> Result<Vec<u8>, MediaError> {
    const DATA_OFFSET: u32 = 0x1;
    const DURATION: u32 = 0x100;
    const SIZE: u32 = 0x200;
    const FLAGS: u32 = 0x400;
    const BASE_IS_MOOF: u32 = 0x02_0000;
    const KEY_FLAGS: u32 = 0x0200_0000;
    const DELTA_FLAGS: u32 = 0x0101_0000;

    let mut w = Writer::new();
    let mut offset_at = 0;
    w.boxed(b"moof", |w| {
        w.full(b"mfhd", 0, 0, |w| w.u32(sequence));
        w.boxed(b"traf", |w| {
            w.full(b"tfhd", 0, BASE_IS_MOOF, |w| w.u32(track_id));
            w.full(b"tfdt", 1, 0, |w| w.u64(base_time));
            w.full(b"trun", 0, DATA_OFFSET | DURATION | SIZE | FLAGS, |w| {
                w.u32(u32::try_from(samples.len()).unwrap_or(u32::MAX));
                offset_at = w.out.len();
                w.u32(0);
                for s in samples {
                    w.u32(s.duration);
                    w.u32(u32::try_from(s.data.len()).unwrap_or(u32::MAX));
                    w.u32(if s.key { KEY_FLAGS } else { DELTA_FLAGS });
                }
            });
        });
    });
    let data_offset = u32::try_from(w.out.len() + 8).map_err(|_| MediaError::TooLarge)?;
    w.out[offset_at..offset_at + 4].copy_from_slice(&data_offset.to_be_bytes());
    let total: usize = samples.iter().map(|s| s.data.len()).sum();
    let mdat_size = u32::try_from(total + 8).map_err(|_| MediaError::TooLarge)?;
    w.u32(mdat_size);
    w.bytes(b"mdat");
    for s in samples {
        w.bytes(&s.data);
    }
    Ok(w.out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lists top-level box types and sizes.
    fn boxes(data: &[u8]) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos + 8 <= data.len() {
            let size = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
            out.push((
                String::from_utf8_lossy(&data[pos + 4..pos + 8]).into_owned(),
                size,
            ));
            pos += size.max(8);
        }
        out
    }

    fn video() -> TrackConfig {
        TrackConfig::Video {
            id: 1,
            width: 1920,
            height: 1080,
            avcc: vec![1, 0x64, 0, 0x28, 0xff, 0xe1, 0, 1, 0x67, 1, 0, 1, 0x68],
        }
    }

    fn audio() -> TrackConfig {
        TrackConfig::Audio {
            id: 2,
            sample_rate: 48_000,
            channels: 2,
            asc: vec![0x11, 0x90],
        }
    }

    #[test]
    fn init_segment_should_be_ftyp_then_moov() {
        let init = init_segment(&[video(), audio()]);
        let kinds: Vec<_> = boxes(&init).into_iter().map(|(k, _)| k).collect();
        assert_eq!(kinds, ["ftyp", "moov"]);
    }

    #[test]
    fn init_segment_box_sizes_should_cover_the_buffer() {
        let init = init_segment(&[video(), audio()]);
        let total: usize = boxes(&init).iter().map(|(_, s)| s).sum();
        assert_eq!(total, init.len());
    }

    #[test]
    fn fragment_should_be_moof_then_mdat() {
        let samples = [Sample {
            duration: 3000,
            key: true,
            data: vec![0, 0, 0, 1, 0x65],
        }];
        let frag = fragment(1, 1, 0, &samples).unwrap();
        let kinds: Vec<_> = boxes(&frag).into_iter().map(|(k, _)| k).collect();
        assert_eq!(kinds, ["moof", "mdat"]);
    }

    #[test]
    fn data_offset_should_point_at_first_sample_byte() {
        let samples = [Sample {
            duration: 1,
            key: false,
            data: vec![0xab, 0xcd],
        }];
        let frag = fragment(7, 1, 0, &samples).unwrap();
        let moof = boxes(&frag)[0].1;
        let trun = frag.windows(4).position(|w| w == b"trun").unwrap();
        // trun: type, version+flags, sample_count, then data_offset.
        let offset = u32::from_be_bytes(frag[trun + 12..trun + 16].try_into().unwrap()) as usize;
        assert_eq!((offset, frag[offset]), (moof + 8, 0xab));
    }
}
