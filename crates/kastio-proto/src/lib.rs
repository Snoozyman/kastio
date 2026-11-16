// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sans-I/O core of the Kastio cast transport protocol.
//!
//! This crate turns received bytes and the current time into events. It never
//! opens a socket, spawns a thread, reads a clock or draws random numbers;
//! callers pass time and nonces in. It must compile for
//! `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

pub mod wire;

pub use wire::{Flags, HEADER_LEN, Header, MAX_MESSAGE_LEN, MessageType, WireError};

/// Protocol version this core implements, as sent in `hello`.
pub const PROTOCOL_VERSION: &str = "0.1";
