// SPDX-License-Identifier: MIT OR Apache-2.0

//! Delivers session events to the C callbacks on the session thread.

use std::ffi::{CString, c_char};
use std::mem::size_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kastio_proto::session::CloseReason;
use kastio_proto::{Control, Event, State};

use crate::{
    KASTIO_LOCAL_CARRIER_CLOSED, KASTIO_LOCAL_SILENCE, KASTIO_STATE_AUTHENTICATING,
    KASTIO_STATE_CLOSED, KASTIO_STATE_CONNECTED, KASTIO_STATE_NEGOTIATING, KASTIO_STATE_STREAMING,
    kastio_callbacks, kastio_frame,
};

/// Stops callbacks once `kastio_free` has begun.
#[derive(Debug, Clone, Default)]
pub(crate) struct Shutdown(Arc<AtomicBool>);

impl Shutdown {
    pub(crate) fn suppress(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn suppressed(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Owns the callbacks on the session thread.
pub(crate) struct Dispatcher {
    cb: kastio_callbacks,
    shutdown: Shutdown,
}

// SAFETY: the API contract says callbacks fire on a library-owned thread, so
// the caller promises that its function pointers and user_data may be used
// there. Dispatcher is moved to that one thread and used only from it.
unsafe impl Send for Dispatcher {}

impl Dispatcher {
    pub(crate) fn new(cb: kastio_callbacks) -> Self {
        Self {
            cb,
            shutdown: Shutdown::default(),
        }
    }

    pub(crate) fn shutdown(&self) -> Shutdown {
        self.shutdown.clone()
    }

    pub(crate) async fn run(self, mut events: kastio_transport::Events) {
        while let Some(event) = events.recv().await {
            if self.shutdown.suppressed() {
                return;
            }
            self.dispatch(event);
        }
    }

    fn dispatch(&self, event: Event) {
        let user = self.cb.user_data;
        match event {
            Event::StateChanged(state) => {
                if let Some(f) = self.cb.on_state {
                    // SAFETY: f and user_data come from the caller, who
                    // guarantees they are valid on this thread.
                    unsafe { f(user, state_code(state)) };
                }
            }
            Event::Frame {
                header,
                payload,
                render_at,
            } => {
                if let Some(f) = self.cb.on_frame {
                    let frame = kastio_frame {
                        struct_size: u32::try_from(size_of::<kastio_frame>()).unwrap_or(0),
                        r#type: header.kind.to_byte(),
                        flags: header.flags.bits(),
                        track: header.track,
                        pts_us: header.pts,
                        data: payload.as_ptr(),
                        len: payload.len(),
                    };
                    let at = render_at.map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(0));
                    // SAFETY: as above; frame and payload outlive the call.
                    unsafe { f(user, &raw const frame, at) };
                }
            }
            Event::KeyframeRequest { track } => {
                if let Some(f) = self.cb.on_keyframe_request {
                    // SAFETY: as above.
                    unsafe { f(user, track) };
                }
            }
            Event::Bitrate {
                track,
                bits_per_second,
            } => {
                if let Some(f) = self.cb.on_bitrate {
                    // SAFETY: as above.
                    unsafe { f(user, track, bits_per_second) };
                }
            }
            Event::Select(select) => {
                if let Some(f) = self.cb.on_select {
                    let json = Control::Select(select)
                        .to_json()
                        .ok()
                        .and_then(|j| CString::new(j).ok())
                        .unwrap_or_default();
                    // SAFETY: as above; json outlives the call.
                    unsafe { f(user, json.as_ptr()) };
                }
            }
            Event::PeerError(error) => {
                self.error(
                    i32::try_from(error.code).unwrap_or(i32::MAX),
                    &error.message,
                );
            }
            Event::Closed(reason) => match reason {
                CloseReason::LocalError(e) | CloseReason::PeerError(e) => {
                    self.error(i32::try_from(e.code).unwrap_or(i32::MAX), &e.message);
                }
                CloseReason::Silence => self.error(KASTIO_LOCAL_SILENCE, "peer silent for 3 s"),
                CloseReason::CarrierClosed => {
                    self.error(KASTIO_LOCAL_CARRIER_CLOSED, "connection closed without bye");
                }
                CloseReason::PeerBye(_) | CloseReason::LocalClose => {}
            },
            // C sources do not list the input feature, so never get Input.
            Event::PeerHello { .. } | Event::Stats(_) | Event::Input(_) => {}
        }
    }

    fn error(&self, code: i32, message: &str) {
        if let Some(f) = self.cb.on_error {
            let text = CString::new(message.replace('\0', " ")).unwrap_or_default();
            let ptr: *const c_char = text.as_ptr();
            // SAFETY: as in dispatch; text outlives the call.
            unsafe { f(self.cb.user_data, code, ptr) };
        }
    }
}

const fn state_code(state: State) -> i32 {
    match state {
        State::Connected => KASTIO_STATE_CONNECTED,
        State::Authenticating => KASTIO_STATE_AUTHENTICATING,
        State::Negotiating => KASTIO_STATE_NEGOTIATING,
        State::Streaming => KASTIO_STATE_STREAMING,
        State::Closed => KASTIO_STATE_CLOSED,
    }
}
