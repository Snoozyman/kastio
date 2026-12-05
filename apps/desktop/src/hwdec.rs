// SPDX-License-Identifier: GPL-3.0-or-later

//! Hardware H.264 decoding through Direct3D 11 (`d3d11va`) on Windows.
//!
//! ffmpeg-next has no safe API for hardware decoding, so this module holds
//! the receiver's `unsafe` FFmpeg calls (allowed 2026-12-06): it opens a
//! D3D11 device, attaches it to the decoder, and copies each decoded GPU
//! picture back to memory as NV12. With a device attached, FFmpeg's default
//! `get_format` picks the D3D11 format by itself (libavcodec/decode.c, n9.1,
//! lines 1031 to 1047) and falls back to software decoding if the hardware
//! cannot take the stream.

use std::ptr;

use ffmpeg::codec;
use ffmpeg::ffi;
use ffmpeg::format::Pixel;
use ffmpeg::frame;
use ffmpeg_next as ffmpeg;

fn check(code: i32) -> Result<(), ffmpeg::Error> {
    if code < 0 {
        Err(ffmpeg::Error::from(code))
    } else {
        Ok(())
    }
}

/// A D3D11 device on the default adapter.
pub struct HwDevice {
    device: *mut ffi::AVBufferRef,
}

// SAFETY: the pointer is an FFmpeg reference-counted buffer, whose count is
// atomic; this type only ever touches it from the thread that owns it.
unsafe impl Send for HwDevice {}

impl HwDevice {
    /// Opens a D3D11 video device on the default adapter.
    ///
    /// # Errors
    ///
    /// Returns FFmpeg's error if there is no D3D11 device that decodes video.
    pub fn open() -> Result<Self, ffmpeg::Error> {
        let mut device = ptr::null_mut();
        // SAFETY: `device` is a valid out-pointer; a null device name picks
        // the default adapter and no options are passed.
        check(unsafe {
            ffi::av_hwdevice_ctx_create(
                &raw mut device,
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
                ptr::null(),
                ptr::null_mut(),
                0,
            )
        })?;
        Ok(Self { device })
    }

    /// Gives a decoder that is not open yet its own reference to the device.
    ///
    /// # Errors
    ///
    /// Returns `ENOMEM` if FFmpeg cannot make the reference.
    pub fn attach(&self, context: &mut codec::Context) -> Result<(), ffmpeg::Error> {
        // SAFETY: `self.device` is a valid device reference.
        let reference = unsafe { ffi::av_buffer_ref(self.device) };
        if reference.is_null() {
            return Err(ffmpeg::Error::Other {
                errno: ffmpeg::util::error::ENOMEM,
            });
        }
        // SAFETY: the context is valid and not open yet, so FFmpeg reads
        // `hw_device_ctx` when it opens and frees it with the context; any
        // reference already there is released first.
        unsafe {
            let raw = context.as_mut_ptr();
            ffi::av_buffer_unref(&raw mut (*raw).hw_device_ctx);
            (*raw).hw_device_ctx = reference;
        }
        Ok(())
    }
}

impl Drop for HwDevice {
    fn drop(&mut self) {
        // SAFETY: `self.device` is this value's own reference; unref accepts
        // a null one and nulls it.
        unsafe { ffi::av_buffer_unref(&raw mut self.device) };
    }
}

/// Whether `picture` is a D3D11 texture rather than pixels in memory.
#[must_use]
pub fn on_gpu(picture: &frame::Video) -> bool {
    picture.format() == Pixel::D3D11
}

/// Copies a D3D11 picture into `out` as NV12, with its timestamp and colour
/// properties.
///
/// # Errors
///
/// Returns FFmpeg's error if the copy fails.
pub fn download(picture: &frame::Video, out: &mut frame::Video) -> Result<(), ffmpeg::Error> {
    // SAFETY: both frames are valid; `out` is unreferenced first, so FFmpeg
    // allocates it in the texture's memory format (NV12), and the props copy
    // reads `picture` only.
    unsafe {
        ffi::av_frame_unref(out.as_mut_ptr());
        check(ffi::av_hwframe_transfer_data(
            out.as_mut_ptr(),
            picture.as_ptr(),
            0,
        ))?;
        check(ffi::av_frame_copy_props(out.as_mut_ptr(), picture.as_ptr()))
    }
}
