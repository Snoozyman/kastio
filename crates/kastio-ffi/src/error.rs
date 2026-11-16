// SPDX-License-Identifier: MIT OR Apache-2.0

//! The thread-local last error message.

use std::cell::RefCell;
use std::ffi::{CString, c_char};
use std::panic::catch_unwind;

use crate::kastio_status;

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
}

/// Records `message` as this thread's last error.
pub(crate) fn set_last_error(message: &str) {
    let text = CString::new(message.replace('\0', " ")).unwrap_or_default();
    LAST_ERROR.with(|e| *e.borrow_mut() = text);
}

/// Records `message` and returns `status`.
pub(crate) fn fail(status: kastio_status, message: &str) -> kastio_status {
    set_last_error(message);
    status
}

/// Returns a readable message for the last failed call on this thread, or an
/// empty string. Valid until the next call into the library on this thread.
// SAFETY: unique kastio_ prefix, see kastio_abi_version.
#[unsafe(no_mangle)]
pub extern "C" fn kastio_last_error() -> *const c_char {
    static EMPTY: &[u8; 1] = b"\0";
    catch_unwind(|| LAST_ERROR.with(|e| e.borrow().as_ptr()))
        .unwrap_or_else(|_| EMPTY.as_ptr().cast())
}
