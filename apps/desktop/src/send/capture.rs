// SPDX-License-Identifier: GPL-3.0-or-later

//! Screen and sound capture. Everything the sender needs from an OS is the two
//! receivers in [`Capture`]; Linux fills them from the ScreenCast desktop
//! portal and PipeWire, and later platforms only replace [`start`].
//!
//! Frames are timestamped on [`kastio_transport::now`] when PipeWire hands
//! them over, so they share the clock the session sends on. Both channels are
//! bounded and dropped into with `try_send`: a slow encoder loses frames, it
//! never stalls capture.

use std::os::fd::OwnedFd;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use ashpd::desktop::PersistMode;
use ashpd::desktop::screencast::{CursorMode, Screencast, SourceType};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::VideoFormat;
use spa::pod::Pod;

/// The sound format the sender encodes: 48 kHz stereo, as the spec's MVP profile requires.
pub const AUDIO_RATE: u32 = 48_000;
/// Channels captured and encoded.
pub const AUDIO_CHANNELS: u32 = 2;
/// Video frames waiting for the encoder; more are dropped.
const VIDEO_QUEUE: usize = 2;
/// Sound chunks waiting for the encoder (about 10 ms each); more are dropped.
const AUDIO_QUEUE: usize = 64;

/// How a captured picture's bytes are laid out; 4 bytes per pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// B, G, R, unused.
    Bgrx,
    /// B, G, R, alpha.
    Bgra,
    /// R, G, B, unused.
    Rgbx,
    /// R, G, B, alpha.
    Rgba,
}

impl PixelFormat {
    fn from_spa(format: VideoFormat) -> Option<Self> {
        match format {
            VideoFormat::BGRx => Some(Self::Bgrx),
            VideoFormat::BGRA => Some(Self::Bgra),
            VideoFormat::RGBx => Some(Self::Rgbx),
            VideoFormat::RGBA => Some(Self::Rgba),
            _ => None,
        }
    }
}

/// One captured picture, rows packed with no padding.
#[derive(Debug, Clone)]
pub struct ScreenFrame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Byte layout.
    pub format: PixelFormat,
    /// `width * height * 4` bytes.
    pub data: Vec<u8>,
    /// When it was captured, on the session clock.
    pub captured: Duration,
}

/// Interleaved stereo samples at [`AUDIO_RATE`].
#[derive(Debug, Clone)]
pub struct AudioChunk {
    /// `frames * AUDIO_CHANNELS` samples.
    pub samples: Vec<f32>,
    /// When the first sample was captured, on the session clock.
    pub captured: Duration,
}

/// What went wrong while starting capture.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    /// The portal failed, or the user cancelled its dialog.
    #[error("screen sharing portal: {0}")]
    Portal(#[from] ashpd::Error),
    /// The portal returned no stream.
    #[error("the portal shared no screen")]
    NoStream,
    /// PipeWire could not be set up.
    #[error("pipewire: {0}")]
    PipeWire(String),
}

/// A running capture. Dropping it stops capture.
pub struct Capture {
    video: Option<Receiver<ScreenFrame>>,
    audio: Option<Receiver<AudioChunk>>,
    /// The size the portal reports for the shared screen, if it does; with
    /// display scaling it may be the logical size, so PipeWire's is preferred.
    portal_size: Option<(u32, u32)>,
    /// Each picture size PipeWire negotiates.
    negotiated: Receiver<(u32, u32)>,
    /// A token that shares the same screen next time without the dialog.
    pub restore_token: Option<String>,
    stop: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
    // Keeps the portal session open for as long as capture runs.
    _session: Box<dyn std::any::Any + Send>,
}

impl Capture {
    /// Pictures as they arrive; the portal sends one when the screen changes.
    /// Handed out once.
    pub fn take_video(&mut self) -> Option<Receiver<ScreenFrame>> {
        self.video.take()
    }

    /// Sound from the default output. Handed out once.
    pub fn take_audio(&mut self) -> Option<Receiver<AudioChunk>> {
        self.audio.take()
    }

    /// The real size of the shared screen in pixels: the first size PipeWire
    /// negotiates, waiting up to `wait` for it, else what the portal said.
    pub fn screen_size(&self, wait: Duration) -> Option<(u32, u32)> {
        self.negotiated.recv_timeout(wait).ok().or(self.portal_size)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // The loop may already have stopped; then nothing is listening.
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Asks the portal for a screen (silently when `restore_token` is still
/// valid) and starts capturing it and the default output's sound.
pub async fn start(restore_token: Option<&str>) -> Result<Capture, CaptureError> {
    let proxy = Screencast::new().await?;
    let session = proxy.create_session().await?;
    proxy
        .select_sources(
            &session,
            CursorMode::Embedded,
            SourceType::Monitor.into(),
            false,
            restore_token,
            PersistMode::ExplicitlyRevoked,
        )
        .await?;
    let streams = proxy.start(&session, None).await?.response()?;
    let stream = streams.streams().first().ok_or(CaptureError::NoStream)?;
    let node = stream.pipe_wire_node_id();
    let size = stream
        .size()
        .and_then(|(w, h)| Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?)));
    let restore_token = streams.restore_token().map(str::to_owned);
    let fd = proxy.open_pipe_wire_remote(&session).await?;

    let (video_tx, video) = sync_channel(VIDEO_QUEUE);
    let (size_tx, negotiated) = std::sync::mpsc::channel();
    let (audio_tx, audio) = sync_channel(AUDIO_QUEUE);
    let (stop, stop_rx) = pw::channel::channel();
    let (started_tx, started) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("kastio-capture".into())
        .spawn(move || {
            let result = run_loop(fd, node, video_tx, audio_tx, &size_tx, stop_rx, &started_tx);
            if let Err(e) = result {
                // The receiver only waits for the first message.
                let _ = started_tx.send(Err(e));
            }
        })
        .map_err(|e| CaptureError::PipeWire(e.to_string()))?;
    match started.recv() {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(CaptureError::PipeWire(e)),
        Err(_) => return Err(CaptureError::PipeWire("capture thread ended".into())),
    }
    Ok(Capture {
        video: Some(video),
        audio: Some(audio),
        portal_size: size,
        negotiated,
        restore_token,
        stop,
        thread: Some(thread),
        _session: Box::new((proxy, session)),
    })
}

fn serialize(object: spa::pod::Object) -> Result<Vec<u8>, String> {
    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(object),
    )
    .map(|(cursor, _)| cursor.into_inner())
    .map_err(|e| format!("cannot build a format: {e:?}"))
}

/// The video formats this sender converts from.
fn video_format_pod() -> Result<Vec<u8>, String> {
    serialize(spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle {
                width: 1920,
                height: 1080
            },
            spa::utils::Rectangle {
                width: 1,
                height: 1
            },
            spa::utils::Rectangle {
                width: 8192,
                height: 8192
            }
        ),
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 30, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction { num: 60, denom: 1 }
        ),
    ))
}

fn audio_format_pod() -> Result<Vec<u8>, String> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(AUDIO_RATE);
    info.set_channels(AUDIO_CHANNELS);
    let mut position = [0; spa::sys::SPA_AUDIO_MAX_CHANNELS as usize];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    serialize(spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    })
}

#[derive(Default)]
struct VideoState {
    size: (u32, u32),
    format: Option<PixelFormat>,
}

/// Copies one PipeWire picture out into packed rows.
fn copy_frame(data: &mut spa::buffer::Data, state: &VideoState) -> Option<(Vec<u8>, PixelFormat)> {
    let format = state.format?;
    let (width, height) = state.size;
    let row = usize::try_from(width).ok()? * 4;
    let rows = usize::try_from(height).ok()?;
    let chunk = data.chunk();
    let offset = usize::try_from(chunk.offset()).ok()?;
    let stride = usize::try_from(chunk.stride())
        .ok()
        .filter(|&s| s >= row)
        .unwrap_or(row);
    let bytes = data.data()?;
    let bytes = bytes.get(offset..)?;
    if bytes.len() < stride * (rows - 1) + row {
        return None;
    }
    let mut packed = Vec::with_capacity(row * rows);
    for y in 0..rows {
        packed.extend_from_slice(&bytes[y * stride..y * stride + row]);
    }
    Some((packed, format))
}

fn run_loop(
    fd: OwnedFd,
    node: u32,
    video_tx: SyncSender<ScreenFrame>,
    audio_tx: SyncSender<AudioChunk>,
    size_tx: &std::sync::mpsc::Sender<(u32, u32)>,
    stop: pw::channel::Receiver<()>,
    started: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    let text = |e: pw::Error| e.to_string();
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(text)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(text)?;
    let screen_core = context.connect_fd_rc(fd, None).map_err(text)?;
    let sound_core = context.connect_rc(None).map_err(text)?;

    let quit = mainloop.clone();
    let _stop = stop.attach(mainloop.loop_(), move |()| quit.quit());

    let screen = pw::stream::StreamBox::new(
        &screen_core,
        "kastio-screen",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(text)?;
    let size_tx = size_tx.clone();
    let _screen_listener = screen
        .add_local_listener_with_user_data(VideoState::default())
        .param_changed(move |_, state, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let mut info = spa::param::video::VideoInfoRaw::default();
            if info.parse(param).is_err() {
                return;
            }
            state.size = (info.size().width, info.size().height);
            // Nobody listens once the cast has its size; that is fine.
            let _ = size_tx.send(state.size);
            state.format = PixelFormat::from_spa(info.format());
            eprintln!(
                "capture: screen is {}x{} {:?}",
                state.size.0,
                state.size.1,
                info.format()
            );
        })
        .process(move |stream, state| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let captured = kastio_transport::now();
            let Some(data) = buffer.datas_mut().first_mut() else {
                return;
            };
            // Damage-only buffers carry no picture.
            if data.chunk().size() == 0 {
                return;
            }
            let Some((data, format)) = copy_frame(data, state) else {
                return;
            };
            let frame = ScreenFrame {
                width: state.size.0,
                height: state.size.1,
                format,
                data,
                captured,
            };
            if let Err(TrySendError::Disconnected(_)) = video_tx.try_send(frame) {
                // The sender is gone; the loop ends with Capture's drop.
            }
        })
        .register()
        .map_err(text)?;
    let video_pod = video_format_pod()?;
    let mut video_params = [Pod::from_bytes(&video_pod).ok_or("the video format does not parse")?];
    screen
        .connect(
            spa::utils::Direction::Input,
            Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut video_params,
        )
        .map_err(text)?;

    let sound = pw::stream::StreamBox::new(
        &sound_core,
        "kastio-sound",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
            *pw::keys::STREAM_CAPTURE_SINK => "true",
            *pw::keys::NODE_LATENCY => "480/48000",
        },
    )
    .map_err(text)?;
    let _sound_listener = sound
        .add_local_listener_with_user_data(())
        .process(move |stream, ()| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let captured = kastio_transport::now();
            let Some(data) = buffer.datas_mut().first_mut() else {
                return;
            };
            let size = usize::try_from(data.chunk().size()).unwrap_or(0);
            let offset = usize::try_from(data.chunk().offset()).unwrap_or(0);
            let Some(bytes) = data.data().and_then(|b| b.get(offset..offset + size)) else {
                return;
            };
            let samples: Vec<f32> = bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect();
            let frames = samples.len() as u64 / u64::from(AUDIO_CHANNELS);
            let span = Duration::from_micros(frames * 1_000_000 / u64::from(AUDIO_RATE));
            let chunk = AudioChunk {
                samples,
                captured: captured.saturating_sub(span),
            };
            if let Err(TrySendError::Disconnected(_)) = audio_tx.try_send(chunk) {
                // As for video: Capture's drop ends the loop.
            }
        })
        .register()
        .map_err(text)?;
    let audio_pod = audio_format_pod()?;
    let mut audio_params = [Pod::from_bytes(&audio_pod).ok_or("the audio format does not parse")?];
    sound
        .connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT
                | pw::stream::StreamFlags::MAP_BUFFERS
                | pw::stream::StreamFlags::RT_PROCESS,
            &mut audio_params,
        )
        .map_err(text)?;

    // The receiver may have given up waiting; capture then stops at once.
    if started.send(Ok(())).is_err() {
        return Ok(());
    }
    mainloop.run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_format_pod_parses() {
        let pod = video_format_pod().expect("serialize");
        assert!(Pod::from_bytes(&pod).is_some());
    }

    #[test]
    fn audio_format_pod_parses() {
        let pod = audio_format_pod().expect("serialize");
        assert!(Pod::from_bytes(&pod).is_some());
    }
}
