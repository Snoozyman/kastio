// SPDX-License-Identifier: MIT OR Apache-2.0

//! WebAssembly build of the Kastio protocol core, for the webOS receiver.
//!
//! JavaScript does all I/O: it feeds WebSocket messages and
//! `performance.now()` into a [`Sink`], sends what [`Sink::poll_transmit`]
//! returns, and appends what [`Sink::poll_video`] and [`Sink::poll_audio`]
//! return to MSE SourceBuffers. Events come out of [`Sink::poll_event`] as
//! small JSON objects.

#![forbid(unsafe_code)]

mod sink;

use wasm_bindgen::prelude::wasm_bindgen;

pub use sink::Sink;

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
