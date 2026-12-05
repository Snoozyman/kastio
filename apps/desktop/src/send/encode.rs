// SPDX-License-Identifier: GPL-3.0-or-later

//! H.264 and AAC-LC encoding with FFmpeg for the sender.
//!
//! H.264 tries NVENC, then VAAPI on each render node (AMD and Intel, through
//! [`super::hwenc`]), then VideoToolbox (macOS), then AMF, Quick Sync and
//! Media Foundation (Windows), then libx264 when the FFmpeg
//! build has it (docs/plan.md,
//! desktop sender). `KASTIO_VIDEO_ENCODER=<name>` tries only that encoder,
//! for testing one that would otherwise lose to an earlier one. Output is Annex B
//! with the parameter sets in-band; each keyframe is preceded by a CONFIG
//! message carrying the SPS and PPS whenever they change.

use std::time::Duration;

use ffmpeg::codec::{self, Flags as CodecFlags};
use ffmpeg::format::{Pixel, Sample, sample};
use ffmpeg::software::scaling;
use ffmpeg::util::color;
use ffmpeg::{ChannelLayout, Dictionary, Rational, frame, picture};
use ffmpeg_next as ffmpeg;
use kastio_media::annexb::parameter_sets;
use kastio_proto::Flags;

use super::capture::{AUDIO_CHANNELS, AUDIO_RATE, PixelFormat, ScreenFrame};
use super::hwenc::{self, HwFrames};

/// Microseconds: packet timestamps are capture times on the session clock.
const MICROS: Rational = Rational(1, 1_000_000);
/// AAC-LC frames are this many samples per channel.
pub const AAC_FRAME: usize = 1024;
/// A keyframe at least this often, in seconds, besides the ones the sink asks for.
const GOP_SECONDS: u32 = 5;

/// One message for the session: a configuration, a keyframe or a delta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoded {
    /// `CONFIG`, `KEY` or none.
    pub flags: Flags,
    /// Capture time on the session clock, in microseconds.
    pub pts_us: u64,
    /// Annex B access unit, parameter sets, raw AAC frame or AudioSpecificConfig.
    pub data: Vec<u8>,
}

/// An H.264 encoder candidate and the options that make it low-latency.
struct Candidate {
    name: &'static str,
    /// The format pictures are converted to before encoding.
    format: Pixel,
    /// Pictures go through VAAPI surfaces.
    vaapi: bool,
    /// Keeps the bitrate it opened with; reopened to change it.
    fixed_rate: bool,
    options: &'static [(&'static str, &'static str)],
}

/// The environment variable that limits the encoders tried to one.
const ENCODER_VAR: &str = "KASTIO_VIDEO_ENCODER";

static CANDIDATES: [Candidate; 7] = [
    Candidate {
        name: "h264_nvenc",
        format: Pixel::YUV420P,
        vaapi: false,
        fixed_rate: false,
        options: &[
            ("preset", "p1"),
            ("tune", "ull"),
            ("zerolatency", "1"),
            ("delay", "0"),
            ("rc", "cbr"),
            ("forced-idr", "1"),
        ],
    },
    Candidate {
        name: "h264_vaapi",
        format: Pixel::NV12,
        vaapi: true,
        fixed_rate: true,
        options: &[
            ("rc_mode", "CBR"),
            // One frame in flight: each picture comes out before the next goes in.
            ("async_depth", "1"),
        ],
    },
    Candidate {
        name: "h264_videotoolbox",
        format: Pixel::NV12,
        vaapi: false,
        fixed_rate: false,
        options: &[
            ("realtime", "1"),
            // Hardware only: a software fallback would be slower than libx264.
            ("allow_sw", "0"),
        ],
    },
    // AMD on Windows. Fixed rate: whether AMF follows a new bitrate mid-stream
    // is unchecked, so it is reopened like VAAPI.
    Candidate {
        name: "h264_amf",
        format: Pixel::NV12,
        vaapi: false,
        fixed_rate: true,
        options: &[
            ("usage", "ultralowlatency"),
            ("quality", "speed"),
            ("rc", "cbr"),
            ("latency", "1"),
        ],
    },
    // Intel Quick Sync.
    Candidate {
        name: "h264_qsv",
        format: Pixel::NV12,
        vaapi: false,
        fixed_rate: true,
        options: &[
            ("preset", "veryfast"),
            ("async_depth", "1"),
            ("look_ahead", "0"),
            ("low_delay_brc", "1"),
            ("forced_idr", "1"),
        ],
    },
    // Media Foundation: whatever hardware encoder Windows offers.
    Candidate {
        name: "h264_mf",
        format: Pixel::NV12,
        vaapi: false,
        fixed_rate: true,
        options: &[
            // Hardware only: its software encoder would lose to libx264.
            ("hw_encoding", "1"),
            ("scenario", "display_remoting"),
            ("rate_control", "cbr"),
        ],
    },
    Candidate {
        name: "libx264",
        format: Pixel::YUV420P,
        vaapi: false,
        fixed_rate: false,
        options: &[
            ("preset", "ultrafast"),
            ("tune", "zerolatency"),
            ("forced-idr", "1"),
        ],
    },
];

/// What the encoder is asked to produce, from the `select` in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoSettings {
    /// Output width in pixels; even.
    pub width: u32,
    /// Output height in pixels; even.
    pub height: u32,
    /// Frames per second the sink accepts.
    pub fps: u32,
    /// Starting bitrate in bits per second.
    pub bitrate: u32,
}

/// H.264 encoder fed with captured screen frames.
pub struct VideoEncoder {
    encoder: ffmpeg::encoder::Video,
    name: &'static str,
    format: Pixel,
    settings: VideoSettings,
    scaler: Option<(scaling::Context, (u32, u32, PixelFormat))>,
    input: Option<frame::Video>,
    /// The scaled picture before it is centred in `output`; `None` when it fills it.
    inner: Option<frame::Video>,
    output: frame::Video,
    /// GPU surfaces `output` is uploaded into, for VAAPI.
    surfaces: Option<HwFrames>,
    /// What was opened, to open it again at another bitrate (VAAPI).
    candidate: &'static Candidate,
    profile: String,
    want_key: bool,
}

/// VAAPI is reopened for a new bitrate only when it is at least this many
/// percent away from the current one: a cut (30 or 50 %) applies at once,
/// while the 5 % raises are gathered into one reopen every few seconds.
const REOPEN_PERCENT: u64 = 20;

/// True when `wanted` is far enough from `current` to reopen the encoder.
fn worth_reopening(current: u32, wanted: u32) -> bool {
    let (current, wanted) = (u64::from(current), u64::from(wanted));
    current.abs_diff(wanted) * 100 >= current * REOPEN_PERCENT
}

fn capture_pixel(format: PixelFormat) -> Pixel {
    match format {
        PixelFormat::Bgrx => Pixel::BGRZ,
        PixelFormat::Bgra => Pixel::BGRA,
        PixelFormat::Rgbx => Pixel::RGBZ,
        PixelFormat::Rgba => Pixel::RGBA,
    }
}

impl VideoEncoder {
    /// Opens the first encoder that works for `settings`.
    ///
    /// # Errors
    ///
    /// Returns the last FFmpeg error if no candidate opens.
    pub fn new(settings: VideoSettings, profile: &str) -> Result<Self, ffmpeg::Error> {
        let only = std::env::var(ENCODER_VAR).ok();
        Self::first_of(only.as_deref(), settings, profile)
    }

    /// Opens the first candidate that works, or only the one named `only`.
    fn first_of(
        only: Option<&str>,
        settings: VideoSettings,
        profile: &str,
    ) -> Result<Self, ffmpeg::Error> {
        ffmpeg::init()?;
        let mut last = ffmpeg::Error::EncoderNotFound;
        let wanted = CANDIDATES
            .iter()
            .filter(|c| only.is_none_or(|name| name == c.name));
        for candidate in wanted {
            match open_candidate(candidate, settings, profile) {
                Ok((encoder, surfaces, device)) => {
                    log::info!(
                        "video: encoding {}x{} at {} fps with {}{device}",
                        settings.width,
                        settings.height,
                        settings.fps,
                        candidate.name
                    );
                    return Ok(Self {
                        encoder,
                        surfaces,
                        candidate,
                        profile: profile.to_owned(),
                        name: candidate.name,
                        format: candidate.format,
                        settings,
                        scaler: None,
                        input: None,
                        inner: None,
                        output: frame::Video::new(
                            candidate.format,
                            settings.width,
                            settings.height,
                        ),
                        want_key: true,
                    });
                }
                Err(e) => {
                    log::info!("video: {} is not usable: {e}", candidate.name);
                    last = e;
                }
            }
        }
        Err(last)
    }

    /// The FFmpeg encoder in use.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// The settings the encoder was opened with.
    #[must_use]
    pub const fn settings(&self) -> VideoSettings {
        self.settings
    }

    /// The next frame is encoded as an IDR.
    pub fn request_keyframe(&mut self) {
        self.want_key = true;
    }

    /// Follows congestion control. NVENC and libx264 reconfigure on the fly;
    /// FFmpeg's VAAPI encoder keeps the rate it was opened with, so it is
    /// opened again (and starts with a keyframe) when the change is large.
    pub fn set_bitrate(&mut self, bits_per_second: u32) {
        if !self.candidate.fixed_rate {
            let rate = usize::try_from(bits_per_second).unwrap_or(usize::MAX);
            self.encoder.set_bit_rate(rate);
            self.encoder.set_max_bit_rate(rate);
            self.settings.bitrate = bits_per_second;
            return;
        }
        if !worth_reopening(self.settings.bitrate, bits_per_second) {
            return;
        }
        let settings = VideoSettings {
            bitrate: bits_per_second,
            ..self.settings
        };
        match open_candidate(self.candidate, settings, &self.profile) {
            Ok((encoder, surfaces, _)) => {
                self.encoder = encoder;
                self.surfaces = surfaces;
                self.settings = settings;
                self.want_key = true;
            }
            // The old encoder keeps going at its old rate.
            Err(e) => log::warn!(
                "video: cannot reopen {} at {bits_per_second}: {e}",
                self.name
            ),
        }
    }

    /// Scales and encodes one frame; returns what to send, in order.
    ///
    /// # Errors
    ///
    /// Returns FFmpeg's error if scaling or encoding fails.
    pub fn encode(&mut self, screen: &ScreenFrame) -> Result<Vec<Encoded>, ffmpeg::Error> {
        let key = (screen.width, screen.height, screen.format);
        let (inner_w, inner_h) = letterbox(
            (screen.width, screen.height),
            (self.settings.width, self.settings.height),
        );
        if self.scaler.as_ref().is_none_or(|(_, k)| *k != key) {
            let scaler = scaling::Context::get(
                capture_pixel(screen.format),
                screen.width,
                screen.height,
                self.format,
                inner_w,
                inner_h,
                scaling::Flags::BILINEAR,
            )?;
            self.scaler = Some((scaler, key));
            self.input = Some(frame::Video::new(
                capture_pixel(screen.format),
                screen.width,
                screen.height,
            ));
            let boxed = (inner_w, inner_h) != (self.settings.width, self.settings.height);
            self.inner = boxed.then(|| frame::Video::new(self.format, inner_w, inner_h));
            fill_black(&mut self.output);
        }
        let (Some((scaler, _)), Some(input)) = (self.scaler.as_mut(), self.input.as_mut()) else {
            return Err(ffmpeg::Error::Bug);
        };
        copy_rows(input, &screen.data, screen.width);
        match self.inner.as_mut() {
            None => scaler.run(input, &mut self.output)?,
            Some(inner) => {
                scaler.run(input, inner)?;
                place_centred(inner, &mut self.output);
            }
        }
        let pts = i64::try_from(screen.captured.as_micros()).map_err(|_| ffmpeg::Error::Bug)?;
        self.output.set_pts(Some(pts));
        self.output.set_kind(if self.want_key {
            picture::Type::I
        } else {
            picture::Type::None
        });
        self.want_key = false;
        match &self.surfaces {
            Some(surfaces) => {
                let surface = surfaces.upload(&self.output)?;
                self.encoder.send_frame(&surface)?;
            }
            None => self.encoder.send_frame(&self.output)?,
        }
        self.drain()
    }

    fn drain(&mut self) -> Result<Vec<Encoded>, ffmpeg::Error> {
        let mut out = Vec::new();
        let mut packet = ffmpeg::Packet::empty();
        loop {
            match self.encoder.receive_packet(&mut packet) {
                Ok(()) => {}
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::util::error::EAGAIN => {
                    break;
                }
                Err(ffmpeg::Error::Eof) => break,
                Err(e) => return Err(e),
            }
            let Some(data) = packet.data() else { continue };
            let pts_us = packet
                .pts()
                .and_then(|p| u64::try_from(p).ok())
                .unwrap_or_default();
            // Every keyframe carries its parameter sets as a CONFIG; the
            // sender drops repeats once the sink has accepted one.
            if packet.is_key()
                && let Some((sps, pps)) = parameter_sets(data)
            {
                out.push(Encoded {
                    flags: Flags::CONFIG,
                    pts_us,
                    data: [&[0, 0, 0, 1][..], sps, &[0, 0, 0, 1], pps].concat(),
                });
            }
            out.push(Encoded {
                flags: if packet.is_key() {
                    Flags::KEY
                } else {
                    Flags::NONE
                },
                pts_us,
                data: data.to_vec(),
            });
        }
        Ok(out)
    }
}

/// An opened encoder, its VAAPI surfaces if any, and the device for the log.
type Opened = (ffmpeg::encoder::Video, Option<HwFrames>, String);

/// Opens `candidate`; a VAAPI one on the first render node that can encode.
fn open_candidate(
    candidate: &Candidate,
    settings: VideoSettings,
    profile: &str,
) -> Result<Opened, ffmpeg::Error> {
    if !candidate.vaapi {
        return open(candidate, settings, profile, None).map(|e| (e, None, String::new()));
    }
    let mut last = ffmpeg::Error::EncoderNotFound;
    for node in hwenc::render_nodes() {
        let attempt = HwFrames::new(&node, settings.width, settings.height).and_then(|surfaces| {
            let encoder = open(candidate, settings, profile, Some(&surfaces))?;
            Ok((encoder, Some(surfaces), format!(" on {node}")))
        });
        match attempt {
            Ok(opened) => return Ok(opened),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// FFmpeg's name for `profile` in `encoder`: VAAPI has no plain baseline,
/// only the constrained one the spec's baseline means anyway.
fn profile_for<'a>(encoder: &str, profile: &'a str) -> &'a str {
    match (encoder, profile) {
        ("h264_vaapi", "baseline") => "constrained_baseline",
        _ => profile,
    }
}

fn open(
    candidate: &Candidate,
    settings: VideoSettings,
    profile: &str,
    surfaces: Option<&HwFrames>,
) -> Result<ffmpeg::encoder::Video, ffmpeg::Error> {
    let codec =
        ffmpeg::encoder::find_by_name(candidate.name).ok_or(ffmpeg::Error::EncoderNotFound)?;
    let mut video = codec::Context::new_with_codec(codec).encoder().video()?;
    video.set_width(settings.width);
    video.set_height(settings.height);
    match surfaces {
        Some(surfaces) => {
            video.set_format(Pixel::VAAPI);
            surfaces.attach(&mut video)?;
        }
        None => video.set_format(candidate.format),
    }
    video.set_time_base(MICROS);
    video.set_frame_rate(Some(Rational(i32::try_from(settings.fps).unwrap_or(30), 1)));
    video.set_gop(settings.fps * GOP_SECONDS);
    video.set_max_b_frames(0);
    let rate = usize::try_from(settings.bitrate).unwrap_or(usize::MAX);
    video.set_bit_rate(rate);
    video.set_max_bit_rate(rate);
    // swscale converts with BT.601 coefficients; say so in the stream.
    video.set_colorspace(color::Space::SMPTE170M);
    video.set_color_range(color::Range::MPEG);
    video.set_color_primaries(color::Primaries::SMPTE170M);
    video.set_flags(CodecFlags::LOW_DELAY);
    let mut options = Dictionary::new();
    for (key, value) in candidate.options {
        options.set(key, value);
    }
    options.set("profile", profile_for(candidate.name, profile));
    if candidate.name == "libx264" {
        // Without a VBV buffer libx264 ignores the max rate and lets noisy
        // screens burst far past it; a quarter second of the rate holds it.
        options.set("bufsize", &(settings.bitrate / 4).to_string());
    }
    video.open_with(options)
}

/// The largest even-sized picture with the screen's shape that fits the
/// frame; the rest of the frame stays black (spec: TVs keep the fixed frame).
#[must_use]
pub fn letterbox(screen: (u32, u32), frame: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (u64::from(screen.0.max(1)), u64::from(screen.1.max(1)));
    let (fw, fh) = (u64::from(frame.0), u64::from(frame.1));
    let (w, h) = if sw * fh >= sh * fw {
        (fw, sh * fw / sw)
    } else {
        (sw * fh / sh, fh)
    };
    let even = |v: u64| u32::try_from(v & !1).unwrap_or(u32::MAX).max(2);
    (even(w), even(h))
}

/// The size a desktop sink gets: the screen's shape scaled to fit `bounds`,
/// floored to multiples of 16 as the phone does.
#[must_use]
pub fn fit_screen(screen: (u32, u32), bounds: (u32, u32)) -> (u32, u32) {
    let (w, h) = letterbox(screen, bounds);
    let floor16 = |v: u32| (v / 16 * 16).max(16);
    (floor16(w).min(bounds.0), floor16(h).min(bounds.1))
}

/// Paints a YUV 4:2:0 frame black (limited range): planar YUV420P, or NV12
/// with its chroma interleaved in one plane.
fn fill_black(frame: &mut frame::Video) {
    for plane in 0..frame.planes() {
        frame
            .data_mut(plane)
            .fill(if plane == 0 { 16 } else { 128 });
    }
}

/// Copies a smaller YUV 4:2:0 picture (YUV420P or NV12, as `frame`) into the
/// centre of `frame`.
fn place_centred(inner: &frame::Video, frame: &mut frame::Video) {
    let x0 = ((frame.width() - inner.width()) / 2) & !1;
    let y0 = ((frame.height() - inner.height()) / 2) & !1;
    // NV12's one chroma plane holds U and V side by side: full width in bytes.
    let interleaved = frame.format() == Pixel::NV12;
    for plane in 0..frame.planes() {
        let shift = u32::from(plane > 0);
        let across = if interleaved { 0 } else { shift };
        let (x, y) = ((x0 >> across) as usize, (y0 >> shift) as usize);
        let width = (inner.width() >> across) as usize;
        let rows = (inner.height() >> shift) as usize;
        let (from_stride, to_stride) = (inner.stride(plane), frame.stride(plane));
        let from = inner.data(plane);
        let to = frame.data_mut(plane);
        for row in 0..rows {
            let source = from.get(row * from_stride..row * from_stride + width);
            let start = (y + row) * to_stride + x;
            if let (Some(source), Some(target)) = (source, to.get_mut(start..start + width)) {
                target.copy_from_slice(source);
            }
        }
    }
}

/// Copies packed 4-byte pixels into a frame whose rows may be padded.
fn copy_rows(frame: &mut frame::Video, data: &[u8], width: u32) {
    let row = width as usize * 4;
    let stride = frame.stride(0);
    let plane = frame.data_mut(0);
    for (y, line) in data.chunks_exact(row).enumerate() {
        if let Some(target) = plane.get_mut(y * stride..y * stride + row) {
            target.copy_from_slice(line);
        }
    }
}

/// The two-byte AudioSpecificConfig for AAC-LC at the given rate and channels.
#[must_use]
pub fn audio_specific_config(rate: u32, channels: u32) -> Option<[u8; 2]> {
    const RATES: [u32; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8_000, 7_350,
    ];
    const AAC_LC: u8 = 2;
    let index = u8::try_from(RATES.iter().position(|&r| r == rate)?).ok()?;
    let channels = u8::try_from(channels)
        .ok()
        .filter(|&c| (1..=7).contains(&c))?;
    Some([
        (AAC_LC << 3) | (index >> 1),
        ((index & 1) << 7) | (channels << 3),
    ])
}

/// AAC-LC encoder fed with captured stereo samples.
pub struct AudioEncoder {
    encoder: ffmpeg::encoder::Audio,
    /// Per-channel samples waiting for a full AAC frame.
    pending: [Vec<f32>; 2],
    /// Session-clock time of sample 0 of the encoder's timeline.
    origin: Duration,
    /// Samples per channel handed to the encoder so far.
    fed: u64,
    frame: frame::Audio,
}

/// A capture this far off the encoder's timeline re-anchors it.
const AUDIO_DRIFT: Duration = Duration::from_millis(40);

impl AudioEncoder {
    /// Opens FFmpeg's AAC encoder at `bitrate`.
    ///
    /// # Errors
    ///
    /// Returns FFmpeg's error if it has no AAC encoder or cannot open it.
    pub fn new(bitrate: u32) -> Result<Self, ffmpeg::Error> {
        ffmpeg::init()?;
        let codec = ffmpeg::encoder::find(codec::Id::AAC).ok_or(ffmpeg::Error::EncoderNotFound)?;
        let mut audio = codec::Context::new_with_codec(codec).encoder().audio()?;
        let rate = i32::try_from(AUDIO_RATE).map_err(|_| ffmpeg::Error::Bug)?;
        audio.set_rate(rate);
        audio.set_format(Sample::F32(sample::Type::Planar));
        audio.set_channel_layout(ChannelLayout::STEREO);
        audio.set_time_base(Rational(1, rate));
        audio.set_bit_rate(usize::try_from(bitrate).unwrap_or(128_000));
        let encoder = audio.open()?;
        let mut frame = frame::Audio::new(
            Sample::F32(sample::Type::Planar),
            AAC_FRAME,
            ChannelLayout::STEREO,
        );
        frame.set_rate(AUDIO_RATE);
        Ok(Self {
            encoder,
            pending: [Vec::new(), Vec::new()],
            origin: Duration::ZERO,
            fed: 0,
            frame,
        })
    }

    /// The AudioSpecificConfig to send as the track's CONFIG.
    #[must_use]
    pub fn config(&self) -> Vec<u8> {
        audio_specific_config(AUDIO_RATE, AUDIO_CHANNELS).map_or_else(Vec::new, |c| c.to_vec())
    }

    fn timeline(&self, samples: u64) -> Duration {
        self.origin + Duration::from_micros(samples * 1_000_000 / u64::from(AUDIO_RATE))
    }

    /// Encodes interleaved stereo samples captured at `captured`; returns the
    /// AAC frames it completed.
    ///
    /// # Errors
    ///
    /// Returns FFmpeg's error if encoding fails.
    pub fn encode(
        &mut self,
        samples: &[f32],
        captured: Duration,
    ) -> Result<Vec<Encoded>, ffmpeg::Error> {
        let queued = self.pending[0].len() as u64;
        let expected = self.timeline(self.fed + queued);
        if self.fed + queued == 0 || expected.abs_diff(captured) > AUDIO_DRIFT {
            // First sound, or a gap (an idle output sends nothing): restart the timeline here.
            let behind =
                Duration::from_micros((self.fed + queued) * 1_000_000 / u64::from(AUDIO_RATE));
            self.origin = captured.saturating_sub(behind);
        }
        for pair in samples.chunks_exact(2) {
            self.pending[0].push(pair[0]);
            self.pending[1].push(pair[1]);
        }
        let mut out = Vec::new();
        while self.pending[0].len() >= AAC_FRAME {
            for (channel, pending) in self.pending.iter_mut().enumerate() {
                let plane: &mut [f32] = self.frame.plane_mut(channel);
                plane[..AAC_FRAME].copy_from_slice(&pending[..AAC_FRAME]);
                pending.drain(..AAC_FRAME);
            }
            self.frame.set_pts(i64::try_from(self.fed).ok());
            self.fed += AAC_FRAME as u64;
            self.encoder.send_frame(&self.frame)?;
            let mut packet = ffmpeg::Packet::empty();
            while self.encoder.receive_packet(&mut packet).is_ok() {
                let Some(data) = packet.data() else { continue };
                // AAC's priming delay gives the first packets negative timestamps.
                let samples = packet
                    .pts()
                    .and_then(|p| u64::try_from(p).ok())
                    .unwrap_or(0);
                out.push(Encoded {
                    flags: Flags::KEY,
                    pts_us: u64::try_from(self.timeline(samples).as_micros()).unwrap_or(u64::MAX),
                    data: data.to_vec(),
                });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_specific_config_is_aac_lc_48k_stereo() {
        assert_eq!(audio_specific_config(48_000, 2), Some([0x11, 0x90]));
    }

    #[test]
    fn audio_specific_config_parses_in_kastio_media() {
        let asc = audio_specific_config(AUDIO_RATE, AUDIO_CHANNELS).expect("asc");
        assert!(kastio_media::aac::AudioConfig::parse(&asc).is_ok());
    }

    #[test]
    fn letterbox_fills_a_frame_of_the_same_shape() {
        assert_eq!(letterbox((2560, 1440), (1920, 1080)), (1920, 1080));
    }

    #[test]
    fn letterbox_puts_bars_above_and_below_an_ultrawide_screen() {
        assert_eq!(letterbox((3440, 1440), (1920, 1080)), (1920, 802));
    }

    #[test]
    fn letterbox_pillarboxes_a_tall_screen() {
        assert_eq!(letterbox((1920, 1200), (1920, 1080)), (1728, 1080));
    }

    #[test]
    fn fit_screen_floors_to_sixteen() {
        assert_eq!(fit_screen((1920, 1200), (1920, 1080)), (1728, 1072));
    }

    #[test]
    fn audio_specific_config_rejects_odd_rates() {
        assert_eq!(audio_specific_config(47_000, 2), None);
    }

    fn screen(captured_ms: u64) -> ScreenFrame {
        ScreenFrame {
            width: 64,
            height: 48,
            format: PixelFormat::Bgrx,
            data: vec![0x80; 64 * 48 * 4],
            captured: Duration::from_millis(captured_ms),
        }
    }

    fn settings() -> VideoSettings {
        VideoSettings {
            width: 64,
            height: 48,
            fps: 30,
            bitrate: 500_000,
        }
    }

    /// Needs an H.264 encoder in the local FFmpeg; skipped without one.
    fn encoder() -> Option<VideoEncoder> {
        VideoEncoder::new(settings(), "high").ok()
    }

    #[test]
    fn video_encoder_starts_with_config_then_key() {
        let Some(mut encoder) = encoder() else { return };
        let first = encoder.encode(&screen(1)).expect("encode");
        let flags: Vec<_> = first.iter().map(|e| e.flags).collect();
        assert_eq!(flags, vec![Flags::CONFIG, Flags::KEY]);
    }

    #[test]
    fn video_encoder_keeps_the_capture_time() {
        let Some(mut encoder) = encoder() else { return };
        let first = encoder.encode(&screen(7)).expect("encode");
        assert!(first.iter().all(|e| e.pts_us == 7_000));
    }

    #[test]
    fn video_encoder_makes_a_key_on_request() {
        let Some(mut encoder) = encoder() else { return };
        encoder.encode(&screen(1)).expect("encode");
        encoder.encode(&screen(34)).expect("encode");
        encoder.request_keyframe();
        let next = encoder.encode(&screen(67)).expect("encode");
        assert!(next.iter().any(|e| e.flags == Flags::KEY));
    }

    /// Needs a VAAPI render node that can encode H.264; skipped without one.
    fn vaapi(settings: VideoSettings) -> Option<VideoEncoder> {
        VideoEncoder::first_of(Some("h264_vaapi"), settings, "high").ok()
    }

    #[test]
    fn vaapi_encoder_starts_with_config_then_key_and_keys_on_request() {
        // VAAPI drivers have minimum sizes well above the 64x48 used above.
        let settings = VideoSettings {
            width: 320,
            height: 240,
            ..settings()
        };
        let Some(mut encoder) = vaapi(settings) else {
            return;
        };
        let frame = |ms| ScreenFrame {
            width: 320,
            height: 180,
            format: PixelFormat::Bgrx,
            data: vec![0x80; 320 * 180 * 4],
            captured: Duration::from_millis(ms),
        };
        let first = encoder.encode(&frame(1)).expect("encode");
        let flags: Vec<_> = first.iter().map(|e| e.flags).collect();
        assert_eq!(flags, vec![Flags::CONFIG, Flags::KEY]);
        encoder.encode(&frame(34)).expect("encode");
        encoder.request_keyframe();
        let next = encoder.encode(&frame(67)).expect("encode");
        assert!(next.iter().any(|e| e.flags == Flags::KEY), "{next:?}");
    }

    #[test]
    fn vaapi_encoder_opens_the_baseline_profile() {
        let settings = VideoSettings {
            width: 320,
            height: 240,
            ..settings()
        };
        if vaapi(settings).is_none() {
            return;
        }
        let baseline = VideoEncoder::first_of(Some("h264_vaapi"), settings, "baseline");
        assert!(baseline.is_ok(), "baseline failed where high opened");
    }

    /// A 1080p screen of noise that changes every frame, so every frame costs bits.
    fn noisy_1080p(seed: u32, ms: u64) -> ScreenFrame {
        let mut state = seed.wrapping_mul(2_654_435_761) | 1;
        let data = (0..1920 * 1080 * 4)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes()[0]
            })
            .collect();
        ScreenFrame {
            width: 1920,
            height: 1080,
            format: PixelFormat::Bgrx,
            data,
            captured: Duration::from_millis(ms),
        }
    }

    fn settings_1080p(bitrate: u32) -> VideoSettings {
        VideoSettings {
            width: 1920,
            height: 1080,
            fps: 30,
            bitrate,
        }
    }

    /// Bytes encoded for `frames` noisy frames starting at frame `from`.
    fn encode_noise(encoder: &mut VideoEncoder, from: u32, frames: u32) -> usize {
        (from..from + frames)
            .map(|i| {
                let out = encoder
                    .encode(&noisy_1080p(i, u64::from(i) * 33 + 1))
                    .unwrap_or_else(|e| panic!("frame {i}: {e}"));
                out.iter().map(|e| e.data.len()).sum::<usize>()
            })
            .sum()
    }

    #[test]
    fn vaapi_encoder_keeps_encoding_past_its_surface_pool() {
        let Some(mut encoder) = vaapi(settings_1080p(8_000_000)) else {
            return;
        };
        // Far more frames than the pool holds: surfaces must come back.
        let bytes = encode_noise(&mut encoder, 0, 120);
        assert!(bytes > 0);
    }

    /// Bytes for 30 frames at 20 Mbit/s and for 30 frames after a cut to
    /// 2 Mbit/s (with time to settle in between).
    fn before_and_after_a_cut(mut encoder: VideoEncoder) -> (usize, usize) {
        let high = encode_noise(&mut encoder, 0, 30);
        let started = std::time::Instant::now();
        encoder.set_bitrate(2_000_000);
        eprintln!(
            "{}: set_bitrate took {:?}",
            encoder.name(),
            started.elapsed()
        );
        encode_noise(&mut encoder, 30, 15);
        let low = encode_noise(&mut encoder, 45, 30);
        eprintln!("{}: {high} bytes before, {low} after", encoder.name());
        (high, low)
    }

    #[test]
    fn vaapi_encoder_follows_a_lower_bitrate() {
        let Some(encoder) = vaapi(settings_1080p(20_000_000)) else {
            return;
        };
        let (high, low) = before_and_after_a_cut(encoder);
        assert!(low * 4 < high, "high {high}, low {low}");
    }

    #[test]
    fn libx264_follows_a_lower_bitrate() {
        let Ok(encoder) =
            VideoEncoder::first_of(Some("libx264"), settings_1080p(20_000_000), "high")
        else {
            return;
        };
        let (high, low) = before_and_after_a_cut(encoder);
        assert!(low * 4 < high, "high {high}, low {low}");
    }

    /// Needs a Mac; skipped elsewhere.
    fn videotoolbox(settings: VideoSettings) -> Option<VideoEncoder> {
        VideoEncoder::first_of(Some("h264_videotoolbox"), settings, "high").ok()
    }

    #[test]
    fn videotoolbox_encoder_starts_with_config_then_key_and_keys_on_request() {
        let Some(mut encoder) = videotoolbox(settings_1080p(8_000_000)) else {
            return;
        };
        let first = encoder.encode(&noisy_1080p(0, 1)).expect("encode");
        let flags: Vec<_> = first.iter().map(|e| e.flags).collect();
        assert_eq!(flags, vec![Flags::CONFIG, Flags::KEY]);
        encoder.encode(&noisy_1080p(1, 34)).expect("encode");
        encoder.request_keyframe();
        let next = encoder.encode(&noisy_1080p(2, 67)).expect("encode");
        assert!(next.iter().any(|e| e.flags == Flags::KEY), "{next:?}");
    }

    #[test]
    fn videotoolbox_encoder_opens_the_baseline_profile() {
        if videotoolbox(settings_1080p(8_000_000)).is_none() {
            return;
        }
        let baseline = VideoEncoder::first_of(
            Some("h264_videotoolbox"),
            settings_1080p(8_000_000),
            "baseline",
        );
        assert!(baseline.is_ok(), "baseline failed where high opened");
    }

    #[test]
    fn videotoolbox_encoder_follows_a_lower_bitrate() {
        let Some(encoder) = videotoolbox(settings_1080p(20_000_000)) else {
            return;
        };
        let (high, low) = before_and_after_a_cut(encoder);
        assert!(low * 4 < high, "high {high}, low {low}");
    }

    #[test]
    fn worth_reopening_takes_a_cut_at_once() {
        assert!(worth_reopening(10_000_000, 7_000_000));
    }

    #[test]
    fn worth_reopening_waits_out_a_single_raise() {
        assert!(!worth_reopening(10_000_000, 10_500_000));
    }

    #[test]
    fn worth_reopening_takes_raises_once_they_add_up() {
        assert!(worth_reopening(10_000_000, 12_155_063));
    }

    #[test]
    fn place_centred_puts_nv12_chroma_at_the_full_byte_offset() {
        let mut outer = frame::Video::new(Pixel::NV12, 8, 4);
        fill_black(&mut outer);
        let mut inner = frame::Video::new(Pixel::NV12, 4, 2);
        inner.data_mut(0).fill(200);
        inner.data_mut(1).fill(60);
        place_centred(&inner, &mut outer);
        // x 2, y 0 (rounded down to even): the first chroma row, bytes 2..6,
        // two U,V pairs for the inner picture's four pixels.
        let row = &outer.data(1)[..8];
        assert_eq!(row, &[128, 128, 60, 60, 60, 60, 128, 128]);
    }

    #[test]
    fn audio_encoder_follows_the_capture_clock() {
        let mut encoder = AudioEncoder::new(128_000).expect("aac");
        let silence = vec![0.0f32; 4800 * 2];
        let mut out = Vec::new();
        for i in 0..10u64 {
            out.extend(
                encoder
                    .encode(&silence, Duration::from_millis(1_000 + i * 100))
                    .expect("encode"),
            );
        }
        let last = out.last().expect("aac frames").pts_us;
        // About one second of sound fed from t = 1 s; the encoder holds a few frames back.
        assert!((1_850_000..=2_000_000).contains(&last), "last pts {last}");
    }
}
