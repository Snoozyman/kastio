// SPDX-License-Identifier: GPL-3.0-or-later

//! Capture on macOS: the `kastio-capture` helper (Swift, ScreenCaptureKit,
//! built by `build.rs` next to `kastio`) writes the main display and the
//! system sound to its stdout, and a thread here reads them into the
//! [`Capture`] channels. Sound is always a copy of what the Mac plays
//! ([`Sound::Mirror`]); macOS has no Kastio output device yet.

use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;

use super::{
    AUDIO_CHANNELS, AudioChunk, Capture, CaptureError, PixelFormat, Screen, ScreenFrame, Sound,
    SoundSetup,
};

/// The helper's file name, next to the `kastio` binary.
const HELPER: &str = "kastio-capture";
/// Runs another helper instead, for development.
const HELPER_VAR: &str = "KASTIO_CAPTURE_HELPER";
/// Video frames waiting for the encoder; more are dropped.
const VIDEO_QUEUE: usize = 2;
/// Sound chunks waiting for the encoder; more are dropped.
const AUDIO_QUEUE: usize = 64;
/// No message is larger than an 8K BGRA picture and its size.
const MAX_MESSAGE: usize = 8 + 7680 * 4320 * 4;

/// One message from the helper.
#[derive(Debug, PartialEq)]
enum Message {
    /// The picture size, sent once before the first frame.
    Size(u32, u32),
    /// A BGRA picture.
    Video(u32, u32, Vec<u8>),
    /// Interleaved stereo samples.
    Audio(Vec<f32>),
    /// The helper failed and is exiting.
    Error(String),
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let word = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
}

/// Reads the next message; `None` at the end of the stream.
fn read_message(input: &mut impl Read) -> io::Result<Option<Message>> {
    let mut header = [0u8; 5];
    match input.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let length = u32_at(&header, 1).map_or(usize::MAX, |n| n as usize);
    if length > MAX_MESSAGE {
        return Err(io::Error::other(format!(
            "helper message of {length} bytes"
        )));
    }
    let mut payload = vec![0u8; length];
    input.read_exact(&mut payload)?;
    let bad = || io::Error::other(format!("malformed '{}' message", char::from(header[0])));
    let message = match header[0] {
        b'S' => Message::Size(
            u32_at(&payload, 0).ok_or_else(bad)?,
            u32_at(&payload, 4).ok_or_else(bad)?,
        ),
        b'V' => {
            let width = u32_at(&payload, 0).ok_or_else(bad)?;
            let height = u32_at(&payload, 4).ok_or_else(bad)?;
            let expected = (width as usize)
                .checked_mul(height as usize)
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(bad)?;
            if payload.len() != 8 + expected {
                return Err(bad());
            }
            payload.drain(..8);
            Message::Video(width, height, payload)
        }
        b'A' => {
            if payload.len() % 4 != 0 {
                return Err(bad());
            }
            let samples = payload
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect();
            Message::Audio(samples)
        }
        b'E' => Message::Error(String::from_utf8_lossy(&payload).into_owned()),
        other => return Err(io::Error::other(format!("unknown helper message {other}"))),
    };
    Ok(Some(message))
}

/// Where the helper is: `$KASTIO_CAPTURE_HELPER`, else next to this binary
/// as a package installs it, else the one `build.rs` built.
fn helper_path() -> Result<PathBuf, CaptureError> {
    if let Some(path) = std::env::var_os(HELPER_VAR) {
        return Ok(PathBuf::from(path));
    }
    let exe = std::env::current_exe().map_err(|e| CaptureError::Helper(e.to_string()))?;
    let beside = exe.parent().map(|dir| dir.join(HELPER));
    beside
        .into_iter()
        .chain(Some(PathBuf::from(env!("KASTIO_CAPTURE_BUILT"))))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            CaptureError::Helper(format!("{HELPER} is missing next to {}", exe.display()))
        })
}

/// The helper process and the thread reading it, behind a [`Capture`].
struct Running {
    child: Child,
    // Held open: the helper exits when it closes.
    _stdin: Option<ChildStdin>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        // It may have exited already.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Channels {
    video: SyncSender<ScreenFrame>,
    audio: SyncSender<AudioChunk>,
    size: std::sync::mpsc::Sender<(u32, u32)>,
}

/// Starts the helper, capturing the main display scaled to fit `bounds` at
/// up to `fps`, and the system sound. The first run makes macOS ask for
/// Screen Recording permission.
pub async fn start(
    _restore_token: Option<&str>,
    screen: Screen,
    sound: SoundSetup,
    _device: &str,
    bounds: (u32, u32),
    fps: u32,
    _extend_size: Option<(u32, u32)>,
) -> Result<Capture, CaptureError> {
    // macOS has no public way to add a display.
    if screen == Screen::Extend {
        return Err(CaptureError::NoExtend);
    }
    if sound.sound == Sound::Output {
        log::info!(
            "cast: macOS has no Kastio output device yet; the TV gets a copy of the Mac's sound"
        );
    }
    let mut child = Command::new(helper_path()?)
        .args([bounds.0.to_string(), bounds.1.to_string(), fps.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| CaptureError::Helper(format!("cannot run {HELPER}: {e}")))?;
    let stdin = child.stdin.take();
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| CaptureError::Helper(format!("{HELPER} has no stdout")))?;
    // The first message says whether capture started.
    let size = match read_message(&mut stdout) {
        Ok(Some(Message::Size(w, h))) => (w, h),
        Ok(Some(Message::Error(e))) => return Err(CaptureError::Helper(e)),
        Ok(other) => {
            return Err(CaptureError::Helper(format!(
                "{HELPER} started with {other:?}"
            )));
        }
        Err(e) => return Err(CaptureError::Helper(e.to_string())),
    };
    let (video_tx, video) = sync_channel(VIDEO_QUEUE);
    let (audio_tx, audio) = sync_channel(AUDIO_QUEUE);
    let (size_tx, negotiated) = std::sync::mpsc::channel();
    let channels = Channels {
        video: video_tx,
        audio: audio_tx,
        size: size_tx,
    };
    let _ = channels.size.send(size);
    let thread = std::thread::Builder::new()
        .name("kastio-capture".into())
        .spawn(move || read_loop(&mut stdout, &channels))
        .map_err(|e| CaptureError::Helper(e.to_string()))?;
    Ok(Capture {
        _running: Box::new(Running {
            child,
            _stdin: stdin,
            thread: Some(thread),
        }),
        video: Some(video),
        audio: Some(audio),
        reported_size: Some(size),
        negotiated,
        restore_token: None,
        area: None,
        close: None,
    })
}

/// Hands the helper's messages to the channels until it ends; the channels
/// then close and the cast ends.
fn read_loop(stdout: &mut impl Read, channels: &Channels) {
    loop {
        let message = match read_message(stdout) {
            Ok(Some(m)) => m,
            Ok(None) => return,
            Err(e) => {
                log::error!("cast: {HELPER}: {e}");
                return;
            }
        };
        let captured = kastio_transport::now();
        let gone = match message {
            Message::Video(width, height, data) => {
                let frame = ScreenFrame {
                    width,
                    height,
                    format: PixelFormat::Bgra,
                    data,
                    captured,
                };
                matches!(
                    channels.video.try_send(frame),
                    Err(TrySendError::Disconnected(_))
                )
            }
            Message::Audio(samples) if samples.len() % AUDIO_CHANNELS as usize == 0 => {
                let chunk = AudioChunk { samples, captured };
                matches!(
                    channels.audio.try_send(chunk),
                    Err(TrySendError::Disconnected(_))
                )
            }
            Message::Audio(_) => false,
            Message::Size(w, h) => channels.size.send((w, h)).is_err(),
            Message::Error(e) => {
                log::error!("cast: {HELPER}: {e}");
                return;
            }
        };
        if gone {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![kind];
        bytes.extend_from_slice(
            &u32::try_from(payload.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        bytes.extend_from_slice(payload);
        bytes
    }

    #[test]
    fn read_message_reads_a_picture() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&2u32.to_le_bytes());
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let bytes = message(b'V', &payload);
        assert_eq!(
            read_message(&mut bytes.as_slice()).ok().flatten(),
            Some(Message::Video(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]))
        );
    }

    #[test]
    fn read_message_rejects_a_picture_of_the_wrong_size() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&2u32.to_le_bytes());
        payload.extend_from_slice(&2u32.to_le_bytes());
        payload.extend_from_slice(&[0; 8]);
        assert!(read_message(&mut message(b'V', &payload).as_slice()).is_err());
    }

    #[test]
    fn read_message_reads_samples() {
        let payload: Vec<u8> = [0.5f32, -0.25]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        assert_eq!(
            read_message(&mut message(b'A', &payload).as_slice())
                .ok()
                .flatten(),
            Some(Message::Audio(vec![0.5, -0.25]))
        );
    }

    #[test]
    fn read_message_ends_cleanly_at_the_end_of_the_stream() {
        assert_eq!(read_message(&mut [].as_slice()).ok().flatten(), None);
    }

    #[test]
    fn read_message_rejects_an_oversized_length() {
        let mut bytes = vec![b'V'];
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_message(&mut bytes.as_slice()).is_err());
    }

    #[test]
    fn read_message_reads_the_helper_error() {
        assert_eq!(
            read_message(&mut message(b'E', b"no permission").as_slice())
                .ok()
                .flatten(),
            Some(Message::Error("no permission".into()))
        );
    }

    /// Runs the real helper for a moment. Needs Screen Recording permission
    /// for the terminal: `cargo test -p kastio-desktop -- --ignored helper`.
    #[test]
    #[ignore = "needs a Mac with Screen Recording permission"]
    fn helper_delivers_pictures_and_sound() {
        let setup = SoundSetup {
            sound: Sound::Mirror,
            move_playing: false,
        };
        let capture = pollster::block_on(start(
            None,
            Screen::Mirror,
            setup,
            "test",
            (1920, 1080),
            30,
            None,
        ));
        let mut capture = match capture {
            Ok(c) => c,
            Err(e) => panic!("capture did not start: {e}"),
        };
        let size = capture.screen_size(std::time::Duration::from_secs(1));
        assert!(size.is_some_and(|(w, h)| w <= 1920 && h <= 1080 && w > 0 && h > 0));
        let video = capture.take_video();
        let frame = video.and_then(|v| v.recv_timeout(std::time::Duration::from_secs(5)).ok());
        assert!(frame.is_some_and(|f| f.data.len() == (f.width * f.height * 4) as usize));
    }
}
