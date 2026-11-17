// SPDX-License-Identifier: MIT OR Apache-2.0

//! JNI glue for `app.kastio.binding.NativeBridge`.
//!
//! Every native method goes through the Kastio C ABI (`kastio-ffi`), so the
//! Android app exercises exactly the surface C callers get. Callbacks from the
//! session thread attach it to the JVM once and call the Kotlin listener.

use std::ffi::{CStr, CString, c_char, c_void};
use std::mem::size_of;
use std::ptr::null_mut;

use jni::errors::{Error as JniError, ThrowRuntimeExAndDefault};
use jni::objects::{JByteArray, JByteBuffer, JClass, JLongArray, JObject, JString};
use jni::refs::Global;
use jni::sys::{jint, jlong};
use jni::{Env, EnvUnowned, JValue, JavaVM, jni_sig, jni_str};
use kastio_ffi::kastio_status::{KASTIO_ERR_INVALID_ARG, KASTIO_OK};
use kastio_ffi::{
    kastio_callbacks, kastio_close, kastio_config, kastio_frame, kastio_free, kastio_get_stats,
    kastio_last_error, kastio_send_frame, kastio_session, kastio_source_listen,
    kastio_source_reselect, kastio_stats,
};

/// What the callbacks need: the VM and the Kotlin listener.
struct Listener {
    vm: JavaVM,
    target: Global<JObject<'static>>,
}

/// The handle Kotlin holds as a `Long`.
struct Bridge {
    session: *mut kastio_session,
    /// Owned here so callbacks can use it until `kastio_free` returns.
    _listener: Box<Listener>,
}

fn last_error() -> String {
    // SAFETY: kastio_last_error always returns a valid NUL-terminated string.
    unsafe { CStr::from_ptr(kastio_last_error()) }
        .to_string_lossy()
        .into_owned()
}

impl Listener {
    /// Calls a listener method on the session thread, attaching it to the VM.
    /// A Java exception from the listener is cleared so it cannot leak into
    /// the next call.
    fn call(&self, body: impl FnOnce(&mut Env<'_>) -> Result<(), JniError>) {
        let _ = self
            .vm
            .attach_current_thread(|env| -> Result<(), JniError> {
                let result = body(env);
                if env.exception_check() {
                    env.exception_clear();
                }
                result
            });
    }
}

unsafe extern "C" fn on_state(user: *mut c_void, state: i32) {
    // SAFETY: user is the Listener boxed in Bridge, alive until kastio_free
    // has returned, after which no callback fires.
    let listener = unsafe { &*user.cast::<Listener>() };
    listener.call(|env| {
        env.call_method(
            &listener.target,
            jni_str!("onState"),
            jni_sig!("(I)V"),
            &[JValue::Int(state)],
        )
        .map(drop)
    });
}

unsafe extern "C" fn on_keyframe_request(user: *mut c_void, track: u8) {
    // SAFETY: as in on_state.
    let listener = unsafe { &*user.cast::<Listener>() };
    listener.call(|env| {
        env.call_method(
            &listener.target,
            jni_str!("onKeyframeRequest"),
            jni_sig!("(I)V"),
            &[JValue::Int(jint::from(track))],
        )
        .map(drop)
    });
}

unsafe extern "C" fn on_bitrate(user: *mut c_void, track: u8, bits_per_second: u32) {
    // SAFETY: as in on_state.
    let listener = unsafe { &*user.cast::<Listener>() };
    let bps = jint::try_from(bits_per_second).unwrap_or(jint::MAX);
    listener.call(|env| {
        env.call_method(
            &listener.target,
            jni_str!("onBitrate"),
            jni_sig!("(II)V"),
            &[JValue::Int(jint::from(track)), JValue::Int(bps)],
        )
        .map(drop)
    });
}

unsafe extern "C" fn on_select(user: *mut c_void, json: *const c_char) {
    // SAFETY: as in on_state.
    let listener = unsafe { &*user.cast::<Listener>() };
    // SAFETY: the library passes a NUL-terminated string valid for the call.
    let text = unsafe { CStr::from_ptr(json) }
        .to_string_lossy()
        .into_owned();
    listener.call(|env| {
        let jtext = env.new_string(&text)?;
        env.call_method(
            &listener.target,
            jni_str!("onSelect"),
            jni_sig!("(Ljava/lang/String;)V"),
            &[JValue::Object(&jtext)],
        )
        .map(drop)
    });
}

unsafe extern "C" fn on_error(user: *mut c_void, code: i32, message: *const c_char) {
    // SAFETY: as in on_state.
    let listener = unsafe { &*user.cast::<Listener>() };
    // SAFETY: the library passes a NUL-terminated string valid for the call.
    let text = unsafe { CStr::from_ptr(message) }
        .to_string_lossy()
        .into_owned();
    listener.call(|env| {
        let jtext = env.new_string(&text)?;
        env.call_method(
            &listener.target,
            jni_str!("onError"),
            jni_sig!("(ILjava/lang/String;)V"),
            &[JValue::Int(code), JValue::Object(&jtext)],
        )
        .map(drop)
    });
}

/// Starts a listening source. Returns the handle, or throws
/// `RuntimeException` with the library's message and returns 0.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_kastio_binding_NativeBridge_sourceListen<'caller>(
    mut unowned: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    device_name: JString<'caller>,
    capabilities_json: JString<'caller>,
    token: JByteArray<'caller>,
    session_id: JString<'caller>,
    port: jint,
    start_bitrate: jint,
    min_bitrate: jint,
    max_bitrate: jint,
    listener: JObject<'caller>,
) -> jlong {
    unowned
        .with_env(|env| -> Result<jlong, JniError> {
            let to_c = |s: String| CString::new(s).map_err(|_| JniError::NullPtr("NUL in string"));
            let name = to_c(device_name.to_string())?;
            let caps = to_c(capabilities_json.to_string())?;
            let session = to_c(session_id.to_string())?;
            let token = env.convert_byte_array(&token)?;
            if token.len() != 32 {
                env.throw_new(
                    jni_str!("java/lang/IllegalArgumentException"),
                    jni_str!("token must be 32 bytes"),
                )?;
                return Ok(0);
            }
            let listener = Box::new(Listener {
                vm: env.get_java_vm()?,
                target: env.new_global_ref(&listener)?,
            });
            let config = kastio_config {
                struct_size: size_u32::<kastio_config>(),
                device_name: name.as_ptr(),
                capabilities_json: caps.as_ptr(),
                token: token.as_ptr(),
                session_id: session.as_ptr(),
                listen_port: u16::try_from(port).unwrap_or(0),
                start_bitrate: u32::try_from(start_bitrate).unwrap_or(0),
                min_bitrate: u32::try_from(min_bitrate).unwrap_or(0),
                max_bitrate: u32::try_from(max_bitrate).unwrap_or(0),
            };
            let callbacks = kastio_callbacks {
                struct_size: size_u32::<kastio_callbacks>(),
                user_data: std::ptr::from_ref::<Listener>(&listener).cast_mut().cast(),
                on_state: Some(on_state),
                on_frame: None,
                on_keyframe_request: Some(on_keyframe_request),
                on_bitrate: Some(on_bitrate),
                on_select: Some(on_select),
                on_error: Some(on_error),
            };
            let mut session_ptr = null_mut();
            // SAFETY: config, callbacks and the strings they point to are valid
            // for the call; the listener they reference lives in the Bridge
            // until kastio_free.
            let status = unsafe {
                kastio_source_listen(
                    &raw const config,
                    &raw const callbacks,
                    &raw mut session_ptr,
                )
            };
            if status != KASTIO_OK {
                let message = format!("kastio_source_listen: {}", last_error());
                env.throw_new(
                    jni_str!("java/lang/IllegalStateException"),
                    &*jni::strings::JNIString::from(message),
                )?;
                return Ok(0);
            }
            let bridge = Box::new(Bridge {
                session: session_ptr,
                _listener: listener,
            });
            Ok(Box::into_raw(bridge) as jlong)
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

/// Queues one frame from a direct buffer. Returns a `kastio_status`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_kastio_binding_NativeBridge_sendFrame<'caller>(
    mut unowned: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    kind: jint,
    flags: jint,
    track: jint,
    pts_us: jlong,
    buffer: JByteBuffer<'caller>,
    offset: jint,
    size: jint,
) -> jint {
    unowned
        .with_env(|env| -> Result<jint, JniError> {
            let invalid = KASTIO_ERR_INVALID_ARG as jint;
            let Some(bridge) = bridge(handle) else {
                return Ok(invalid);
            };
            let (Ok(offset), Ok(size)) = (usize::try_from(offset), usize::try_from(size)) else {
                return Ok(invalid);
            };
            let base = env.get_direct_buffer_address(&buffer)?;
            let capacity = env.get_direct_buffer_capacity(&buffer)?;
            if base.is_null() || offset.checked_add(size).is_none_or(|end| end > capacity) {
                return Ok(invalid);
            }
            let frame = kastio_frame {
                struct_size: size_u32::<kastio_frame>(),
                r#type: u8::try_from(kind).unwrap_or(0),
                flags: u8::try_from(flags).unwrap_or(0),
                track: u8::try_from(track).unwrap_or(0),
                pts_us: u64::try_from(pts_us).unwrap_or(0),
                // SAFETY: offset + size was checked against the capacity of
                // the direct buffer, which Kotlin keeps alive for the call.
                data: unsafe { base.add(offset) },
                len: size,
            };
            // SAFETY: the session is live (owned by the Bridge) and frame
            // points at size readable bytes for the duration of the call.
            let status = unsafe { kastio_send_frame(bridge.session, &raw const frame) };
            Ok(status as jint)
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

/// Fills `out` with bitrate, queue ms, latency ms, rtt ms, frames sent,
/// dropped, received, and the bound port.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_kastio_binding_NativeBridge_stats<'caller>(
    mut unowned: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    out: JLongArray<'caller>,
) {
    unowned
        .with_env(|env| -> Result<(), JniError> {
            let Some(bridge) = bridge(handle) else {
                return Ok(());
            };
            let mut stats = kastio_stats {
                struct_size: size_u32::<kastio_stats>(),
                bitrate: 0,
                send_queue_ms: 0,
                latency_ms: 0,
                rtt_ms: 0,
                frames_sent: 0,
                frames_dropped: 0,
                frames_received: 0,
                bound_port: 0,
            };
            // SAFETY: the session is live; stats is a full-size struct.
            if unsafe { kastio_get_stats(bridge.session, &raw mut stats) } != KASTIO_OK {
                return Ok(());
            }
            let as_long = |v: u64| jlong::try_from(v).unwrap_or(jlong::MAX);
            let values = [
                jlong::from(stats.bitrate),
                jlong::from(stats.send_queue_ms),
                jlong::from(stats.latency_ms),
                jlong::from(stats.rtt_ms),
                as_long(stats.frames_sent),
                as_long(stats.frames_dropped),
                as_long(stats.frames_received),
                jlong::from(stats.bound_port),
            ];
            out.set_region(env, 0, &values)
        })
        .resolve::<ThrowRuntimeExAndDefault>();
}

/// Renegotiates with new capabilities JSON. Returns a `kastio_status`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_kastio_binding_NativeBridge_reselect<'caller>(
    mut unowned: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    capabilities_json: JString<'caller>,
) -> jint {
    unowned
        .with_env(|_env| -> Result<jint, JniError> {
            let Some(bridge) = bridge(handle) else {
                return Ok(KASTIO_ERR_INVALID_ARG as jint);
            };
            let Ok(caps) = CString::new(capabilities_json.to_string()) else {
                return Ok(KASTIO_ERR_INVALID_ARG as jint);
            };
            // SAFETY: the session is live, owned by the Bridge; caps is a
            // NUL-terminated string valid for the call.
            let status = unsafe { kastio_source_reselect(bridge.session, caps.as_ptr()) };
            Ok(status as jint)
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

/// Ends the session with `bye`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_kastio_binding_NativeBridge_close<'caller>(
    mut unowned: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
) {
    unowned
        .with_env(|_env| -> Result<(), JniError> {
            if let Some(bridge) = bridge(handle) {
                // SAFETY: the session is live, owned by the Bridge.
                unsafe { kastio_close(bridge.session) };
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>();
}

/// Frees the session; no listener call happens after this returns.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_kastio_binding_NativeBridge_free<'caller>(
    mut unowned: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
) {
    unowned
        .with_env(|_env| -> Result<(), JniError> {
            if handle != 0 {
                // SAFETY: Kotlin hands back the pointer from sourceListen
                // exactly once (NativeSource guards against double free).
                let bridge = unsafe { Box::from_raw(handle as *mut Bridge) };
                // SAFETY: the session is live; after this no callback can
                // touch the listener, which is dropped with the Bridge.
                unsafe { kastio_free(bridge.session) };
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>();
}

fn bridge(handle: jlong) -> Option<&'static Bridge> {
    // SAFETY: a non-zero handle is a live Bridge from sourceListen; Kotlin
    // stops calling with it once it has been freed.
    unsafe { (handle as *const Bridge).as_ref() }
}

fn size_u32<T>() -> u32 {
    u32::try_from(size_of::<T>()).unwrap_or(u32::MAX)
}
