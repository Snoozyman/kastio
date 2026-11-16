// SPDX-License-Identifier: MIT OR Apache-2.0

//! The control parser must never panic, and anything it accepts must
//! survive an encode and parse round trip unchanged.

#![no_main]

use kastio_proto::Control;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(control) = Control::from_json(data) else {
        return;
    };
    if matches!(control, Control::Unknown(_)) {
        return;
    }
    let json = control.to_json().expect("parsed control re-encodes");
    let again = Control::from_json(&json).expect("re-encoded control parses");
    assert_eq!(again, control);
});
