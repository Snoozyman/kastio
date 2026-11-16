// SPDX-License-Identifier: MIT OR Apache-2.0

//! The header parser must never panic, and must invert encode.

#![no_main]

use kastio_proto::{Header, wire::encode_message};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok((header, payload)) = Header::decode(data) {
        let mut again = encode_message(&header, payload).expect("parsed message re-encodes");
        // The reserved byte is ignored on receipt and written as zero.
        again[3] = data[3];
        assert_eq!(again, data);
    }
});
