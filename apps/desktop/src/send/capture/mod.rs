// SPDX-License-Identifier: GPL-3.0-or-later

//! Screen and sound capture. Everything the sender needs from an OS is a
//! [`Capture`]: two receivers and the screen size. Each platform supplies
//! [`start`]: Linux from the ScreenCast desktop portal and PipeWire
//! ([`linux`]), macOS from ScreenCaptureKit through a Swift helper process
//! ([`macos`]), Windows from FFmpeg's `ddagrab` or `gdigrab` and a WASAPI
//! loopback ([`windows`]).
//!
//! Frames are timestamped on [`kastio_transport::now`] when the OS hands them
//! over, so they share the clock the session sends on. Both channels are
//! bounded and dropped into with `try_send`: a slow encoder loses frames, it
//! never stalls capture.

#[cfg(target_os = "linux")]
mod kwin;
#[cfg(all(test, target_os = "linux"))]
pub use kwin::VirtualOutput as VirtualOutputForTest;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use std::sync::mpsc::Receiver;
use std::time::Duration;

#[cfg(target_os = "linux")]
pub use linux::{can_extend, start, start_output};
#[cfg(target_os = "macos")]
pub use macos::start;
#[cfg(windows)]
pub use windows::start;

/// The sound format the sender encodes: 48 kHz stereo, as the spec's MVP profile requires.
pub const AUDIO_RATE: u32 = 48_000;
/// Channels captured and encoded.
pub const AUDIO_CHANNELS: u32 = 2;

/// Where the cast's sound comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sound {
    /// An output device of its own, the default while the cast runs: sound
    /// plays only on the TV, and apps can be moved off or onto it.
    #[default]
    Output,
    /// A copy of whatever the default output plays; the computer keeps
    /// playing it too.
    Mirror,
    /// No sound: the cast is picture only, and the computer keeps its sound.
    Off,
}

impl Sound {
    /// Every choice, as the tray lists them.
    pub const ALL: [Self; 3] = [Self::Output, Self::Mirror, Self::Off];

    /// The name used on the command line and in `sender.json`.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Output => "output",
            Self::Mirror => "mirror",
            Self::Off => "off",
        }
    }

    /// What the tray shows.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Output => "Kastio output device",
            Self::Mirror => "Mirror current output",
            Self::Off => "No sound",
        }
    }

    /// Reads a key, in any case. `None` for anything else.
    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|s| s.key().eq_ignore_ascii_case(key))
    }
}

/// What the cast shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Screen {
    /// A screen the user picks, as it is.
    #[default]
    Mirror,
    /// A display the desktop adds for the cast, which windows can be moved
    /// onto; it goes away when the cast ends. Only where [`can_extend`].
    Extend,
}

impl Screen {
    /// Every choice, as the tray lists them.
    pub const ALL: [Self; 2] = [Self::Mirror, Self::Extend];

    /// The name used on the command line and in `sender.json`.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Mirror => "mirror",
            Self::Extend => "extend",
        }
    }

    /// What the tray shows.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mirror => "Mirror a screen",
            Self::Extend => "Extend to a new display",
        }
    }

    /// Reads a key, in any case. `None` for anything else.
    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|s| s.key().eq_ignore_ascii_case(key))
    }
}

/// The name of the display a cast to `device` adds when it extends on KDE;
/// KWin lists it with a `Virtual-` prefix.
#[must_use]
pub fn added_display(device: &str) -> String {
    format!("{device} (Kastio)")
}

/// Captures an existing display by name, which only KWin offers: elsewhere
/// there is never such a display to capture.
///
/// # Errors
///
/// Never; the signature matches Linux's.
#[cfg(not(target_os = "linux"))]
pub async fn start_output(_output: &str, _fps: u32) -> Result<Option<Capture>, CaptureError> {
    Ok(None)
}

/// Whether the desktop can add a display for the cast ([`Screen::Extend`]).
#[cfg(not(target_os = "linux"))]
pub async fn can_extend() -> bool {
    false
}

/// How the cast takes its sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoundSetup {
    /// Where the sound comes from.
    pub sound: Sound,
    /// With [`Sound::Output`], also move the apps already playing to it for
    /// the cast; otherwise only apps that follow the default go there.
    pub move_playing: bool,
}

/// How a captured picture's bytes are laid out; 4 bytes per pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(target_os = "linux"),
    expect(dead_code, reason = "macOS and Windows capture BGRA only")
)]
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
    #[cfg(target_os = "linux")]
    #[error("screen sharing portal: {0}")]
    Portal(#[from] ashpd::Error),
    /// The portal returned no stream.
    #[cfg(target_os = "linux")]
    #[error("the portal shared no screen")]
    NoStream,
    /// PipeWire could not be set up.
    #[cfg(target_os = "linux")]
    #[error("pipewire: {0}")]
    PipeWire(String),
    /// The `kastio-capture` helper failed, or was refused permission.
    #[cfg(target_os = "macos")]
    #[error("screen capture: {0}")]
    Helper(String),
    /// Neither Desktop Duplication nor GDI could capture the screen.
    #[cfg(windows)]
    #[error("screen capture: {0}")]
    Grab(String),
    /// This OS has no screen capture yet.
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    #[error("casting the screen is not supported on this OS yet")]
    Unsupported,
    /// [`Screen::Extend`] on a desktop that cannot add a display.
    #[error("this desktop cannot add a display for the TV; choose to mirror a screen")]
    NoExtend,
}

/// The part of the desktop a capture shows, in the desktop's logical
/// coordinates (scaled pixels).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    not(target_os = "linux"),
    expect(dead_code, reason = "only Linux reports where the screen is")
)]
pub enum ScreenArea {
    /// A display Kastio added, by the name it gave it; the compositor may
    /// place and scale it, and the user may move it.
    Output(String),
    /// A screen at a fixed place.
    Rect {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
}

/// Closes the OS's sharing session.
type Close = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

/// A running capture. Dropping it stops capture; [`Capture::close`] also
/// ends the OS's sharing session at once.
pub struct Capture {
    /// The platform's capture; dropping it stops capture. Declared first so
    /// it stops before the receivers close.
    _running: Box<dyn std::any::Any + Send>,
    video: Option<Receiver<ScreenFrame>>,
    audio: Option<Receiver<AudioChunk>>,
    /// The size the OS reported when sharing started, if it did; with
    /// display scaling it may be the logical size, so a negotiated one is
    /// preferred.
    reported_size: Option<(u32, u32)>,
    /// Each picture size the capture negotiates.
    negotiated: Receiver<(u32, u32)>,
    /// A token that shares the same screen next time without asking.
    pub restore_token: Option<String>,
    /// Where the shared screen sits on the desktop, for replaying the
    /// sink's pointer; `None` where the OS does not say.
    pub area: Option<ScreenArea>,
    /// Ends the sharing session, where the OS has one.
    close: Option<Close>,
}

impl Capture {
    /// Stops capture, then ends the sharing session, which removes a
    /// display added for [`Screen::Extend`].
    pub async fn close(self) {
        let Self {
            _running, close, ..
        } = self;
        drop(_running);
        if let Some(close) = close {
            close.await;
        }
    }

    /// Pictures as they arrive; the OS sends one when the screen changes.
    /// Handed out once.
    pub fn take_video(&mut self) -> Option<Receiver<ScreenFrame>> {
        self.video.take()
    }

    /// The cast's sound. Handed out once.
    pub fn take_audio(&mut self) -> Option<Receiver<AudioChunk>> {
        self.audio.take()
    }

    /// The real size of the shared screen in pixels: the first negotiated
    /// size, waiting up to `wait` for it, else what the OS reported.
    pub fn screen_size(&self, wait: Duration) -> Option<(u32, u32)> {
        self.negotiated
            .recv_timeout(wait)
            .ok()
            .or(self.reported_size)
    }
}

/// No screen capture on this OS yet; the sender reports it and stops.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub async fn start(
    _restore_token: Option<&str>,
    screen: Screen,
    _sound: SoundSetup,
    _device: &str,
    _bounds: (u32, u32),
    _fps: u32,
    _extend_size: Option<(u32, u32)>,
) -> Result<Capture, CaptureError> {
    if screen == Screen::Extend {
        return Err(CaptureError::NoExtend);
    }
    Err(CaptureError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_parse_reads_keys_in_any_case() {
        assert_eq!(Screen::parse("EXTEND"), Some(Screen::Extend));
    }

    #[test]
    fn screen_parse_rejects_unknown_keys() {
        assert_eq!(Screen::parse("span"), None);
    }

    #[test]
    fn sound_parse_reads_keys_in_any_case() {
        assert_eq!(Sound::parse("Mirror"), Some(Sound::Mirror));
    }

    #[test]
    fn sound_parse_rejects_unknown_keys() {
        assert_eq!(Sound::parse("speakers"), None);
    }
}
