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
    pub pts_us: u64,
    pub width: u32,
    pub height: u32,
    pub planes: [Plane; 3],
    pub colour: Colour,
}

pub struct VideoDecoder {
    decoder: ffmpeg::decoder::Video,
    picture: ffmpeg::frame::Video,
    /// A hardware picture copied back to memory (Windows only).
    #[cfg(windows)]
    downloaded: ffmpeg::frame::Video,
    /// Whether the decoding path has been logged; it is known only once a
    /// picture arrives, as FFmpeg may fall back to software after opening.
    #[cfg(windows)]
    reported_path: bool,
    warned_format: bool,
}

impl VideoDecoder {
    /// A low-delay H.264 decoder. On Windows it decodes on the GPU through
    /// D3D11 when it can, and in software otherwise.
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
        #[cfg(windows)]
        attach_gpu(&mut context);
        Ok(Self {
            decoder: context.decoder().video()?,
            picture: ffmpeg::frame::Video::empty(),
            #[cfg(windows)]
            downloaded: ffmpeg::frame::Video::empty(),
            #[cfg(windows)]
            reported_path: false,
            warned_format: false,
        })
    }

    /// Decodes one access unit (or the parameter sets) and returns the
    /// pictures it completed.
    pub fn decode(&mut self, data: &[u8], pts_us: u64) -> Vec<Frame> {
        let mut packet = ffmpeg::Packet::copy(data);
        packet.set_pts(i64::try_from(pts_us).ok());
        if let Err(e) = self.decoder.send_packet(&packet) {
            log::warn!("video: decoder refused a packet: {e}");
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

    /// The latest picture in memory: as decoded, or copied off the GPU.
    #[cfg(windows)]
    fn picture_in_memory(&mut self) -> Option<&ffmpeg::frame::Video> {
        let on_gpu = crate::hwdec::on_gpu(&self.picture);
        if !self.reported_path {
            self.reported_path = true;
            if on_gpu {
                log::info!("video: decoding on the GPU (d3d11va)");
            } else {
                log::info!("video: decoding in software");
            }
        }
        if !on_gpu {
            return Some(&self.picture);
        }
        match crate::hwdec::download(&self.picture, &mut self.downloaded) {
            Ok(()) => Some(&self.downloaded),
            Err(e) => {
                log::warn!("video: cannot copy a picture off the GPU: {e}");
                None
            }
        }
    }

    #[cfg(not(windows))]
    fn picture_in_memory(&mut self) -> Option<&ffmpeg::frame::Video> {
        Some(&self.picture)
    }

    fn copy_picture(&mut self) -> Option<Frame> {
        let mut warned = self.warned_format;
        let frame = self
            .picture_in_memory()
            .and_then(|p| to_frame(p, &mut warned));
        self.warned_format = warned;
        frame
    }
}

/// Attaches a D3D11 device so the decoder can decode on the GPU; without
/// one it stays a software decoder. Which one it uses is logged with the
/// first picture.
#[cfg(windows)]
fn attach_gpu(context: &mut codec::Context) {
    let attached = crate::hwdec::HwDevice::open().and_then(|device| device.attach(context));
    if let Err(e) = attached {
        log::info!("video: no d3d11va device: {e}");
    }
}

/// Copies a picture in memory into a [`Frame`]; `None` for a format the
/// renderer cannot draw, warned about once.
fn to_frame(p: &ffmpeg::frame::Video, warned: &mut bool) -> Option<Frame> {
    let plane = |i: usize| Plane {
        data: p.data(i).to_vec(),
        stride: u32::try_from(p.stride(i)).unwrap_or(0),
        width: p.plane_width(i),
        height: p.plane_height(i),
    };
    let (planes, full_range) = match p.format() {
        Pixel::YUV420P => (
            [plane(0), plane(1), plane(2)],
            p.color_range() == color::Range::JPEG,
        ),
        Pixel::YUVJ420P => ([plane(0), plane(1), plane(2)], true),
        // What GPU decoding hands back: chroma interleaved in one plane.
        Pixel::NV12 => {
            let (u, v) = split_chroma(p.data(1), p.stride(1), p.plane_width(1), p.plane_height(1));
            ([plane(0), u, v], p.color_range() == color::Range::JPEG)
        }
        other => {
            if !*warned {
                log::warn!("video: unsupported picture format {other:?}");
                *warned = true;
            }
            return None;
        }
    };
    Some(Frame {
        pts_us: p.pts().and_then(|v| u64::try_from(v).ok()).unwrap_or(0),
        width: p.width(),
        height: p.height(),
        planes,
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

/// Splits NV12's interleaved chroma plane (U and V alternating, rows
/// `stride` bytes apart) into separate U and V planes of `width` x `height`
/// samples. Rows cut short by a malformed plane are left as zeros.
fn split_chroma(uv: &[u8], stride: usize, width: u32, height: u32) -> (Plane, Plane) {
    let (w, h) = (width as usize, height as usize);
    let mut u = vec![0_u8; w * h];
    let mut v = vec![0_u8; w * h];
    for (row, (u_row, v_row)) in u
        .chunks_exact_mut(w.max(1))
        .zip(v.chunks_exact_mut(w.max(1)))
        .enumerate()
    {
        let Some(src) = uv.get(row * stride..).and_then(|r| r.get(..w * 2)) else {
            break;
        };
        for (i, pair) in src.chunks_exact(2).enumerate() {
            u_row[i] = pair[0];
            v_row[i] = pair[1];
        }
    }
    let plane = |data| Plane {
        data,
        stride: width,
        width,
        height,
    };
    (plane(u), plane(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_chroma_should_separate_u_and_v_and_skip_row_padding() {
        // 2x2 chroma, rows padded to 6 bytes.
        let uv = [1, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0];
        let (u, v) = split_chroma(&uv, 6, 2, 2);
        assert_eq!((u.data, v.data), (vec![1, 3, 5, 7], vec![2, 4, 6, 8]));
    }

    #[test]
    fn split_chroma_should_leave_zeros_for_a_short_plane() {
        let (u, v) = split_chroma(&[1, 2, 3, 4], 4, 2, 2);
        assert_eq!((u.data, v.data), (vec![1, 3, 0, 0], vec![2, 4, 0, 0]));
    }
}
