// SPDX-License-Identifier: GPL-3.0-or-later

//! VAAPI frames for FFmpeg's `h264_vaapi` encoder (AMD and Intel GPUs).
//!
//! ffmpeg-next has no safe API for hardware frames, so this module is the
//! one place in the desktop app with `unsafe` (allowed 2026-12-03): it opens
//! a VAAPI device, gives the encoder a pool of GPU surfaces, and uploads each
//! NV12 picture into one. Everything else stays safe ffmpeg-next.

use std::ffi::CString;
use std::ptr;

use ffmpeg::ffi;
use ffmpeg::format::Pixel;
use ffmpeg::frame;
use ffmpeg_next as ffmpeg;

/// GPU surfaces in the pool: the encoder holds a few for reference frames.
const POOL: i32 = 16;

/// A VAAPI device and a pool of NV12 surfaces of one size.
pub struct HwFrames {
    device: *mut ffi::AVBufferRef,
    frames: *mut ffi::AVBufferRef,
}

// SAFETY: both pointers are FFmpeg reference-counted buffers, whose counts
// are atomic; this type only ever touches them from the thread that owns it.
unsafe impl Send for HwFrames {}

fn check(code: i32) -> Result<(), ffmpeg::Error> {
    if code < 0 {
        Err(ffmpeg::Error::from(code))
    } else {
        Ok(())
    }
}

impl HwFrames {
    /// Opens the VAAPI device at `render_node` (a `/dev/dri/renderD*` path)
    /// with a pool of `width` x `height` NV12 surfaces.
    ///
    /// # Errors
    ///
    /// Returns FFmpeg's error if the device has no VAAPI driver or the pool
    /// cannot be made.
    pub fn new(render_node: &str, width: u32, height: u32) -> Result<Self, ffmpeg::Error> {
        let path = CString::new(render_node).map_err(|_| ffmpeg::Error::InvalidData)?;
        let width = i32::try_from(width).map_err(|_| ffmpeg::Error::InvalidData)?;
        let height = i32::try_from(height).map_err(|_| ffmpeg::Error::InvalidData)?;
        let mut device = ptr::null_mut();
        // SAFETY: `device` is a valid out-pointer and `path` a NUL-terminated
        // string that outlives the call; no options are passed.
        check(unsafe {
            ffi::av_hwdevice_ctx_create(
                &raw mut device,
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                path.as_ptr(),
                ptr::null_mut(),
                0,
            )
        })?;
        // From here on, Drop releases whatever was made.
        let mut made = Self {
            device,
            frames: ptr::null_mut(),
        };
        // SAFETY: `made.device` is the valid device reference created above.
        made.frames = unsafe { ffi::av_hwframe_ctx_alloc(made.device) };
        if made.frames.is_null() {
            return Err(ffmpeg::Error::Other {
                errno: ffmpeg::util::error::ENOMEM,
            });
        }
        // SAFETY: `frames` is a fresh, not yet initialised AVHWFramesContext
        // buffer, so its `data` points at an AVHWFramesContext we may fill in.
        check(unsafe {
            let context = (*made.frames).data.cast::<ffi::AVHWFramesContext>();
            (*context).format = ffi::AVPixelFormat::AV_PIX_FMT_VAAPI;
            (*context).sw_format = ffi::AVPixelFormat::AV_PIX_FMT_NV12;
            (*context).width = width;
            (*context).height = height;
            (*context).initial_pool_size = POOL;
            ffi::av_hwframe_ctx_init(made.frames)
        })?;
        Ok(made)
    }

    /// Hands the surface pool to an encoder that has not been opened yet; its
    /// pixel format must be [`Pixel::VAAPI`].
    ///
    /// # Errors
    ///
    /// Returns an error if FFmpeg cannot add a reference.
    pub fn attach(&self, encoder: &mut ffmpeg::encoder::video::Video) -> Result<(), ffmpeg::Error> {
        // SAFETY: `frames` is a valid, initialised reference; the encoder
        // context is valid and not yet opened, and takes ownership of the
        // new reference (avcodec_free_context unrefs it).
        unsafe {
            let reference = ffi::av_buffer_ref(self.frames);
            if reference.is_null() {
                return Err(ffmpeg::Error::Other {
                    errno: ffmpeg::util::error::ENOMEM,
                });
            }
            let context = encoder.as_mut_ptr();
            ffi::av_buffer_unref(&raw mut (*context).hw_frames_ctx);
            (*context).hw_frames_ctx = reference;
        }
        Ok(())
    }

    /// Copies an NV12 picture, with its timestamp and picture type, into a
    /// GPU surface from the pool.
    ///
    /// # Errors
    ///
    /// Returns FFmpeg's error if the pool is empty or the upload fails.
    pub fn upload(&self, picture: &frame::Video) -> Result<frame::Video, ffmpeg::Error> {
        if picture.format() != Pixel::NV12 {
            return Err(ffmpeg::Error::InvalidData);
        }
        let mut surface = frame::Video::empty();
        // SAFETY: `frames` is a valid, initialised pool; `surface` is an
        // empty frame the pool fills in; `picture` is a valid NV12 frame of
        // the pool's size, read only.
        unsafe {
            check(ffi::av_hwframe_get_buffer(
                self.frames,
                surface.as_mut_ptr(),
                0,
            ))?;
            check(ffi::av_hwframe_transfer_data(
                surface.as_mut_ptr(),
                picture.as_ptr(),
                0,
            ))?;
            check(ffi::av_frame_copy_props(
                surface.as_mut_ptr(),
                picture.as_ptr(),
            ))?;
        }
        Ok(surface)
    }
}

impl Drop for HwFrames {
    fn drop(&mut self) {
        // SAFETY: each pointer is either null or a reference this value owns;
        // av_buffer_unref accepts null and nulls the pointer it frees.
        unsafe {
            ffi::av_buffer_unref(&raw mut self.frames);
            ffi::av_buffer_unref(&raw mut self.device);
        }
    }
}

/// The DRM render nodes to try, in order.
#[must_use]
pub fn render_nodes() -> Vec<String> {
    let mut nodes: Vec<String> = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with("renderD"))
        .map(|name| format!("/dev/dri/{name}"))
        .collect();
    nodes.sort();
    nodes
}
