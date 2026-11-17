// SPDX-License-Identifier: GPL-3.0-or-later

//! LG NDL DirectMedia, API 2 (webOS 5 and later), opened at runtime from the
//! TV's `libNDL_directmedia.so.1`.
//!
//! The declarations follow the community description of the API in
//! webosbrew/tv-native-apis (public domain). NDL is undocumented by LG; each
//! call was verified on a webOS 22 TV.

use std::ffi::{CStr, CString, c_char, c_int, c_longlong, c_uint, c_void};
use std::fmt;

use libloading::{Library, Symbol};

const LIBRARY: &str = "libNDL_directmedia.so.1";

const VIDEO_H264: c_int = 1;
const AUDIO_PCM: c_int = 1;
const PCM_RATE_48KHZ: c_int = 1;
const APP_STATE_FOREGROUND: c_int = 0;

#[repr(C)]
#[derive(Clone, Copy)]
struct VideoInfo {
    width: c_int,
    height: c_int,
    kind: c_int,
    unknown1: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PcmInfo {
    kind: c_int,
    unknown1: c_int,
    format: *const c_char,
    layout: *const c_char,
    channel_mode: *const c_char,
    sample_rate: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
union AudioInfo {
    pcm: PcmInfo,
    padding: [u8; 32],
}

#[repr(C)]
struct DataInfo {
    video: VideoInfo,
    audio: AudioInfo,
}

type ReleasedCallback = Option<unsafe extern "C" fn(kind: *const c_char)>;
type LoadCallback = Option<unsafe extern "C" fn(kind: c_int, num: c_longlong, text: *const c_char)>;

type InitFn = unsafe extern "C" fn(*const c_char, ReleasedCallback) -> c_int;
type LoadFn = unsafe extern "C" fn(*mut DataInfo, LoadCallback) -> c_int;
type PlayFn = unsafe extern "C" fn(*mut c_void, c_uint, c_longlong) -> c_int;
type VoidFn = unsafe extern "C" fn() -> c_int;
type ErrorFn = unsafe extern "C" fn() -> *const c_char;
type StateFn = unsafe extern "C" fn(c_int) -> c_int;
type AreaFn = unsafe extern "C" fn(c_int, c_int, c_int, c_int) -> c_int;
type IntOutFn = unsafe extern "C" fn(*mut c_int) -> c_int;

/// A failed NDL call with its message.
#[derive(Debug)]
pub struct NdlError(pub String);

impl fmt::Display for NdlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The loaded library. Calls must come from one thread at a time.
pub struct Ndl {
    lib: Library,
    loaded: bool,
    strings: Vec<CString>,
}

unsafe extern "C" fn on_released(kind: *const c_char) {
    let text = if kind.is_null() {
        String::new()
    } else {
        // SAFETY: NDL passes a NUL-terminated string valid for the call.
        unsafe { CStr::from_ptr(kind) }
            .to_string_lossy()
            .into_owned()
    };
    crate::log::line(&format!("ndl: resource released: {text}"));
}

unsafe extern "C" fn on_load(kind: c_int, num: c_longlong, text: *const c_char) {
    let text = if text.is_null() {
        String::new()
    } else {
        // SAFETY: as in on_released.
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    };
    crate::log::line(&format!("ndl: load callback {kind} {num} {text}"));
}

impl Ndl {
    /// Opens the library and registers the app.
    ///
    /// # Errors
    ///
    /// Returns [`NdlError`] if the library or a function is missing, or
    /// initialisation fails.
    pub fn open(app_id: &str) -> Result<Self, NdlError> {
        // SAFETY: loading a system library runs its initialisers; NDL's are
        // what every webOS media app runs.
        let lib = unsafe { Library::new(LIBRARY) }.map_err(|e| NdlError(e.to_string()))?;
        let ndl = Self {
            lib,
            loaded: false,
            strings: Vec::new(),
        };
        let app = CString::new(app_id).map_err(|e| NdlError(e.to_string()))?;
        // SAFETY: the signature follows the API description; app is a valid
        // NUL-terminated string for the call.
        let rc = unsafe {
            ndl.sym::<InitFn>(b"NDL_DirectMediaInit\0")?(app.as_ptr(), Some(on_released))
        };
        ndl.check(rc, "NDL_DirectMediaInit")?;
        Ok(ndl)
    }

    /// Prepares an H.264 stream of this size with 48 kHz stereo S16LE PCM.
    ///
    /// # Errors
    ///
    /// Returns [`NdlError`] if NDL refuses the stream.
    pub fn load(&mut self, width: i32, height: i32) -> Result<(), NdlError> {
        self.unload();
        let format = CString::new("S16LE").map_err(|e| NdlError(e.to_string()))?;
        let layout = CString::new("interleaved").map_err(|e| NdlError(e.to_string()))?;
        let mode = CString::new("stereo").map_err(|e| NdlError(e.to_string()))?;
        let mut info = DataInfo {
            video: VideoInfo {
                width,
                height,
                kind: VIDEO_H264,
                unknown1: 0,
            },
            audio: AudioInfo {
                pcm: PcmInfo {
                    kind: AUDIO_PCM,
                    unknown1: 0,
                    format: format.as_ptr(),
                    layout: layout.as_ptr(),
                    channel_mode: mode.as_ptr(),
                    sample_rate: PCM_RATE_48KHZ,
                },
            },
        };
        // The strings must outlive the media, so keep them.
        self.strings = vec![format, layout, mode];
        // SAFETY: info matches the documented layout and lives for the call;
        // its strings are kept in self for as long as the media is loaded.
        let rc =
            unsafe { self.sym::<LoadFn>(b"NDL_DirectMediaLoad\0")?(&raw mut info, Some(on_load)) };
        self.check(rc, "NDL_DirectMediaLoad")?;
        self.loaded = true;
        if let Ok(state) = self.sym::<StateFn>(b"NDL_DirectMediaSetAppState\0") {
            // SAFETY: documented signature; plain integer argument.
            let _ = unsafe { state(APP_STATE_FOREGROUND) };
        }
        if let Ok(area) = self.sym::<AreaFn>(b"NDL_DirectVideoSetArea\0") {
            // SAFETY: documented signature; plain integer arguments.
            let _ = unsafe { area(0, 0, 1920, 1080) };
        }
        Ok(())
    }

    /// Feeds one H.264 access unit (Annex B).
    ///
    /// # Errors
    ///
    /// Returns [`NdlError`] if NDL rejects it.
    pub fn video(&self, frame: &[u8], pts: i64) -> Result<(), NdlError> {
        self.play(b"NDL_DirectVideoPlay\0", frame, pts)
    }

    /// Feeds interleaved S16LE PCM.
    ///
    /// # Errors
    ///
    /// Returns [`NdlError`] if NDL rejects it.
    pub fn audio(&self, pcm: &[u8], pts: i64) -> Result<(), NdlError> {
        self.play(b"NDL_DirectAudioPlay\0", pcm, pts)
    }

    /// NDL's audio buffer as `(total, available)` bytes (API 2, webOS 5+).
    #[must_use]
    pub fn audio_buffer(&self) -> Option<(i32, i32)> {
        Some((
            self.read_int(b"NDL_DirectAudioGetTotalBufferSize\0")?,
            self.read_int(b"NDL_DirectAudioGetAvailableBufferSize\0")?,
        ))
    }

    /// What NDL calls the video render buffer length; the unit is not documented.
    #[must_use]
    pub fn video_render_buffer(&self) -> Option<i32> {
        self.read_int(b"NDL_DirectVideoGetRenderBufferLength\0")
    }

    /// Calls an `int f(int *out)` query; `None` if missing, failing or not loaded.
    fn read_int(&self, name: &[u8]) -> Option<i32> {
        if !self.loaded {
            return None;
        }
        let query = self.sym::<IntOutFn>(name).ok()?;
        let mut value: c_int = 0;
        // SAFETY: the header declares `int f(int *out)`; NDL writes one int
        // through the pointer during the call, which points at a live local.
        let rc = unsafe { query(&raw mut value) };
        (rc == 0).then_some(value)
    }

    fn play(&self, name: &[u8], data: &[u8], pts: i64) -> Result<(), NdlError> {
        if !self.loaded {
            return Err(NdlError("media not loaded".into()));
        }
        let len = c_uint::try_from(data.len()).map_err(|e| NdlError(e.to_string()))?;
        // SAFETY: NDL reads len bytes from the buffer during the call and
        // does not write to it (it takes a non-const pointer only by habit).
        let rc = unsafe { self.sym::<PlayFn>(name)?(data.as_ptr().cast_mut().cast(), len, pts) };
        self.check(rc, "play")
    }

    fn unload(&mut self) {
        if self.loaded {
            if let Ok(unload) = self.sym::<VoidFn>(b"NDL_DirectMediaUnload\0") {
                // SAFETY: documented signature, no arguments.
                let _ = unsafe { unload() };
            }
            self.loaded = false;
        }
    }

    fn check(&self, rc: c_int, what: &str) -> Result<(), NdlError> {
        if rc == 0 {
            return Ok(());
        }
        let message = self
            .sym::<ErrorFn>(b"NDL_DirectMediaGetError\0")
            .ok()
            // SAFETY: documented signature; the result is null or a
            // NUL-terminated string owned by NDL.
            .map(|f| unsafe { f() })
            .filter(|p| !p.is_null())
            // SAFETY: checked non-null just above.
            .map(|p| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
            .unwrap_or_default();
        Err(NdlError(format!("{what} returned {rc}: {message}")))
    }

    fn sym<T>(&self, name: &[u8]) -> Result<Symbol<'_, T>, NdlError> {
        // SAFETY: each T used with this is the function type the API
        // description gives for that symbol.
        unsafe { self.lib.get(name) }.map_err(|e| NdlError(e.to_string()))
    }
}

impl Drop for Ndl {
    fn drop(&mut self) {
        self.unload();
        if let Ok(quit) = self.sym::<VoidFn>(b"NDL_DirectMediaQuit\0") {
            // SAFETY: documented signature, no arguments.
            let _ = unsafe { quit() };
        }
    }
}
