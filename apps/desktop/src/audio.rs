// SPDX-License-Identifier: GPL-3.0-or-later

//! The sound: AAC decoded with FFmpeg (each raw frame gets an ADTS header,
//! so the decoder needs no extradata) and played with cpal. The output's
//! callback publishes which source timestamp is being heard; that is the
//! clock the pictures follow.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ffmpeg::format::Sample;
use ffmpeg::format::sample::Type as SampleType;
use ffmpeg_next as ffmpeg;

use crate::sync::{self, ClockSample, SharedClock};

/// The rate the phone sends and the output runs at.
pub const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
/// Frames per output callback we ask for: 10 ms.
const OUTPUT_CHUNK: u32 = 480;

pub struct AudioDecoder {
    decoder: ffmpeg::decoder::Audio,
    frame: ffmpeg::frame::Audio,
    asc: Vec<u8>,
    warned: bool,
}

impl AudioDecoder {
    /// An AAC decoder for the stream described by the AudioSpecificConfig `asc`.
    ///
    /// # Errors
    ///
    /// Returns a message if FFmpeg has no AAC decoder or cannot open it.
    pub fn new(asc: &[u8]) -> Result<Self, String> {
        ffmpeg::init().map_err(|e| e.to_string())?;
        let codec =
            ffmpeg::decoder::find(ffmpeg::codec::Id::AAC).ok_or("FFmpeg has no AAC decoder")?;
        let decoder = ffmpeg::codec::Context::new_with_codec(codec)
            .decoder()
            .audio()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            decoder,
            frame: ffmpeg::frame::Audio::empty(),
            asc: asc.to_vec(),
            warned: false,
        })
    }

    /// Decodes one raw AAC frame into interleaved stereo samples, each chunk
    /// with the source timestamp of its first sample.
    pub fn decode(&mut self, raw: &[u8], pts_us: u64) -> Vec<(u64, Vec<f32>)> {
        let header = match kastio_media::adts::header(&self.asc, raw.len()) {
            Ok(h) => h,
            Err(e) => {
                log::warn!("audio: cannot frame AAC: {e}");
                return Vec::new();
            }
        };
        let mut packet = ffmpeg::Packet::new(header.len() + raw.len());
        if let Some(data) = packet.data_mut() {
            data[..header.len()].copy_from_slice(&header);
            data[header.len()..].copy_from_slice(raw);
        }
        packet.set_pts(i64::try_from(pts_us).ok());
        if let Err(e) = self.decoder.send_packet(&packet) {
            log::warn!("audio: decoder refused a packet: {e}");
            return Vec::new();
        }
        let mut out = Vec::new();
        while self.decoder.receive_frame(&mut self.frame).is_ok() {
            let pts = self
                .frame
                .pts()
                .and_then(|p| u64::try_from(p).ok())
                .unwrap_or(pts_us);
            if let Some(samples) = self.interleave() {
                out.push((pts, samples));
            }
        }
        out
    }

    /// FFmpeg's AAC decoder gives planar float; the output wants interleaved stereo.
    fn interleave(&mut self) -> Option<Vec<f32>> {
        let f = &self.frame;
        if f.format() != Sample::F32(SampleType::Planar) || f.rate() != RATE {
            if !self.warned {
                log::warn!(
                    "audio: unsupported decoded format {:?} at {} Hz",
                    f.format(),
                    f.rate()
                );
                self.warned = true;
            }
            return None;
        }
        let left = f.plane::<f32>(0);
        let right = if f.channels() > 1 {
            f.plane::<f32>(1)
        } else {
            left
        };
        let n = f.samples().min(left.len()).min(right.len());
        let mut out = Vec::with_capacity(n * CHANNELS);
        for i in 0..n {
            out.push(left[i]);
            out.push(right[i]);
        }
        Some(out)
    }
}

struct Chunk {
    pts_us: u64,
    samples: Vec<f32>,
    /// Next sample to play, counted in samples (not frames).
    pos: usize,
}

impl Chunk {
    fn frames_left(&self) -> u64 {
        ((self.samples.len() - self.pos) / CHANNELS) as u64
    }

    fn pts_at_pos(&self) -> u64 {
        self.pts_us + (self.pos / CHANNELS) as u64 * 1_000_000 / u64::from(RATE)
    }
}

struct Queue {
    chunks: VecDeque<Chunk>,
    /// Frames (per channel) waiting to be played.
    frames: u64,
    playing: bool,
    /// Time from the callback to the speaker, as the device reports it.
    output_latency: Duration,
    buffer: sync::Buffer,
    stats: AudioStats,
    /// Underruns since the output opened.
    total_underruns: u64,
}

/// Counters for the periodic log line: what makes sound crackle.
#[derive(Default)]
struct AudioStats {
    underruns: u32,
    dropped_frames: u64,
    callbacks: u32,
    largest_callback: usize,
    since: Option<Instant>,
}

impl Queue {
    fn new() -> Self {
        Self {
            chunks: VecDeque::new(),
            frames: 0,
            playing: false,
            output_latency: Duration::ZERO,
            buffer: sync::Buffer::new(Instant::now()),
            stats: AudioStats::default(),
            total_underruns: 0,
        }
    }

    fn queued_ms(&self) -> u64 {
        self.frames * 1000 / u64::from(RATE)
    }

    /// Drops `frames` from the front, for drift catch-up.
    fn drop_front(&mut self, mut frames: u64) {
        while frames > 0 {
            let Some(front) = self.chunks.front_mut() else {
                break;
            };
            let take = frames.min(front.frames_left());
            front.pos += usize::try_from(take).unwrap_or(0) * CHANNELS;
            self.frames -= take;
            frames -= take;
            if front.frames_left() == 0 {
                self.chunks.pop_front();
            }
        }
    }
}

/// The open output device and the queue it plays from.
pub struct AudioOutput {
    _stream: cpal::Stream,
    queue: Arc<Mutex<Queue>>,
}

impl AudioOutput {
    /// Opens the default output at 48 kHz stereo; its callback keeps `clock`.
    ///
    /// # Errors
    ///
    /// Returns a message if there is no output device or it refuses the format.
    pub fn open(clock: SharedClock) -> Result<Self, String> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("no audio output device")?;
        let queue = Arc::new(Mutex::new(Queue::new()));
        let build = |buffer_size| {
            let shared = Arc::clone(&queue);
            let clock = Arc::clone(&clock);
            device.build_output_stream::<f32, _, _>(
                cpal::StreamConfig {
                    channels: 2,
                    sample_rate: RATE,
                    buffer_size,
                },
                move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                    fill(&shared, &clock, data, info)
                },
                |e| log::warn!("audio: {e}"),
                None,
            )
        };
        // 10 ms chunks keep the device's own buffer small; not every device
        // takes a fixed size.
        let stream = build(cpal::BufferSize::Fixed(OUTPUT_CHUNK))
            .or_else(|_| build(cpal::BufferSize::Default))
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self {
            _stream: stream,
            queue,
        })
    }

    /// Queues decoded samples.
    pub fn push(&self, pts_us: u64, samples: Vec<f32>) {
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.frames += (samples.len() / CHANNELS) as u64;
        q.chunks.push_back(Chunk {
            pts_us,
            samples,
            pos: 0,
        });
    }

    /// Underruns since the output opened.
    #[must_use]
    pub fn underruns(&self) -> u64 {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .total_underruns
    }

    /// The output device's own delay, as it reports it (Bluetooth adds a lot).
    #[must_use]
    pub fn device_latency(&self) -> Duration {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .output_latency
    }

    /// Audio queued ahead of the speaker, including the device's own delay.
    #[must_use]
    pub fn queued(&self) -> Duration {
        let q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        Duration::from_millis(q.queued_ms()) + q.output_latency
    }
}

/// The output callback: plays queued samples and publishes the clock.
fn fill(
    queue: &Mutex<Queue>,
    clock: &SharedClock,
    data: &mut [f32],
    info: &cpal::OutputCallbackInfo,
) {
    let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
    let stamp = info.timestamp();
    q.output_latency = stamp.playback.duration_since(stamp.callback);
    q.stats.callbacks += 1;
    q.stats.largest_callback = q.stats.largest_callback.max(data.len() / CHANNELS);
    let since = *q.stats.since.get_or_insert_with(Instant::now);
    if since.elapsed() >= Duration::from_secs(5) {
        log::debug!(
            "audio: {} callbacks of up to {} frames, {} underruns, {} ms dropped, {} ms queued, target {} ms, output latency {} ms",
            q.stats.callbacks,
            q.stats.largest_callback,
            q.stats.underruns,
            q.stats.dropped_frames * 1000 / u64::from(RATE),
            q.queued_ms(),
            q.buffer.target_ms(),
            q.output_latency.as_millis()
        );
        q.stats = AudioStats::default();
    }
    let now = Instant::now();
    let target = u64::from(RATE) * q.buffer.target_ms() / 1000;
    if !q.playing && q.frames >= target {
        q.playing = true;
    }
    if !q.playing {
        data.fill(0.0);
        return;
    }
    let first_pts = q.chunks.front().map(Chunk::pts_at_pos);
    let mut written = 0;
    while written < data.len() {
        let Some(front) = q.chunks.front_mut() else {
            break;
        };
        let n = (data.len() - written).min(front.samples.len() - front.pos);
        data[written..written + n].copy_from_slice(&front.samples[front.pos..front.pos + n]);
        front.pos += n;
        written += n;
        if front.pos == front.samples.len() {
            q.chunks.pop_front();
        }
    }
    q.frames -= (written / CHANNELS) as u64;
    if written < data.len() {
        // Ran dry: play silence and buffer up to the target again.
        data[written..].fill(0.0);
        q.playing = false;
        q.stats.underruns += 1;
        q.total_underruns += 1;
        q.buffer.underrun(now);
    } else {
        // Judged on what is left after each callback: the buffer's low point.
        let queued = q.queued_ms();
        let drop_ms = q.buffer.observe(queued, now);
        if drop_ms > 0 {
            let frames = drop_ms * u64::from(RATE) / 1000;
            q.drop_front(frames);
            q.stats.dropped_frames += frames;
        }
    }
    if let Some(pts) = first_pts {
        let latency_us = u64::try_from(q.output_latency.as_micros()).unwrap_or(0);
        sync::write(
            clock,
            Some(ClockSample {
                pts_us: pts.saturating_sub(latency_us),
                at: Instant::now(),
            }),
        );
    }
}
