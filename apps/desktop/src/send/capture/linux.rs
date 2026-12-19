// SPDX-License-Identifier: GPL-3.0-or-later

//! Capture on Linux: the ScreenCast desktop portal hands over a PipeWire
//! video stream, and sound comes one of two ways ([`Sound`]): a PipeWire
//! output device named after the TV, made the default while the cast runs,
//! or the monitor of whatever output is the default. A display of a chosen
//! size (for an iPad) comes from KWin directly, without the portal.

use std::os::fd::OwnedFd;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use ashpd::desktop::PersistMode;
use ashpd::desktop::screencast::{CursorMode, Screencast, SourceType};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;

use super::super::default_sink::DefaultSink;
use super::kwin::{OutputStream, VirtualOutput};
use super::{
    AUDIO_CHANNELS, AUDIO_RATE, AudioChunk, Capture, CaptureError, PixelFormat, Screen, ScreenArea,
    ScreenFrame, Sound, SoundSetup,
};
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::VideoFormat;
use spa::pod::Pod;

/// Video frames waiting for the encoder; more are dropped.
const VIDEO_QUEUE: usize = 2;
/// Sound chunks waiting for the encoder (about 10 ms each); more are dropped.
const AUDIO_QUEUE: usize = 64;

/// The PipeWire node name of the cast's output device.
const OUTPUT_NODE: &str = "kastio-cast";

fn pixel_format(format: VideoFormat) -> Option<PixelFormat> {
    match format {
        VideoFormat::BGRx => Some(PixelFormat::Bgrx),
        VideoFormat::BGRA => Some(PixelFormat::Bgra),
        VideoFormat::RGBx => Some(PixelFormat::Rgbx),
        VideoFormat::RGBA => Some(PixelFormat::Rgba),
        _ => None,
    }
}

/// The PipeWire loop behind a [`Capture`]; the portal session lives in its
/// `close`.
struct Running {
    stop: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        // The loop may already have stopped; then nothing is listening.
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Whether the portal can add a virtual display, which KDE Plasma's and
/// GNOME's can and wlroots' cannot.
/// A portal that has not answered by then (being started by D-Bus, or
/// missing) counts as unable, so the app never waits long for it.
pub async fn can_extend() -> bool {
    let ask = async {
        let proxy = Screencast::new().await.ok()?;
        let types = proxy.available_source_types().await.ok()?;
        Some(types.contains(SourceType::Virtual))
    };
    tokio::time::timeout(PORTAL_ANSWER, ask)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

/// How long [`can_extend`] waits for the portal.
const PORTAL_ANSWER: Duration = Duration::from_secs(2);

/// Asks the portal for a screen (silently when `restore_token` is still
/// valid) and starts capturing it and the sound `sound` picks. For
/// [`Screen::Extend`] the desktop adds a display, shown in its display
/// settings, and removes it when the capture stops. `device` names the
/// output device in sound settings. The portal sends the screen at its own
/// size, so `_bounds` is left to the encoder; it is asked for `fps`, which
/// KWin also paces its own drawing to.
///
/// An `extend_size` asks for an added display of that size, which only KDE
/// Plasma can make (without the portal); elsewhere the portal picks the size.
pub async fn start(
    restore_token: Option<&str>,
    screen: Screen,
    sound: SoundSetup,
    device: &str,
    _bounds: (u32, u32),
    fps: u32,
    extend_size: Option<(u32, u32)>,
) -> Result<Capture, CaptureError> {
    if let (Screen::Extend, Some(size)) = (screen, extend_size) {
        if VirtualOutput::available() {
            match start_sized(size, fps, sound, device).await {
                Ok(capture) => return Ok(capture),
                Err(e) => log::warn!("cast: {e}; the portal adds the display instead"),
            }
        }
        log::info!("cast: this desktop cannot add a display of a chosen size; the portal picks it");
    }
    let proxy = Screencast::new().await?;
    let source = match screen {
        Screen::Mirror => SourceType::Monitor,
        Screen::Extend => {
            let available = proxy.available_source_types().await?;
            if !available.contains(SourceType::Virtual) {
                return Err(CaptureError::NoExtend);
            }
            SourceType::Virtual
        }
    };
    let session = proxy.create_session().await?;
    proxy
        .select_sources(
            &session,
            CursorMode::Embedded,
            source.into(),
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
    // Where the stream sits on the desktop, so input lands on it; the
    // portal reports both for a monitor in logical pixels.
    let area = stream
        .position()
        .zip(stream.size())
        .and_then(|((x, y), (w, h))| {
            Some(ScreenArea::Rect {
                x,
                y,
                width: u32::try_from(w).ok()?,
                height: u32::try_from(h).ok()?,
            })
        });
    let fd = proxy.open_pipe_wire_remote(&session).await?;
    let Started {
        running,
        video,
        audio,
        negotiated,
    } = spawn_capture(
        ScreenNode {
            remote: Some(fd),
            id: node,
            size: None,
            fps,
        },
        sound,
        device,
    )?;
    Ok(Capture {
        _running: Box::new(running),
        // Holds the session open until then. Dropping a session does not
        // close it; only the end of the process would, and with it a
        // display added for the cast.
        close: Some(Box::pin(async move {
            let _ = session.close().await;
            drop(proxy);
        })),
        video: Some(video),
        audio: Some(audio),
        reported_size: size,
        negotiated,
        restore_token,
        area,
    })
}

/// Adds a KWin display of `size` and captures it and the sound `sound`
/// picks. The display goes when the capture stops.
async fn start_sized(
    size: (u32, u32),
    fps: u32,
    sound: SoundSetup,
    device: &str,
) -> Result<Capture, CaptureError> {
    let name = super::added_display(device);
    let display_name = name.clone();
    let output = tokio::task::spawn_blocking(move || VirtualOutput::create(&name, size.0, size.1))
        .await
        .map_err(|e| CaptureError::PipeWire(e.to_string()))?
        .map_err(CaptureError::PipeWire)?;
    let Started {
        running,
        video,
        audio,
        negotiated,
    } = spawn_capture(
        ScreenNode {
            remote: None,
            id: output.node,
            size: Some(size),
            fps,
        },
        sound,
        device,
    )?;
    Ok(Capture {
        // A tuple drops in order: capture stops before the display goes.
        _running: Box::new((running, output)),
        close: None,
        video: Some(video),
        audio: Some(audio),
        reported_size: Some(size),
        negotiated,
        restore_token: None,
        area: Some(ScreenArea::Output(display_name)),
    })
}

/// Captures the display KWin names `output` as it is, picture only, with
/// no portal and no prompt; `Ok(None)` where there is no such display or
/// the compositor is not KWin. The capture asks for the display's own size,
/// so KWin has no reason to resize it.
///
/// # Errors
///
/// Returns [`CaptureError`] if the display is there but cannot be captured.
pub async fn start_output(output: &str, fps: u32) -> Result<Option<Capture>, CaptureError> {
    if !VirtualOutput::available() {
        return Ok(None);
    }
    let name = output.to_owned();
    let Some(stream) = tokio::task::spawn_blocking(move || OutputStream::open(&name))
        .await
        .map_err(|e| CaptureError::PipeWire(e.to_string()))?
        .map_err(CaptureError::PipeWire)?
    else {
        return Ok(None);
    };
    let size = stream.size;
    let Started {
        running,
        video,
        audio,
        negotiated,
    } = spawn_capture(
        ScreenNode {
            remote: None,
            id: stream.node,
            size: Some(size),
            fps,
        },
        SoundSetup {
            sound: Sound::Off,
            move_playing: false,
        },
        output,
    )?;
    Ok(Some(Capture {
        // A tuple drops in order: capture stops before the stream ends.
        _running: Box::new((running, stream)),
        close: None,
        video: Some(video),
        audio: Some(audio),
        reported_size: Some(size),
        negotiated,
        restore_token: None,
        area: None,
    }))
}

/// The picture size asked for when the screen has no size of its own to
/// offer. KWin resizes a display it added to the size the capture asks for
/// (`ScreenCastStream::onStreamParamChanged`, KWin 6.8).
const DEFAULT_SIZE: (u32, u32) = (1920, 1080);
/// The highest frame rate the capture asks for.
const MAX_FPS: u32 = 60;

/// The PipeWire node that carries the screen.
struct ScreenNode {
    /// The portal's PipeWire remote; `None` is the user's own PipeWire.
    remote: Option<OwnedFd>,
    id: u32,
    /// The picture size to ask for; KWin gives a display it added this size.
    size: Option<(u32, u32)>,
    /// The frame rate to ask for; KWin draws the screen at this rate.
    fps: u32,
}

/// A capture thread that runs, and what it sends.
struct Started {
    running: Running,
    video: std::sync::mpsc::Receiver<ScreenFrame>,
    audio: std::sync::mpsc::Receiver<AudioChunk>,
    negotiated: std::sync::mpsc::Receiver<(u32, u32)>,
}

/// Starts the PipeWire loop for `screen` and the sound `sound` picks, and
/// waits until it runs.
fn spawn_capture(
    screen: ScreenNode,
    sound: SoundSetup,
    device: &str,
) -> Result<Started, CaptureError> {
    let (video_tx, video) = sync_channel(VIDEO_QUEUE);
    let (size_tx, negotiated) = std::sync::mpsc::channel();
    let (audio_tx, audio) = sync_channel(AUDIO_QUEUE);
    let (stop, stop_rx) = pw::channel::channel();
    let (started_tx, started) = std::sync::mpsc::channel();
    let description = format!("{device} (Kastio)");
    let thread = std::thread::Builder::new()
        .name("kastio-capture".into())
        .spawn(move || {
            let channels = Channels {
                video: video_tx,
                audio: audio_tx,
                size: size_tx,
            };
            let sound = (sound, description.as_str());
            let result = run_loop(screen, channels, sound, stop_rx, &started_tx);
            if let Err(e) = result {
                // The receiver only waits for the first message.
                let _ = started_tx.send(Err(e));
            }
        })
        .map_err(|e| CaptureError::PipeWire(e.to_string()))?;
    let running = Running {
        stop,
        thread: Some(thread),
    };
    match started.recv() {
        Ok(Ok(())) => Ok(Started {
            running,
            video,
            audio,
            negotiated,
        }),
        Ok(Err(e)) => Err(CaptureError::PipeWire(e)),
        Err(_) => Err(CaptureError::PipeWire("capture thread ended".into())),
    }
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
fn video_format_pod(preferred: (u32, u32), fps: u32) -> Result<Vec<u8>, String> {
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
                width: preferred.0,
                height: preferred.1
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
            spa::utils::Fraction {
                num: fps.clamp(1, MAX_FPS),
                denom: 1
            },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction {
                num: MAX_FPS,
                denom: 1
            }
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

/// Where the capture loop sends what it captures.
struct Channels {
    video: SyncSender<ScreenFrame>,
    audio: SyncSender<AudioChunk>,
    size: std::sync::mpsc::Sender<(u32, u32)>,
}

/// The sound stream's properties for `sound`.
fn sound_properties(sound: Sound, description: &str) -> pw::properties::PropertiesBox {
    match sound {
        Sound::Output => properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CLASS => "Audio/Sink",
            *pw::keys::NODE_NAME => OUTPUT_NODE,
            *pw::keys::NODE_DESCRIPTION => description,
            *pw::keys::NODE_LATENCY => "480/48000",
            // Silence keeps flowing while nothing plays, so the TV's audio
            // clock keeps running; without this an idle output sends nothing.
            "node.always-process" => "true",
            "audio.position" => "FL,FR",
        },
        // `Off` opens no sound stream; it never gets here.
        Sound::Mirror | Sound::Off => properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
            *pw::keys::STREAM_CAPTURE_SINK => "true",
            *pw::keys::NODE_LATENCY => "480/48000",
        },
    }
}

/// How the sound stream connects for `sound`.
fn sound_flags(sound: Sound) -> pw::stream::StreamFlags {
    let flags = pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS;
    match sound {
        // An output device waits for apps to link to it.
        Sound::Output => flags,
        // A mirror links itself to the default output's monitor.
        Sound::Mirror | Sound::Off => flags | pw::stream::StreamFlags::AUTOCONNECT,
    }
}

fn run_loop(
    source: ScreenNode,
    channels: Channels,
    (
        SoundSetup {
            sound: sound_choice,
            move_playing,
        },
        description,
    ): (SoundSetup, &str),
    stop: pw::channel::Receiver<()>,
    started: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    let text = |e: pw::Error| e.to_string();
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(text)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(text)?;
    let screen_core = match source.remote {
        Some(fd) => context.connect_fd_rc(fd, None),
        None => context.connect_rc(None),
    }
    .map_err(text)?;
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
    let Channels {
        video: video_tx,
        audio: audio_tx,
        size: size_tx,
    } = channels;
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
            state.format = pixel_format(info.format());
            log::info!(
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
    let video_pod = video_format_pod(source.size.unwrap_or(DEFAULT_SIZE), source.fps)?;
    let mut video_params = [Pod::from_bytes(&video_pod).ok_or("the video format does not parse")?];
    screen
        .connect(
            spa::utils::Direction::Input,
            Some(source.id),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut video_params,
        )
        .map_err(text)?;

    let _sound = if sound_choice == Sound::Off {
        // Nothing captures sound; the audio channel closes.
        drop(audio_tx);
        None
    } else {
        let sound = pw::stream::StreamBox::new(
            &sound_core,
            "kastio-sound",
            sound_properties(sound_choice, description),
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
        let mut audio_params =
            [Pod::from_bytes(&audio_pod).ok_or("the audio format does not parse")?];
        sound
            .connect(
                spa::utils::Direction::Input,
                None,
                sound_flags(sound_choice),
                &mut audio_params,
            )
            .map_err(text)?;
        Some((sound, _sound_listener))
    };

    let default = match sound_choice {
        Sound::Output => {
            match DefaultSink::claim(&mainloop, &sound_core, OUTPUT_NODE, move_playing) {
                Ok(Some(default)) => {
                    log::info!("sound: \"{description}\" is the default output during the cast");
                    Some(default)
                }
                Ok(None) => {
                    log::warn!("sound: no session manager; pick \"{description}\" as the output");
                    None
                }
                Err(e) => {
                    log::warn!("sound: could not make \"{description}\" the default output: {e}");
                    None
                }
            }
        }
        Sound::Mirror | Sound::Off => None,
    };

    // The receiver may have given up waiting; capture then stops at once.
    if started.send(Ok(())).is_ok() {
        mainloop.run();
    }
    if let Some(default) = default {
        default.restore(&mainloop, &sound_core);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many virtual outputs KDE's display settings list.
    fn virtual_outputs() -> usize {
        let out = std::process::Command::new("kscreen-doctor")
            .arg("-o")
            .output()
            .expect("kscreen-doctor");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| l.contains("Output:") && l.contains("Virtual"))
            .count()
    }

    /// Needs a KDE Plasma session and `kscreen-doctor`. A sized extend adds a
    /// display of that size without the portal, and stopping removes it.
    #[test]
    #[ignore = "needs a KDE Plasma session"]
    fn sized_extend_adds_a_display_of_that_size() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _entered = runtime.enter();
        let before = virtual_outputs();
        let sound = SoundSetup {
            sound: Sound::Mirror,
            move_playing: false,
        };
        let size = Some((1440, 1080));
        let starting = start(None, Screen::Extend, sound, "test", (1920, 1080), 30, size);
        let mut capture = runtime.block_on(starting).expect("capture");
        assert_eq!(virtual_outputs(), before + 1, "no display was added");
        assert_eq!(capture.screen_size(Duration::from_secs(5)), size);
        let frames = capture.take_video().expect("video");
        assert!(
            frames.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the display sent no picture"
        );
        drop(frames);
        runtime.block_on(capture.close());
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(virtual_outputs(), before, "the display stayed");
    }

    /// Needs a KDE Plasma session. A monitor captures the display a cast
    /// added, by name and without the portal, at the display's size, and
    /// pictures arrive.
    #[test]
    #[ignore = "needs a KDE Plasma session"]
    fn output_capture_streams_a_display_a_cast_added() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _entered = runtime.enter();
        let sound = SoundSetup {
            sound: Sound::Off,
            move_playing: false,
        };
        let size = Some((1280, 720));
        let starting = start(
            None,
            Screen::Extend,
            sound,
            "monitor-test",
            (1280, 720),
            30,
            size,
        );
        let cast = runtime.block_on(starting).expect("cast capture");
        let name = format!("Virtual-{}", super::super::added_display("monitor-test"));
        let mut monitor = runtime
            .block_on(start_output(&name, 30))
            .expect("monitor capture")
            .expect("the added display is found");
        assert_eq!(monitor.screen_size(Duration::from_secs(5)), size);
        let frames = monitor.take_video().expect("video");
        let picture = frames
            .recv_timeout(Duration::from_secs(5))
            .expect("the monitor got no picture");
        assert_eq!((picture.width, picture.height), (1280, 720));
        drop(frames);
        runtime.block_on(monitor.close());
        runtime.block_on(cast.close());
    }

    /// Needs a KDE Plasma session. A display nobody added is not found.
    #[test]
    #[ignore = "needs a KDE Plasma session"]
    fn output_capture_finds_no_display_by_an_unknown_name() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let found = runtime
            .block_on(start_output("Virtual-no such display (Kastio)", 30))
            .expect("no error");
        assert!(found.is_none());
    }

    /// Needs a KDE Plasma session and `kscreen-doctor`; the portal may ask
    /// once. Extending adds a display that the display settings list and
    /// that sends pictures, and stopping removes it.
    #[test]
    #[ignore = "needs a KDE Plasma session"]
    fn extend_adds_a_display_while_capturing_and_removes_it_after() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let _entered = runtime.enter();
        let before = virtual_outputs();
        let sound = SoundSetup {
            sound: Sound::Mirror,
            move_playing: false,
        };
        let starting = start(None, Screen::Extend, sound, "test", (1920, 1080), 30, None);
        let mut capture = runtime.block_on(starting).expect("capture");
        assert_eq!(virtual_outputs(), before + 1, "no display was added");
        let frames = capture.take_video().expect("video");
        assert!(
            frames.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the display sent no picture"
        );
        drop(frames);
        let token = capture.restore_token.clone();
        runtime.block_on(capture.close());
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(virtual_outputs(), before, "the display stayed");

        // The next cast restores the session from its token.
        let token = token.expect("restore token");
        let starting = start(
            Some(&token),
            Screen::Extend,
            sound,
            "test",
            (1920, 1080),
            30,
            None,
        );
        let again = runtime.block_on(starting).expect("restored capture");
        assert_eq!(virtual_outputs(), before + 1, "no display on restore");
        runtime.block_on(again.close());
    }

    /// A 16-bit stereo WAV file of a 440 Hz tone at half scale.
    fn tone_wav(seconds: u32) -> Vec<u8> {
        let frames = AUDIO_RATE * seconds;
        let bytes = frames * 4;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&AUDIO_RATE.to_le_bytes());
        wav.extend_from_slice(&(AUDIO_RATE * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&bytes.to_le_bytes());
        for i in 0..frames {
            let phase = f64::from(i) * 440.0 * std::f64::consts::TAU / f64::from(AUDIO_RATE);
            #[allow(clippy::cast_possible_truncation)] // within ±16384
            let sample = (phase.sin() * 16384.0) as i16;
            wav.extend_from_slice(&sample.to_le_bytes());
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        wav
    }

    /// Needs PipeWire and `pw-play`. Plays a tone into the output device by
    /// name, without touching the default output, and checks it arrives.
    #[test]
    #[ignore = "needs a running PipeWire and pw-play"]
    fn output_device_receives_what_an_app_plays_to_it() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};

        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None).expect("loop");
        let context = pw::context::ContextRc::new(&mainloop, None).expect("context");
        let core = context.connect_rc(None).expect("core");
        let stream = pw::stream::StreamBox::new(
            &core,
            "kastio-sound",
            sound_properties(Sound::Output, "Kastio test"),
        )
        .expect("stream");
        let peak = Arc::new(AtomicU32::new(0));
        let seen = peak.clone();
        let _listener = stream
            .add_local_listener_with_user_data(())
            .process(move |stream, ()| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let Some(data) = buffer.datas_mut().first_mut() else {
                    return;
                };
                let size = usize::try_from(data.chunk().size()).unwrap_or(0);
                let Some(bytes) = data.data().and_then(|b| b.get(..size)) else {
                    return;
                };
                for b in bytes.chunks_exact(4) {
                    let level = f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs();
                    seen.fetch_max(level.to_bits(), Ordering::Relaxed);
                }
            })
            .register()
            .expect("listener");
        let pod = audio_format_pod().expect("format");
        let mut params = [Pod::from_bytes(&pod).expect("pod")];
        stream
            .connect(
                spa::utils::Direction::Input,
                None,
                sound_flags(Sound::Output),
                &mut params,
            )
            .expect("connect");

        let dir = std::env::temp_dir().join(format!("kastio-tone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let wav = dir.join("tone.wav");
        std::fs::write(&wav, tone_wav(1)).expect("wav");
        let mut player = std::process::Command::new("pw-play")
            .args(["--target", OUTPUT_NODE])
            .arg(&wav)
            .spawn()
            .expect("pw-play");
        let quit = mainloop.clone();
        let timer = mainloop.loop_().add_timer(move |_| quit.quit());
        let _ = timer.update_timer(Some(Duration::from_millis(1500)), None);
        mainloop.run();
        let _ = player.wait();
        let _ = std::fs::remove_dir_all(&dir);
        let peak = f32::from_bits(peak.load(Ordering::Relaxed));
        assert!(peak > 0.3, "peak {peak}");
    }

    /// The node a test player's left channel is linked to, from `pw-link -l`.
    fn linked_to(player: &str) -> Option<String> {
        let out = std::process::Command::new("pw-link")
            .arg("-l")
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut sink = None;
        for line in text.lines() {
            if !line.starts_with(' ') {
                sink = line.split(':').next().map(str::to_owned);
            } else if line.contains(&format!("{player}:output_FL")) {
                return sink;
            }
        }
        None
    }

    /// The PipeWire node id of the node named `name`.
    fn node_id(name: &str) -> Option<String> {
        let out = std::process::Command::new("pw-cli")
            .args(["info", name])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.lines()
            .find_map(|l| l.trim().strip_prefix("id: "))
            .map(str::to_owned)
    }

    /// Needs PipeWire, WirePlumber, `pw-play`, `pw-link` and `pw-cli`. Makes
    /// the cast's output the default for about two seconds; the test player
    /// plays silence.
    #[test]
    #[ignore = "switches the live default output for a moment"]
    fn a_moved_app_is_back_on_its_output_before_the_cast_output_closes() {
        let (before, during) = play_through_a_cast(true);
        assert_eq!(during.as_deref(), Some(OUTPUT_NODE));
        assert_ne!(before, OUTPUT_NODE);
    }

    /// The same needs as above.
    #[test]
    #[ignore = "switches the live default output for a moment"]
    fn a_playing_app_stays_on_its_output_when_moving_is_off() {
        let (before, during) = play_through_a_cast(false);
        assert_eq!(during.as_deref(), Some(before.as_str()));
    }

    /// Plays silence, casts with `move_playing`, and returns where the player
    /// played before and during the cast. Checks that it is back on its own
    /// output after the cast, and that its stream was never replaced.
    fn play_through_a_cast(move_playing: bool) -> (String, Option<String>) {
        const PLAYER: &str = "kastio-test-player";
        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None).expect("loop");
        let context = pw::context::ContextRc::new(&mainloop, None).expect("context");
        let core = context.connect_rc(None).expect("core");
        let run = |ms| {
            let quit = mainloop.clone();
            let timer = mainloop.loop_().add_timer(move |_| quit.quit());
            let _ = timer.update_timer(Some(Duration::from_millis(ms)), None);
            mainloop.run();
        };
        let dir = std::env::temp_dir().join(format!("kastio-move-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let silence = dir.join("silence.raw");
        std::fs::write(&silence, vec![0u8; 48_000 * 4 * 8]).expect("raw");
        let mut player = std::process::Command::new("pw-play")
            .args([
                "--raw",
                "--rate",
                "48000",
                "--channels",
                "2",
                "--format",
                "s16",
            ])
            .args(["-P", &format!("{{ node.name={PLAYER} }}")])
            .arg(&silence)
            .spawn()
            .expect("pw-play");
        run(700);
        let before = linked_to(PLAYER).expect("player linked");
        let player_id = node_id(PLAYER).expect("player id");

        let stream = pw::stream::StreamBox::new(
            &core,
            "kastio-sound",
            sound_properties(Sound::Output, "Kastio test"),
        )
        .expect("stream");
        let _listener = stream
            .add_local_listener_with_user_data(())
            .process(|stream, ()| {
                let _ = stream.dequeue_buffer();
            })
            .register()
            .expect("listener");
        let pod = audio_format_pod().expect("format");
        let mut params = [Pod::from_bytes(&pod).expect("pod")];
        stream
            .connect(
                spa::utils::Direction::Input,
                None,
                sound_flags(Sound::Output),
                &mut params,
            )
            .expect("connect");
        run(300);
        let claimed = DefaultSink::claim(&mainloop, &core, OUTPUT_NODE, move_playing)
            .expect("claim")
            .expect("default metadata");
        run(700);
        let during = linked_to(PLAYER);
        claimed.restore(&mainloop, &core);
        let after_restore = linked_to(PLAYER);
        drop(_listener);
        drop(stream);
        run(500);
        let after_close = linked_to(PLAYER);
        let same_stream = node_id(PLAYER).as_deref() == Some(player_id.as_str());
        let _ = player.kill();
        let _ = player.wait();
        let _ = std::fs::remove_dir_all(&dir);
        eprintln!("{before} -> {during:?} -> {after_restore:?} -> {after_close:?}");
        assert_eq!(after_restore.as_deref(), Some(before.as_str()));
        assert_eq!(after_close.as_deref(), Some(before.as_str()));
        assert!(same_stream, "the player's stream was replaced");
        (before, during)
    }

    #[test]
    fn video_format_pod_parses() {
        let pod = video_format_pod(DEFAULT_SIZE, 30).expect("serialize");
        assert!(Pod::from_bytes(&pod).is_some());
    }

    #[test]
    fn audio_format_pod_parses() {
        let pod = audio_format_pod().expect("serialize");
        assert!(Pod::from_bytes(&pod).is_some());
    }
}
