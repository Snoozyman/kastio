// SPDX-License-Identifier: GPL-3.0-or-later

//! H.264 decoding with FFmpeg. Access units arrive in Annex B with the
//! parameter sets in-band, so the decoder needs no extradata.

use ffmpeg::codec::{self, threading};
use ffmpeg::format::Pixel;
use ffmpeg::util::color;
use ffmpeg_next as ffmpeg;

/// One plane of a decoded picture, rows `stride` bytes apart.
#[derive(Debug, Clone)]
pub struct Plane {
    pub data: Vec<u8>,
    pub stride: u32,
    pub width: u32,
    pub height: u32,
}

/// How to turn the planes into RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colour {
    /// BT.709 (HD) rather than BT.601 coefficients.
    pub bt709: bool,
    /// Full-range (JPEG) rather than limited-range (16 to 235) samples.
    pub full_range: bool,
}

/// A decoded picture in planar YUV 4:2:0.
#[derive(Debug, Clone)]
pub struct Frame {
    /// Capture time on the source clock, in microseconds.
    #[expect(dead_code, reason = "audio-led presentation timing reads it")]
    pub pts_us: u64,
    pub width: u32,
    pub height: u32,
    pub planes: [Plane; 3],
    pub colour: Colour,
}

pub struct VideoDecoder {
    decoder: ffmpeg::decoder::Video,
    picture: ffmpeg::frame::Video,
    warned_format: bool,
}

impl VideoDecoder {
    /// A low-delay H.264 decoder.
    ///
    /// # Errors
    ///
    /// Returns FFmpeg's error if it has no H.264 decoder or cannot open it.
    pub fn new() -> Result<Self, ffmpeg::Error> {
        ffmpeg::init()?;
        let codec = ffmpeg::decoder::find(codec::Id::H264).ok_or(ffmpeg::Error::DecoderNotFound)?;
        let mut context = codec::Context::new_with_codec(codec);
        context.set_flags(codec::Flags::LOW_DELAY);
        // Frame threading holds frames back; slice threading does not.
        context.set_threading(threading::Config {
            kind: threading::Type::Slice,
            count: 0,
        });
        Ok(Self {
            decoder: context.decoder().video()?,
            picture: ffmpeg::frame::Video::empty(),
            warned_format: false,
        })
    }

    /// Decodes one access unit (or the parameter sets) and returns the
    /// pictures it completed.
    pub fn decode(&mut self, data: &[u8], pts_us: u64) -> Vec<Frame> {
        let mut packet = ffmpeg::Packet::copy(data);
        packet.set_pts(i64::try_from(pts_us).ok());
        if let Err(e) = self.decoder.send_packet(&packet) {
            eprintln!("video: decoder refused a packet: {e}");
            return Vec::new();
        }
        let mut out = Vec::new();
        while self.decoder.receive_frame(&mut self.picture).is_ok() {
            if let Some(frame) = self.copy_picture() {
                out.push(frame);
            }
        }
        out
    }

    fn copy_picture(&mut self) -> Option<Frame> {
        let p = &self.picture;
        let full_range = match p.format() {
            Pixel::YUV420P => p.color_range() == color::Range::JPEG,
            Pixel::YUVJ420P => true,
            other => {
                if !self.warned_format {
                    eprintln!("video: unsupported picture format {other:?}");
                    self.warned_format = true;
                }
                return None;
            }
        };
        let plane = |i: usize| Plane {
            data: p.data(i).to_vec(),
            stride: u32::try_from(p.stride(i)).unwrap_or(0),
            width: p.plane_width(i),
            height: p.plane_height(i),
        };
        Some(Frame {
            pts_us: p.pts().and_then(|v| u64::try_from(v).ok()).unwrap_or(0),
            width: p.width(),
            height: p.height(),
            planes: [plane(0), plane(1), plane(2)],
            colour: Colour {
                // Phones encode HD; treat unspecified as BT.709.
                bt709: !matches!(
                    p.color_space(),
                    color::Space::BT470BG | color::Space::SMPTE170M
                ),
                full_range,
            },
        })
    }
}
