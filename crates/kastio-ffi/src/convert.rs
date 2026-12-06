// SPDX-License-Identifier: MIT OR Apache-2.0

//! Conversions between the C structs and the Rust types.

use std::ffi::{CStr, c_char};
use std::mem::{MaybeUninit, size_of};

use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{AudioCapability, MAX_NAME_CHARS, VideoCapability};
use kastio_proto::input::INPUT_LEN;
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::{FEATURE_INPUT, FEATURE_STATS, SessionStats};
use kastio_proto::{Config, Pointer, Role, SessionId, Token};
use serde::Deserialize;

use crate::error::fail;
use crate::kastio_status::{self, KASTIO_ERR_AUTH, KASTIO_ERR_INTERNAL, KASTIO_ERR_INVALID_ARG};
use crate::{kastio_callbacks, kastio_config, kastio_frame, kastio_stats};

const AUDIO_BITRATE: u32 = 128_000;
const TARGET_DELAY_MS: u64 = 40;

/// C structs that start with a `u32 struct_size` and are valid when zeroed
/// (only integers, raw pointers and optional function pointers).
pub(crate) trait SizedStruct: Copy {}
impl SizedStruct for kastio_config {}
impl SizedStruct for kastio_callbacks {}
impl SizedStruct for kastio_frame {}
impl SizedStruct for kastio_stats {}

/// Copies a caller's struct. Fields beyond the caller's `struct_size` (an
/// older caller) read as zero.
///
/// # Safety
///
/// `ptr` must be null or point to at least `struct_size` readable bytes, the
/// first four of which are `struct_size`.
pub(crate) unsafe fn read_sized<T: SizedStruct>(ptr: *const T) -> Option<T> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: ptr is non-null and starts with a u32, per the contract.
    let declared = unsafe { ptr.cast::<u32>().read_unaligned() };
    let declared = usize::try_from(declared).ok()?;
    if declared < size_of::<u32>() {
        return None;
    }
    let len = declared.min(size_of::<T>());
    let mut value = MaybeUninit::<T>::zeroed();
    // SAFETY: the source holds `declared >= len` bytes; the destination is a
    // T of at least len bytes; they do not overlap.
    unsafe {
        std::ptr::copy_nonoverlapping(ptr.cast::<u8>(), value.as_mut_ptr().cast::<u8>(), len);
    }
    // SAFETY: SizedStruct types are valid when zeroed, and the copied prefix
    // came from a valid value of the same layout.
    Some(unsafe { value.assume_init() })
}

/// Writes `value` into the caller's struct, up to the caller's `struct_size`,
/// leaving `struct_size` as the caller set it.
///
/// # Safety
///
/// `out` must be null or point to at least `struct_size` writable bytes, the
/// first four of which are `struct_size`.
pub(crate) unsafe fn write_sized<T: SizedStruct>(out: *mut T, value: &T) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: out is non-null and starts with a u32, per the contract.
    let declared = unsafe { out.cast::<u32>().read_unaligned() };
    let Ok(declared) = usize::try_from(declared) else {
        return false;
    };
    let header = size_of::<u32>();
    if declared < header {
        return false;
    }
    let len = declared.min(size_of::<T>());
    // SAFETY: both regions hold at least len bytes and do not overlap; the
    // first four bytes (struct_size) are skipped.
    unsafe {
        std::ptr::copy_nonoverlapping(
            std::ptr::from_ref(value).cast::<u8>().add(header),
            out.cast::<u8>().add(header),
            len - header,
        );
    }
    true
}

/// Reads a NUL-terminated UTF-8 string.
///
/// # Safety
///
/// `ptr` must be null or point to a NUL-terminated string.
pub(crate) unsafe fn c_str(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: non-null and NUL-terminated, per the contract.
    let text = unsafe { CStr::from_ptr(ptr) };
    text.to_str().ok().map(str::to_owned)
}

#[derive(Deserialize)]
struct CapabilitiesJson {
    video: Vec<VideoCapability>,
    #[serde(default)]
    audio: Vec<AudioCapability>,
}

/// Parses a `capabilities_json` argument.
pub(crate) fn capabilities(json: *const c_char) -> Result<Capabilities, kastio_status> {
    // SAFETY: the API contract makes the string null or NUL-terminated.
    let text = unsafe { c_str(json) }.ok_or_else(|| {
        fail(
            KASTIO_ERR_INVALID_ARG,
            "capabilities_json must be UTF-8 text",
        )
    })?;
    let caps: CapabilitiesJson = serde_json::from_str(&text)
        .map_err(|e| fail(KASTIO_ERR_INVALID_ARG, &format!("capabilities_json: {e}")))?;
    Ok(Capabilities {
        video: caps.video,
        audio: caps.audio,
    })
}

/// Builds the core's config from the C config.
pub(crate) fn session_config(c: &kastio_config, role: Role) -> Result<Config, kastio_status> {
    // SAFETY: the API contract makes these strings null or NUL-terminated.
    let name = unsafe { c_str(c.device_name) }
        .ok_or_else(|| fail(KASTIO_ERR_INVALID_ARG, "device_name must be UTF-8 text"))?;
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(fail(
            KASTIO_ERR_INVALID_ARG,
            "device_name is over 64 characters",
        ));
    }
    let capabilities = capabilities(c.capabilities_json)?;
    if c.token.is_null() {
        return Err(fail(KASTIO_ERR_AUTH, "token is null"));
    }
    let mut token = [0u8; 32];
    // SAFETY: the API contract makes a non-null token point to 32 bytes.
    unsafe { std::ptr::copy_nonoverlapping(c.token, token.as_mut_ptr(), token.len()) };
    // SAFETY: as above.
    let session = unsafe { c_str(c.session_id) }
        .and_then(|s| SessionId::parse(&s).ok())
        .ok_or_else(|| {
            fail(
                KASTIO_ERR_AUTH,
                "session_id must be 32 lowercase hex characters",
            )
        })?;
    let nonce = kastio_transport::random_nonce()
        .map_err(|_| fail(KASTIO_ERR_INTERNAL, "no system randomness"))?;
    let defaults = BitrateLimits::default();
    let or = |v: u32, d: u32| if v == 0 { d } else { v };
    Ok(Config {
        role,
        name,
        token: Token::from_bytes(token),
        session,
        nonce,
        capabilities,
        // A sink may send input; a C source has no way to replay it yet.
        features: match role {
            Role::Sink => vec![FEATURE_STATS.to_owned(), FEATURE_INPUT.to_owned()],
            Role::Source => vec![FEATURE_STATS.to_owned()],
        },
        bitrate: BitrateLimits {
            start: or(c.start_bitrate, defaults.start),
            min: or(c.min_bitrate, defaults.min),
            max: or(c.max_bitrate, defaults.max),
        },
        audio_bitrate: AUDIO_BITRATE,
        target_delay_ms: TARGET_DELAY_MS,
    })
}

/// Converts the core's counters.
pub(crate) fn stats(s: &SessionStats, port: u16) -> kastio_stats {
    let ms = |d: std::time::Duration| u32::try_from(d.as_millis()).unwrap_or(u32::MAX);
    kastio_stats {
        struct_size: u32::try_from(size_of::<kastio_stats>()).unwrap_or(u32::MAX),
        bitrate: s.bitrate,
        send_queue_ms: ms(s.send_queue),
        latency_ms: u32::try_from(s.latency_ms).unwrap_or(u32::MAX),
        rtt_ms: s.rtt.map_or(0, ms),
        frames_sent: s.frames_sent,
        frames_dropped: s.frames_dropped,
        frames_received: s.frames_received,
        bound_port: port,
    }
}

/// A pointer event from `kastio_send_input`'s arguments, read as the wire
/// payload would be; `None` for a kind or button the protocol does not know.
pub(crate) fn pointer(kind: u8, button: u8, x: u16, y: u16, dx: i16, dy: i16) -> Option<Pointer> {
    let mut payload = [0; INPUT_LEN];
    payload[0] = kind;
    payload[1] = button;
    payload[2..4].copy_from_slice(&x.to_be_bytes());
    payload[4..6].copy_from_slice(&y.to_be_bytes());
    payload[6..8].copy_from_slice(&dx.to_be_bytes());
    payload[8..10].copy_from_slice(&dy.to_be_bytes());
    Pointer::decode(&payload)
}
