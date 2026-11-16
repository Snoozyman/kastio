// SPDX-License-Identifier: MIT OR Apache-2.0

//! WebAssembly build of the Kastio protocol core, for the webOS receiver.
//!
//! JavaScript does all I/O and feeds bytes and timestamps into the core.

#![forbid(unsafe_code)]

use wasm_bindgen::prelude::wasm_bindgen;

/// Returns the protocol version the core implements, such as `"0.1"`.
#[wasm_bindgen(js_name = protocolVersion)]
#[must_use]
pub fn protocol_version() -> String {
    kastio_proto::PROTOCOL_VERSION.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_should_match_core() {
        assert_eq!(protocol_version(), kastio_proto::PROTOCOL_VERSION);
    }
}
