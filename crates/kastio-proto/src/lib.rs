// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sans-I/O core of the Kastio cast transport protocol.
//!
//! This crate turns received bytes and the current time into events. It never
//! opens a socket, spawns a thread or reads a clock; callers pass time in.
//! It must compile for `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

/// Protocol version this core implements, as sent in `hello`.
pub const PROTOCOL_VERSION: &str = "0.1";

/// Size in bytes of the fixed header in front of every message.
pub const HEADER_LEN: usize = 16;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_version_should_be_major_dot_minor() {
        assert_eq!(PROTOCOL_VERSION.split('.').count(), 2);
    }
}
