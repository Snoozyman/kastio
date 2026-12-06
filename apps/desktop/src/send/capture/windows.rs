// SPDX-License-Identifier: GPL-3.0-or-later

//! Screen and sound capture on Windows.
//!
//! The picture comes from FFmpeg: the `ddagrab` filter (Desktop Duplication,
//! Direct3D 11 textures, copied to memory as BGRA by `hwdownload` in the same
//! filter graph), or the `gdigrab` device (GDI screen copies, decoded from
//! BMP) where Desktop Duplication is missing: remote desktop sessions, some
//! hybrid-GPU laptops, and Wine. The sound is a copy of the default output,
//! through cpal's WASAPI loopback (an input stream on an output device).
//!
//! Both run on threads of their own and drop into bounded channels with
//! `try_send`, as on Linux and macOS.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, SyncSender, TrySendError, channel, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ffmpeg::format::Pixel;
use ffmpeg::{codec, decoder, filter, format, frame};
use ffmpeg_next as ffmpeg;

use super::{
    AUDIO_CHANNELS, AUDIO_RATE, AudioChunk, Capture, CaptureError, PixelFormat, Screen,
    ScreenFrame, Sound, SoundSetup,
};

/// Pictures waiting for the encoder; more only adds latency.
const VIDEO_QUEUE: usize = 2;
/// Sound chunks waiting for the encoder.
const AUDIO_QUEUE: usize = 64;
/// How long to wait before opening the screen again after it was lost (a
/// UAC prompt or the lock screen takes Desktop Duplication away).
const REOPEN_DELAY: Duration = Duration::from_millis(500);

/// Where the pictures come from.
enum Grabber {
    /// Desktop Duplication through the `ddagrab` filter.
    Duplication(filter::Graph),
    /// GDI screen copies through the `gdigrab` device.
    Gdi {
        input: format::context::Input,
        stream: usize,
        decoder: decoder::Video,
    },
}

impl Grabber {
    /// Desktop Duplication, else GDI.
    fn open(fps: u32) -> Result<Self, String> {
        match duplication(fps) {
            Ok(graph) => {
                log::info!("cast: capturing the screen with Desktop Duplication");
                Ok(Self::Duplication(graph))
            }
            Err(e) => {
                log::info!("cast: no Desktop Duplication ({e}); capturing with GDI");
                gdi(fps).map_err(|g| format!("Desktop Duplication: {e}; GDI: {g}"))
            }
        }
    }

    /// The next picture, in memory; blocks until the source has one.
    fn next(&mut self, picture: &mut frame::Video) -> Result<(), ffmpeg::Error> {
        match self {
            Self::Duplication(graph) => graph
                .get("out")
                .ok_or(ffmpeg::Error::Bug)?
                .sink()
                .frame(picture),
            Self::Gdi {
                input,
                stream,
                decoder,
            } => loop {
                if decoder.receive_frame(picture).is_ok() {
                    return Ok(());
                }
                let mut packet = ffmpeg::Packet::empty();
                packet.read(input)?;
                if packet.stream() == *stream {
                    decoder.send_packet(&packet)?;
                }
            },
        }
    }
}

/// The main display through `ddagrab` at `fps`, as BGRA in memory.
fn duplication(fps: u32) -> Result<filter::Graph, ffmpeg::Error> {
    let mut graph = filter::Graph::new();
    let sink = filter::find("buffersink").ok_or(ffmpeg::Error::FilterNotFound)?;
    graph.add(&sink, "out", "")?;
    graph.input("out", 0)?.parse(&format!(
        "ddagrab=output_idx=0:framerate={fps},hwdownload,format=bgra"
    ))?;
    // Opening the duplication happens here, so a desktop without it fails now.
    graph.validate()?;
    Ok(graph)
}

/// The whole desktop through `gdigrab` at `fps`.
fn gdi(fps: u32) -> Result<Grabber, ffmpeg::Error> {
    ffmpeg::device::register_all();
    let device = ffmpeg::device::input::video()
        .find(|f| f.name() == "gdigrab")
        .ok_or(ffmpeg::Error::DemuxerNotFound)?;
    let mut options = ffmpeg::Dictionary::new();
    options.set("framerate", &fps.to_string());
    options.set("draw_mouse", "1");
    let format::context::Context::Input(input) = format::open_with("desktop", &device, options)?
    else {
        return Err(ffmpeg::Error::Bug);
    };
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or(ffmpeg::Error::StreamNotFound)?;
    let index = stream.index();
    let decoder = codec::Context::from_parameters(stream.parameters())?
        .decoder()
        .video()?;
    Ok(Grabber::Gdi {
        input,
        stream: index,
        decoder,
    })
}

/// A picture's byte layout, if the encoder takes it.
fn pixel_format(format: Pixel) -> Option<PixelFormat> {
    match format {
        Pixel::BGRA => Some(PixelFormat::Bgra),
        Pixel::BGRZ => Some(PixelFormat::Bgrx),
        _ => None,
    }
}

/// Copies `height` rows of `row` bytes, `stride` bytes apart, into one
/// packed buffer. `None` if `data` is too short for them.
fn pack_rows(data: &[u8], stride: usize, row: usize, height: usize) -> Option<Vec<u8>> {
    if stride == row {
        return data.get(..row * height).map(<[u8]>::to_vec);
    }
    let mut out = Vec::with_capacity(row * height);
    for y in 0..height {
        out.extend_from_slice(data.get(y * stride..y * stride + row)?);
    }
    Some(out)
}

struct VideoChannels {
    frames: SyncSender<ScreenFrame>,
    size: Sender<(u32, u32)>,
}

/// Captures until `stop` is set or the encoder goes away.
fn video_loop(mut grabber: Grabber, fps: u32, channels: &VideoChannels, stop: &AtomicBool) {
    let mut picture = frame::Video::empty();
    let mut size = None;
    let mut warned = false;
    while !stop.load(Ordering::Relaxed) {
        if let Err(e) = grabber.next(&mut picture) {
            log::warn!("cast: lost the screen: {e}; opening it again");
            std::thread::sleep(REOPEN_DELAY);
            match Grabber::open(fps) {
                Ok(g) => grabber = g,
                Err(e) => log::warn!("cast: cannot open the screen: {e}"),
            }
            continue;
        }
        let captured = kastio_transport::now();
        let Some(format) = pixel_format(picture.format()) else {
            if !warned {
                log::warn!("cast: unexpected picture format {:?}", picture.format());
                warned = true;
            }
            continue;
        };
        let (width, height) = (picture.width(), picture.height());
        let Some(data) = pack_rows(
            picture.data(0),
            picture.stride(0),
            width as usize * 4,
            height as usize,
        ) else {
            continue;
        };
        if size != Some((width, height)) {
            size = Some((width, height));
            let _ = channels.size.send((width, height));
        }
        let frame = ScreenFrame {
            width,
            height,
            format,
            data,
            captured,
        };
        if let Err(TrySendError::Disconnected(_)) = channels.frames.try_send(frame) {
            break;
        }
    }
}

/// Turns the device's samples into 48 kHz stereo: the first two channels
/// (or a mono one twice), resampled linearly when the device runs at
/// another rate.
struct Converter {
    channels: usize,
    /// Input frames per output frame.
    step: f64,
    /// Where the next output frame falls, in input frames from `last`.
    position: f64,
    /// The input frame before the current chunk.
    last: [f32; 2],
}

impl Converter {
    fn new(channels: u16, rate: u32) -> Self {
        Self {
            channels: usize::from(channels.max(1)),
            step: f64::from(rate) / f64::from(AUDIO_RATE),
            position: 1.0,
            last: [0.0; 2],
        }
    }

    /// Converts one chunk of interleaved samples.
    fn convert(&mut self, input: &[f32]) -> Vec<f32> {
        let stereo: Vec<[f32; 2]> = input
            .chunks_exact(self.channels)
            .map(|f| [f[0], *f.get(1).unwrap_or(&f[0])])
            .collect();
        if (self.step - 1.0).abs() < f64::EPSILON {
            return stereo.iter().flatten().copied().collect();
        }
        let mut out = Vec::with_capacity(
            (stereo.len() as f64 / self.step) as usize * AUDIO_CHANNELS as usize + 2,
        );
        // Input frame i of this chunk sits at position i + 1; `last` at 0.
        let at = |i: usize| if i == 0 { self.last } else { stereo[i - 1] };
        while self.position <= stereo.len() as f64 {
            let i = self.position.floor() as usize;
            let t = (self.position - i as f64) as f32;
            let (a, b) = (at(i), if t > 0.0 { at(i + 1) } else { at(i) });
            out.push(a[0] + (b[0] - a[0]) * t);
            out.push(a[1] + (b[1] - a[1]) * t);
            self.position += self.step;
        }
        if let Some(end) = stereo.last() {
            self.last = *end;
            self.position -= stereo.len() as f64;
        }
        out
    }
}

/// A loopback copy of the default output.
fn loopback(audio: SyncSender<AudioChunk>) -> Result<cpal::Stream, String> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("no default output device")?;
    let config = device
        .default_output_config()
        .map_err(|e| format!("no output format: {e}"))?;
    if config.sample_format() != cpal::SampleFormat::F32 {
        return Err(format!(
            "the output uses {:?} samples, not 32-bit float",
            config.sample_format()
        ));
    }
    let stream_config = config.config();
    let mut converter = Converter::new(stream_config.channels, stream_config.sample_rate);
    let stream = device
        .build_input_stream(
            stream_config,
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                let captured = kastio_transport::now();
                let samples = converter.convert(data);
                let frames = samples.len() as u64 / u64::from(AUDIO_CHANNELS);
                let span = Duration::from_micros(frames * 1_000_000 / u64::from(AUDIO_RATE));
                let _ = audio.try_send(AudioChunk {
                    samples,
                    captured: captured.saturating_sub(span),
                });
            },
            |e| log::warn!("cast: sound capture: {e}"),
            None,
        )
        .map_err(|e| format!("cannot capture the output: {e}"))?;
    stream
        .play()
        .map_err(|e| format!("cannot start sound capture: {e}"))?;
    Ok(stream)
}

/// The capture thread and the sound stream behind a [`Capture`].
struct Running {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Held to keep capturing; cpal's WASAPI stream is `Send`.
    _sound: Option<cpal::Stream>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // The grabber returns at the next picture, within one frame time.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Captures the main display at up to `fps` and, unless the sound is off,
/// a copy of the default output.
pub async fn start(
    _restore_token: Option<&str>,
    screen: Screen,
    sound: SoundSetup,
    _device: &str,
    _bounds: (u32, u32),
    fps: u32,
    _extend_size: Option<(u32, u32)>,
) -> Result<Capture, CaptureError> {
    // Adding a display needs an Indirect Display Driver.
    if screen == Screen::Extend {
        return Err(CaptureError::NoExtend);
    }
    if sound.sound == Sound::Output {
        log::info!(
            "cast: Windows has no Kastio output device; the TV gets a copy of the PC's sound"
        );
    }
    ffmpeg::init().map_err(|e| CaptureError::Grab(e.to_string()))?;
    let grabber = Grabber::open(fps).map_err(CaptureError::Grab)?;
    let (frames, video) = sync_channel(VIDEO_QUEUE);
    let (size, negotiated) = channel();
    let (audio_tx, audio) = sync_channel(AUDIO_QUEUE);
    let sound_stream = if sound.sound == Sound::Off {
        drop(audio_tx);
        None
    } else {
        match loopback(audio_tx) {
            Ok(stream) => Some(stream),
            Err(e) => {
                log::warn!("cast: casting without sound: {e}");
                None
            }
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = Arc::clone(&stop);
        let channels = VideoChannels { frames, size };
        std::thread::Builder::new()
            .name("kastio-capture".into())
            .spawn(move || video_loop(grabber, fps, &channels, &stop))
            .map_err(|e| CaptureError::Grab(e.to_string()))?
    };
    Ok(Capture {
        _running: Box::new(Running {
            stop,
            thread: Some(thread),
            _sound: sound_stream,
        }),
        video: Some(video),
        audio: Some(audio),
        reported_size: None,
        negotiated,
        restore_token: None,
        area: None,
        close: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_rows_should_drop_row_padding() {
        let data = [1, 2, 0, 3, 4, 0];
        assert_eq!(pack_rows(&data, 3, 2, 2), Some(vec![1, 2, 3, 4]));
    }

    #[test]
    fn pack_rows_should_refuse_short_data() {
        assert_eq!(pack_rows(&[1, 2, 0, 3], 3, 2, 2), None);
    }

    #[test]
    fn converter_should_keep_the_first_two_of_six_channels() {
        let mut c = Converter::new(6, AUDIO_RATE);
        let out = c.convert(&[1.0, 2.0, 9.0, 9.0, 9.0, 9.0, 3.0, 4.0, 9.0, 9.0, 9.0, 9.0]);
        assert_eq!(out, vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn converter_should_copy_mono_to_both_channels() {
        let mut c = Converter::new(1, AUDIO_RATE);
        assert_eq!(c.convert(&[0.5, -0.5]), vec![0.5, 0.5, -0.5, -0.5]);
    }

    #[test]
    fn converter_should_make_48_khz_from_96_khz() {
        let mut c = Converter::new(2, 96_000);
        let input: Vec<f32> = (0..96).flat_map(|i| [i as f32, -(i as f32)]).collect();
        let out = c.convert(&input);
        // Every other input frame, starting with the first.
        assert_eq!(out.len(), 96);
        assert_eq!(&out[..4], &[0.0, 0.0, 2.0, -2.0]);
    }

    #[test]
    fn converter_should_keep_its_place_across_chunks() {
        let mut whole = Converter::new(2, 44_100);
        let mut split = Converter::new(2, 44_100);
        let input: Vec<f32> = (0..882).map(|i| (i as f32).sin()).collect();
        let at_once = whole.convert(&input);
        let mut in_parts = split.convert(&input[..440]);
        in_parts.extend(split.convert(&input[440..]));
        assert_eq!(at_once.len(), in_parts.len());
        assert!(
            at_once
                .iter()
                .zip(&in_parts)
                .all(|(a, b)| (a - b).abs() < 1e-4)
        );
    }
}
