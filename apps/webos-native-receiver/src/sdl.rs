// SPDX-License-Identifier: GPL-3.0-or-later

//! The full-screen window, from the TV's own SDL2 opened at runtime. NDL
//! draws video on a plane beneath it, so the window stays transparent; it
//! exists to make the app visible and to receive the remote's keys.

use std::ffi::{CStr, CString, c_char, c_int, c_void};

use libloading::{Library, Symbol};

const LIBRARY: &str = "libSDL2-2.0.so.0";

const INIT_VIDEO: u32 = 0x20;
const WINDOWPOS_UNDEFINED: c_int = 0x1FFF_0000;
const WINDOW_FULLSCREEN: u32 = 0x1;
const WINDOW_SHOWN: u32 = 0x4;
const RENDERER_ACCELERATED: u32 = 0x2;
const EVENT_QUIT: u32 = 0x100;
const EVENT_KEYUP: u32 = 0x301;
/// Escape, for testing with a keyboard.
const SCANCODE_ESCAPE: i32 = 41;
/// The remote's Back key in LG's SDL port.
const SCANCODE_WEBOS_BACK: i32 = 482;
/// The generic Android/AC back key, in case the port maps it there.
const SCANCODE_AC_BACK: i32 = 270;

/// What the user asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// Leave the app.
    Exit,
}

pub struct Sdl {
    lib: Library,
    window: *mut c_void,
    renderer: *mut c_void,
}

impl Sdl {
    /// Opens a transparent full-screen window.
    ///
    /// # Errors
    ///
    /// Returns a message if SDL is missing or the window cannot be made.
    pub fn open(title: &str) -> Result<Self, String> {
        // SAFETY: loading the system SDL2 runs its initialisers, as for any
        // webOS app that uses it.
        let lib = unsafe { Library::new(LIBRARY) }.map_err(|e| e.to_string())?;
        let mut sdl = Self {
            lib,
            window: std::ptr::null_mut(),
            renderer: std::ptr::null_mut(),
        };
        sdl.hint("SDL_WEBOS_ACCESS_POLICY_KEYS_BACK", "true")?;
        // SAFETY: SDL_Init(Uint32) -> int.
        if unsafe { sdl.sym::<unsafe extern "C" fn(u32) -> c_int>(b"SDL_Init\0")?(INIT_VIDEO) } != 0
        {
            return Err(sdl.error("SDL_Init"));
        }
        let title = CString::new(title).map_err(|e| e.to_string())?;
        type CreateWindow =
            unsafe extern "C" fn(*const c_char, c_int, c_int, c_int, c_int, u32) -> *mut c_void;
        // SAFETY: SDL_CreateWindow's signature; title lives for the call.
        sdl.window = unsafe {
            sdl.sym::<CreateWindow>(b"SDL_CreateWindow\0")?(
                title.as_ptr(),
                WINDOWPOS_UNDEFINED,
                WINDOWPOS_UNDEFINED,
                1920,
                1080,
                WINDOW_SHOWN | WINDOW_FULLSCREEN,
            )
        };
        if sdl.window.is_null() {
            return Err(sdl.error("SDL_CreateWindow"));
        }
        type CreateRenderer = unsafe extern "C" fn(*mut c_void, c_int, u32) -> *mut c_void;
        // SAFETY: SDL_CreateRenderer's signature with the window just made.
        sdl.renderer = unsafe {
            sdl.sym::<CreateRenderer>(b"SDL_CreateRenderer\0")?(
                sdl.window,
                -1,
                RENDERER_ACCELERATED,
            )
        };
        sdl.clear()?;
        Ok(sdl)
    }

    /// Draws the window fully transparent so the video plane shows.
    fn clear(&self) -> Result<(), String> {
        if self.renderer.is_null() {
            return Ok(());
        }
        type SetColor = unsafe extern "C" fn(*mut c_void, u8, u8, u8, u8) -> c_int;
        type RenderFn = unsafe extern "C" fn(*mut c_void) -> c_int;
        // SAFETY: SDL renderer calls with the live renderer.
        unsafe {
            self.sym::<SetColor>(b"SDL_SetRenderDrawColor\0")?(self.renderer, 0, 0, 0, 0);
            self.sym::<RenderFn>(b"SDL_RenderClear\0")?(self.renderer);
            self.sym::<RenderFn>(b"SDL_RenderPresent\0")?(self.renderer);
        }
        Ok(())
    }

    /// Shows a BMP image scaled to the whole window. It stays on screen
    /// until the window is drawn again.
    ///
    /// # Errors
    ///
    /// Returns a message if the file cannot be loaded or drawn.
    pub fn show_bmp(&self, path: &std::path::Path) -> Result<(), String> {
        if self.renderer.is_null() {
            return Err("no renderer".into());
        }
        let file =
            CString::new(path.to_str().ok_or("path is not UTF-8")?).map_err(|e| e.to_string())?;
        type RwFromFile = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_void;
        type LoadBmpRw = unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void;
        type CreateTexture = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
        type FreeFn = unsafe extern "C" fn(*mut c_void);
        type RenderCopy =
            unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, *const c_void) -> c_int;
        type RenderFn = unsafe extern "C" fn(*mut c_void) -> c_int;
        self.hint("SDL_RENDER_SCALE_QUALITY", "linear")?;
        // SAFETY: SDL_RWFromFile(const char*, const char*); both strings live
        // for the call.
        let rw =
            unsafe { self.sym::<RwFromFile>(b"SDL_RWFromFile\0")?(file.as_ptr(), c"rb".as_ptr()) };
        if rw.is_null() {
            return Err(self.error("SDL_RWFromFile"));
        }
        // SAFETY: SDL_LoadBMP_RW(SDL_RWops*, int freesrc); with freesrc = 1
        // SDL closes the stream whether or not loading succeeds.
        let surface = unsafe { self.sym::<LoadBmpRw>(b"SDL_LoadBMP_RW\0")?(rw, 1) };
        if surface.is_null() {
            return Err(self.error("SDL_LoadBMP_RW"));
        }
        // SAFETY: the renderer and surface are live; the texture keeps its own
        // copy of the pixels, so the surface is freed straight after.
        let texture = unsafe {
            let texture = self.sym::<CreateTexture>(b"SDL_CreateTextureFromSurface\0")?(
                self.renderer,
                surface,
            );
            self.sym::<FreeFn>(b"SDL_FreeSurface\0")?(surface);
            texture
        };
        if texture.is_null() {
            return Err(self.error("SDL_CreateTextureFromSurface"));
        }
        // SAFETY: renderer calls with the live renderer and texture; null
        // rectangles copy the whole texture onto the whole window.
        unsafe {
            self.sym::<RenderFn>(b"SDL_RenderClear\0")?(self.renderer);
            self.sym::<RenderCopy>(b"SDL_RenderCopy\0")?(
                self.renderer,
                texture,
                std::ptr::null(),
                std::ptr::null(),
            );
            self.sym::<RenderFn>(b"SDL_RenderPresent\0")?(self.renderer);
            self.sym::<FreeFn>(b"SDL_DestroyTexture\0")?(texture);
        }
        Ok(())
    }

    /// Handles pending events; returns Exit for Back, Escape or quit.
    pub fn poll(&self) -> Option<Input> {
        let Ok(poll) = self.sym::<unsafe extern "C" fn(*mut c_void) -> c_int>(b"SDL_PollEvent\0")
        else {
            return None;
        };
        // SDL_Event is a 56-byte union; 64 aligned bytes hold any of it.
        let mut event = [0u64; 8];
        let mut result = None;
        // SAFETY: SDL_PollEvent writes at most sizeof(SDL_Event) bytes.
        while unsafe { poll(event.as_mut_ptr().cast()) } != 0 {
            let bytes: Vec<u8> = event.iter().flat_map(|w| w.to_ne_bytes()).collect();
            let kind = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if kind == EVENT_QUIT {
                result = Some(Input::Exit);
            } else if kind == EVENT_KEYUP {
                // Standard SDL2 puts keysym.scancode at offset 16. LG's SDL
                // build has four more bytes first (measured on webOS 22:
                // Back arrives as 482 at offset 20), so try 20, then 16.
                let at = |i: usize| {
                    i32::from_ne_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]])
                };
                let is_exit =
                    |s: i32| matches!(s, SCANCODE_WEBOS_BACK | SCANCODE_AC_BACK | SCANCODE_ESCAPE);
                let scancode = if is_exit(at(20)) { at(20) } else { at(16) };
                crate::log::line(&format!("sdl: key up, scancode {scancode}"));
                if is_exit(scancode) {
                    result = Some(Input::Exit);
                }
            }
        }
        result
    }

    fn hint(&self, name: &str, value: &str) -> Result<(), String> {
        let name = CString::new(name).map_err(|e| e.to_string())?;
        let value = CString::new(value).map_err(|e| e.to_string())?;
        // SAFETY: SDL_SetHint(const char*, const char*) -> SDL_bool; both
        // strings live for the call (SDL copies them).
        unsafe {
            self.sym::<unsafe extern "C" fn(*const c_char, *const c_char) -> c_int>(
                b"SDL_SetHint\0",
            )?(name.as_ptr(), value.as_ptr())
        };
        Ok(())
    }

    fn error(&self, what: &str) -> String {
        let Ok(get) = self.sym::<unsafe extern "C" fn() -> *const c_char>(b"SDL_GetError\0") else {
            return format!("{what} failed");
        };
        // SAFETY: SDL_GetError takes no arguments and returns a pointer to a
        // NUL-terminated string that SDL owns.
        let text = unsafe {
            let ptr = get();
            if ptr.is_null() {
                String::new()
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        };
        format!("{what} failed: {text}")
    }

    fn sym<T>(&self, name: &[u8]) -> Result<Symbol<'_, T>, String> {
        // SAFETY: each T used with this is that SDL function's signature.
        unsafe { self.lib.get(name) }.map_err(|e| e.to_string())
    }
}

impl Drop for Sdl {
    fn drop(&mut self) {
        type Destroy = unsafe extern "C" fn(*mut c_void);
        // SAFETY: destroying the renderer and window this struct created,
        // once, then shutting SDL down.
        unsafe {
            if !self.renderer.is_null() {
                if let Ok(f) = self.sym::<Destroy>(b"SDL_DestroyRenderer\0") {
                    f(self.renderer);
                }
            }
            if !self.window.is_null() {
                if let Ok(f) = self.sym::<Destroy>(b"SDL_DestroyWindow\0") {
                    f(self.window);
                }
            }
            if let Ok(f) = self.sym::<unsafe extern "C" fn()>(b"SDL_Quit\0") {
                f();
            }
        }
    }
}
