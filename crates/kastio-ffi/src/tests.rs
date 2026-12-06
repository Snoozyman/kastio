// SPDX-License-Identifier: MIT OR Apache-2.0

//! Drives the C ABI exactly as a C caller would.

use std::ffi::{CStr, CString, c_char, c_void};
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use super::*;
use crate::kastio_status::KASTIO_ERR_AUTH;

const CAPS: &str = r#"{"video":[{"codec":"h264","profile":"high","maxWidth":1920,"maxHeight":1080,"maxFps":30}],
                      "audio":[{"codec":"aac-lc","rates":[48000],"channels":2}]}"#;
const SESSION_ID: &str = "0123456789abcdef0123456789abcdef";

#[derive(Debug, Default)]
struct Log {
    states: Vec<i32>,
    frames: Vec<(u8, u8, Vec<u8>)>,
    selects: Vec<String>,
    errors: Vec<i32>,
    keyframes: Vec<u8>,
    ready_statuses: Vec<kastio_status>,
}

#[derive(Default)]
struct Recorder {
    log: Mutex<Log>,
    changed: Condvar,
    /// When set, `on_select` calls `kastio_sink_ready` on this session from
    /// inside the callback, as the iPad app does.
    ready_from_callback: AtomicPtr<kastio_session>,
}

impl Recorder {
    fn update(&self, f: impl FnOnce(&mut Log)) {
        f(&mut self.log.lock().unwrap());
        self.changed.notify_all();
    }

    fn wait_for(&self, what: &str, done: impl Fn(&Log) -> bool) {
        let log = self.log.lock().unwrap();
        let (log, timeout) = self
            .changed
            .wait_timeout_while(log, Duration::from_secs(5), |l| !done(l))
            .unwrap();
        drop(log);
        assert!(!timeout.timed_out(), "timed out waiting for {what}");
    }
}

fn recorder(user: *mut c_void) -> &'static Recorder {
    // SAFETY: tests pass a pointer to a Recorder that outlives the session.
    unsafe { &*user.cast::<Recorder>() }
}

unsafe extern "C" fn on_state(user: *mut c_void, state: i32) {
    recorder(user).update(|l| l.states.push(state));
}

unsafe extern "C" fn on_frame(user: *mut c_void, frame: *const kastio_frame, _at: u64) {
    // SAFETY: the library passes a valid frame for the duration of the call.
    let f = unsafe { &*frame };
    // SAFETY: data holds len bytes for the duration of the call.
    let bytes = unsafe { std::slice::from_raw_parts(f.data, f.len) }.to_vec();
    recorder(user).update(|l| l.frames.push((f.r#type, f.flags, bytes)));
}

unsafe extern "C" fn on_select(user: *mut c_void, json: *const c_char) {
    // SAFETY: the library passes a NUL-terminated string for the call.
    let text = unsafe { CStr::from_ptr(json) }
        .to_string_lossy()
        .into_owned();
    let rec = recorder(user);
    let session = rec.ready_from_callback.load(Ordering::Acquire);
    if !session.is_null() {
        // SAFETY: the test keeps the session alive until it frees it.
        let status = unsafe { kastio_sink_ready(session, 1) };
        rec.update(|l| l.ready_statuses.push(status));
    }
    rec.update(|l| l.selects.push(text));
}

unsafe extern "C" fn on_error(user: *mut c_void, code: i32, _message: *const c_char) {
    recorder(user).update(|l| l.errors.push(code));
}

unsafe extern "C" fn on_keyframe(user: *mut c_void, track: u8) {
    recorder(user).update(|l| l.keyframes.push(track));
}

fn callbacks(rec: &Recorder) -> kastio_callbacks {
    kastio_callbacks {
        struct_size: size_of::<kastio_callbacks>() as u32,
        user_data: std::ptr::from_ref(rec).cast_mut().cast(),
        on_state: Some(on_state),
        on_frame: Some(on_frame),
        on_keyframe_request: Some(on_keyframe),
        on_bitrate: None,
        on_select: Some(on_select),
        on_error: Some(on_error),
    }
}

struct Strings {
    name: CString,
    caps: CString,
    session: CString,
    token: [u8; 32],
}

fn strings(token: u8) -> Strings {
    Strings {
        name: CString::new("test").unwrap(),
        caps: CString::new(CAPS).unwrap(),
        session: CString::new(SESSION_ID).unwrap(),
        token: [token; 32],
    }
}

fn config(s: &Strings) -> kastio_config {
    kastio_config {
        struct_size: size_of::<kastio_config>() as u32,
        device_name: s.name.as_ptr(),
        capabilities_json: s.caps.as_ptr(),
        token: s.token.as_ptr(),
        session_id: s.session.as_ptr(),
        listen_port: 0,
        start_bitrate: 0,
        min_bitrate: 0,
        max_bitrate: 0,
    }
}

fn stats(s: *mut kastio_session) -> kastio_stats {
    let mut out = kastio_stats {
        struct_size: size_of::<kastio_stats>() as u32,
        bitrate: 0,
        send_queue_ms: 0,
        latency_ms: 0,
        rtt_ms: 0,
        frames_sent: 0,
        frames_dropped: 0,
        frames_received: 0,
        bound_port: 0,
    };
    // SAFETY: s is a live session; out is a full-size struct.
    assert_eq!(unsafe { kastio_get_stats(s, &raw mut out) }, KASTIO_OK);
    out
}

fn last_error() -> String {
    // SAFETY: kastio_last_error returns a NUL-terminated string.
    unsafe { CStr::from_ptr(kastio_last_error()) }
        .to_string_lossy()
        .into_owned()
}

struct Pair {
    source: *mut kastio_session,
    sink: *mut kastio_session,
}

impl Drop for Pair {
    fn drop(&mut self) {
        // SAFETY: both are live sessions owned by this Pair.
        unsafe {
            kastio_free(self.source);
            kastio_free(self.sink);
        }
    }
}

fn connect_pair(source_rec: &Recorder, sink_rec: &Recorder, sink_token: u8) -> Pair {
    let src = strings(1);
    let snk = strings(sink_token);
    let mut source = null_mut();
    // SAFETY: all pointers are valid for the call.
    let status =
        unsafe { kastio_source_listen(&config(&src), &callbacks(source_rec), &raw mut source) };
    assert_eq!(status, KASTIO_OK, "{}", last_error());
    let port = stats(source).bound_port;
    let uri = CString::new(format!("cast://127.0.0.1:{port}?b=ws&s={SESSION_ID}")).unwrap();
    let mut sink = null_mut();
    // SAFETY: all pointers are valid for the call.
    let status = unsafe {
        kastio_sink_connect(
            uri.as_ptr(),
            &config(&snk),
            &callbacks(sink_rec),
            &raw mut sink,
        )
    };
    assert_eq!(status, KASTIO_OK, "{}", last_error());
    Pair { source, sink }
}

fn streaming(source_rec: &Recorder, sink_rec: &Recorder) -> Pair {
    let pair = connect_pair(source_rec, sink_rec, 1);
    sink_rec.wait_for("select", |l| !l.selects.is_empty());
    // SAFETY: sink is a live session.
    assert_eq!(unsafe { kastio_sink_ready(pair.sink, 1) }, KASTIO_OK);
    source_rec.wait_for("streaming", |l| l.states.contains(&KASTIO_STATE_STREAMING));
    pair
}

fn send(s: *mut kastio_session, kind: u8, flags: u8, track: u8, data: &[u8]) -> kastio_status {
    let frame = kastio_frame {
        struct_size: size_of::<kastio_frame>() as u32,
        r#type: kind,
        flags,
        track,
        pts_us: 1,
        data: data.as_ptr(),
        len: data.len(),
    };
    // SAFETY: s is a live session; frame and data are valid for the call.
    unsafe { kastio_send_frame(s, &raw const frame) }
}

#[test]
fn abi_version_should_be_zero_during_mvp() {
    assert_eq!(kastio_abi_version(), 0);
}

#[test]
fn listen_should_report_bound_port() {
    let rec = Recorder::default();
    let src = strings(1);
    let mut s = null_mut();
    // SAFETY: all pointers are valid for the call.
    unsafe { kastio_source_listen(&config(&src), &callbacks(&rec), &raw mut s) };
    let port = stats(s).bound_port;
    // SAFETY: s is a live session.
    unsafe { kastio_free(s) };
    assert_ne!(port, 0);
}

#[test]
fn sink_should_receive_select_json() {
    let (a, b) = (Recorder::default(), Recorder::default());
    let _pair = connect_pair(&a, &b, 1);
    b.wait_for("select", |l| !l.selects.is_empty());
    assert!(b.log.lock().unwrap().selects[0].contains(r#""t":"select""#));
}

#[test]
fn frames_should_reach_sink_callback() {
    let (a, b) = (Recorder::default(), Recorder::default());
    let pair = streaming(&a, &b);
    assert_eq!(
        send(
            pair.source,
            KASTIO_TYPE_VIDEO,
            KASTIO_FLAG_CONFIG,
            1,
            b"cfg"
        ),
        KASTIO_OK
    );
    assert_eq!(
        send(pair.source, KASTIO_TYPE_VIDEO, KASTIO_FLAG_KEY, 1, b"idr"),
        KASTIO_OK
    );
    b.wait_for("key frame", |l| l.frames.iter().any(|f| f.2 == b"idr"));
}

#[test]
fn streaming_source_should_get_keyframe_request() {
    let (a, b) = (Recorder::default(), Recorder::default());
    let _pair = streaming(&a, &b);
    a.wait_for("keyframe request", |l| l.keyframes.contains(&1));
}

#[test]
fn wrong_token_should_report_1001() {
    let (a, b) = (Recorder::default(), Recorder::default());
    let _pair = connect_pair(&a, &b, 2);
    a.wait_for("auth error", |l| l.errors.contains(&1001));
}

#[test]
fn close_should_end_both_sides() {
    let (a, b) = (Recorder::default(), Recorder::default());
    let pair = streaming(&a, &b);
    // SAFETY: source is a live session.
    assert_eq!(unsafe { kastio_close(pair.source) }, KASTIO_OK);
    b.wait_for("closed", |l| l.states.contains(&KASTIO_STATE_CLOSED));
}

#[test]
fn send_with_wrong_type_should_be_invalid() {
    let (a, b) = (Recorder::default(), Recorder::default());
    let pair = streaming(&a, &b);
    assert_eq!(
        send(pair.source, KASTIO_TYPE_AUDIO, 0, 1, b"x"),
        KASTIO_ERR_INVALID_ARG
    );
}

#[test]
fn send_before_config_should_be_state_error() {
    let (a, b) = (Recorder::default(), Recorder::default());
    let pair = streaming(&a, &b);
    assert_eq!(
        send(pair.source, KASTIO_TYPE_VIDEO, KASTIO_FLAG_KEY, 1, b"x"),
        KASTIO_ERR_STATE
    );
}

#[test]
fn null_config_should_be_invalid() {
    let rec = Recorder::default();
    let mut s = null_mut();
    // SAFETY: null config is part of what is being tested.
    let status = unsafe { kastio_source_listen(null(), &callbacks(&rec), &raw mut s) };
    assert_eq!(status, KASTIO_ERR_INVALID_ARG);
}

#[test]
fn failure_should_set_last_error() {
    let rec = Recorder::default();
    let mut s = null_mut();
    // SAFETY: null config is part of what is being tested.
    unsafe { kastio_source_listen(null(), &callbacks(&rec), &raw mut s) };
    assert!(last_error().contains("config"));
}

#[test]
fn malformed_session_id_should_be_auth_error() {
    let rec = Recorder::default();
    let mut src = strings(1);
    src.session = CString::new("XYZ").unwrap();
    let mut s = null_mut();
    // SAFETY: all pointers are valid for the call.
    let status = unsafe { kastio_source_listen(&config(&src), &callbacks(&rec), &raw mut s) };
    assert_eq!(status, KASTIO_ERR_AUTH);
}

#[test]
fn malformed_capabilities_should_be_invalid() {
    let rec = Recorder::default();
    let mut src = strings(1);
    src.caps = CString::new("{").unwrap();
    let mut s = null_mut();
    // SAFETY: all pointers are valid for the call.
    let status = unsafe { kastio_source_listen(&config(&src), &callbacks(&rec), &raw mut s) };
    assert_eq!(status, KASTIO_ERR_INVALID_ARG);
}

#[test]
fn struct_size_below_four_should_be_invalid() {
    let rec = Recorder::default();
    let src = strings(1);
    let mut cfg = config(&src);
    cfg.struct_size = 2;
    let mut s = null_mut();
    // SAFETY: all pointers are valid for the call.
    let status = unsafe { kastio_source_listen(&cfg, &callbacks(&rec), &raw mut s) };
    assert_eq!(status, KASTIO_ERR_INVALID_ARG);
}

#[test]
fn older_callbacks_struct_should_be_accepted() {
    let rec = Recorder::default();
    let src = strings(1);
    let mut cb = callbacks(&rec);
    // An older caller that only knew user_data and on_state.
    cb.struct_size = (size_of::<u32>() + 2 * size_of::<usize>()) as u32;
    let mut s = null_mut();
    // SAFETY: the struct holds at least struct_size bytes.
    let status = unsafe { kastio_source_listen(&config(&src), &cb, &raw mut s) };
    // SAFETY: s is a live session.
    unsafe { kastio_free(s) };
    assert_eq!(status, KASTIO_OK);
}

#[test]
fn bad_uri_should_be_io_error() {
    let rec = Recorder::default();
    let src = strings(1);
    let uri = CString::new("http://nope").unwrap();
    let mut s = null_mut();
    // SAFETY: all pointers are valid for the call.
    let status =
        unsafe { kastio_sink_connect(uri.as_ptr(), &config(&src), &callbacks(&rec), &raw mut s) };
    assert_eq!(status, KASTIO_ERR_IO);
}

#[test]
fn free_null_should_do_nothing() {
    // SAFETY: null is explicitly allowed.
    unsafe { kastio_free(null_mut()) };
}

#[test]
fn no_callback_should_fire_after_free() {
    let (a, b) = (Recorder::default(), Recorder::default());
    let mut pair = streaming(&a, &b);
    // SAFETY: source is live; nulling it keeps Pair::drop from freeing twice.
    unsafe { kastio_free(pair.source) };
    pair.source = null_mut();
    let before = a.log.lock().unwrap().states.len();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(a.log.lock().unwrap().states.len(), before);
}

#[test]
fn reselect_should_send_new_select_to_sink() {
    let (a, b) = (Recorder::default(), Recorder::default());
    let pair = streaming(&a, &b);
    let caps = CString::new(
        r#"{"video":[{"codec":"h264","profile":"high","maxWidth":1280,"maxHeight":720,"maxFps":30}],"audio":[]}"#,
    )
    .unwrap();
    // SAFETY: source is a live session and caps a valid string.
    let status = unsafe { kastio_source_reselect(pair.source, caps.as_ptr()) };
    assert_eq!(status, KASTIO_OK, "{}", last_error());
    b.wait_for("second select", |l| l.selects.len() == 2);
    assert!(b.log.lock().unwrap().selects[1].contains(r#""width":1280"#));
}

#[test]
fn reselect_should_refuse_bad_json() {
    let (a, b) = (Recorder::default(), Recorder::default());
    let pair = streaming(&a, &b);
    let caps = CString::new("not json").unwrap();
    // SAFETY: source is a live session and caps a valid string.
    let status = unsafe { kastio_source_reselect(pair.source, caps.as_ptr()) };
    assert_eq!(status, KASTIO_ERR_INVALID_ARG);
}

/// A source config for dialing a listening sink from Rust, the way the
/// desktop app reaches an iPad over USB.
fn rust_source_config() -> kastio_proto::Config {
    let src = strings(1);
    session_config(&config(&src), kastio_proto::Role::Source).unwrap()
}

#[test]
fn listening_sink_should_get_select_from_dialing_source() {
    let rec = Recorder::default();
    let snk = strings(1);
    let mut sink = null_mut();
    // SAFETY: all pointers are valid for the call.
    let status =
        unsafe { kastio_sink_listen(&config(&snk), &callbacks(&rec), true, &raw mut sink) };
    assert_eq!(status, KASTIO_OK, "{}", last_error());
    let port = stats(sink).bound_port;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let uri = format!("cast://127.0.0.1:{port}?b=ws&s={SESSION_ID}");
    let (_source, _events) = rt
        .block_on(kastio_transport::connect(&uri, rust_source_config()))
        .unwrap();
    // The source's session runs on `rt`; drive it until the select arrives.
    rt.block_on(async {
        for _ in 0..500 {
            if !rec.log.lock().unwrap().selects.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    // SAFETY: sink is a live session.
    unsafe { kastio_free(sink) };
    assert!(!rec.log.lock().unwrap().selects.is_empty());
}

#[test]
fn sink_ready_from_inside_on_select_should_reach_streaming() {
    let rec = Recorder::default();
    let snk = strings(1);
    let mut sink = null_mut();
    // SAFETY: all pointers are valid for the call.
    let status =
        unsafe { kastio_sink_listen(&config(&snk), &callbacks(&rec), true, &raw mut sink) };
    assert_eq!(status, KASTIO_OK, "{}", last_error());
    rec.ready_from_callback.store(sink, Ordering::Release);
    let port = stats(sink).bound_port;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let uri = format!("cast://127.0.0.1:{port}?b=ws&s={SESSION_ID}");
    let _source = rt
        .block_on(kastio_transport::connect(&uri, rust_source_config()))
        .unwrap();
    // The source runs on `rt`; drive it until the sink streams.
    rt.block_on(async {
        for _ in 0..500 {
            if rec
                .log
                .lock()
                .unwrap()
                .states
                .contains(&KASTIO_STATE_STREAMING)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    rec.wait_for("streaming", |l| l.states.contains(&KASTIO_STATE_STREAMING));
    let statuses = rec.log.lock().unwrap().ready_statuses.clone();
    // SAFETY: sink is a live session.
    unsafe { kastio_free(sink) };
    assert_eq!(statuses, vec![KASTIO_OK]);
}

#[test]
fn sink_report_should_reach_source_stats() {
    let (a, b) = (Recorder::default(), Recorder::default());
    let pair = streaming(&a, &b);
    // SAFETY: sink is a live session.
    let status = unsafe { kastio_sink_report(pair.sink, 45, 3, 123) };
    assert_eq!(status, KASTIO_OK);
    let mut latency = 0;
    for _ in 0..500 {
        latency = stats(pair.source).latency_ms;
        if latency == 123 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(latency, 123);
}

#[test]
fn sink_report_on_null_session_should_be_invalid_arg() {
    // SAFETY: null is allowed and refused.
    let status = unsafe { kastio_sink_report(null_mut(), 0, 0, 0) };
    assert_eq!(status, KASTIO_ERR_INVALID_ARG);
}

#[test]
fn send_input_should_refuse_a_null_session() {
    // SAFETY: a null session is allowed and refused.
    let status = unsafe { kastio_send_input(null_mut(), KASTIO_INPUT_MOVE, 0, 0, 0, 0, 0) };
    assert_eq!(status, KASTIO_ERR_INVALID_ARG);
}

#[test]
fn pointer_should_read_every_kind_and_refuse_unknown_ones() {
    use kastio_proto::{Button, PointerKind};
    let press = convert::pointer(KASTIO_INPUT_PRESS, KASTIO_BUTTON_SECONDARY, 1, 2, 0, 0);
    assert_eq!(
        press.map(|p| (p.kind, p.x, p.y)),
        Some((PointerKind::Press(Button::Secondary), 1, 2))
    );
    let scroll = convert::pointer(KASTIO_INPUT_SCROLL, 0, 0, 0, -3, 40);
    assert_eq!(
        scroll.map(|p| p.kind),
        Some(PointerKind::Scroll { dx: -3, dy: 40 })
    );
    assert_eq!(convert::pointer(9, 0, 0, 0, 0, 0), None);
    assert_eq!(convert::pointer(KASTIO_INPUT_PRESS, 0, 0, 0, 0, 0), None);
}
