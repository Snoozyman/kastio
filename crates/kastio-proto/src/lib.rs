// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sans-I/O core of the Kastio cast transport protocol.
//!
//! This crate turns received bytes and the current time into events. It never
//! opens a socket, spawns a thread, reads a clock or draws random numbers;
//! callers pass time and nonces in. It must compile for
//! `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

pub mod auth;
pub mod congestion;
pub mod control;
pub mod input;
pub mod negotiate;
pub mod session;
pub mod wire;

pub use auth::{AuthError, Nonce, SessionId, Token, Transcript, usb_session, usb_token};
pub use control::{Control, ControlError};
pub use input::{Button, Pointer, PointerKind};
pub use session::{CloseReason, Config, Event, Session, State};
pub use wire::{Flags, HEADER_LEN, Header, MAX_MESSAGE_LEN, MessageType, WireError};

/// Protocol version this core implements, as sent in `hello`.
pub const PROTOCOL_VERSION: &str = "0.1";

/// Which way media flows from this endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Captures and encodes media.
    Source,
    /// Decodes and renders media.
    Sink,
}

impl Role {
    /// Returns the other role.
    #[must_use]
    pub const fn peer(self) -> Self {
        match self {
            Self::Source => Self::Sink,
            Self::Sink => Self::Source,
        }
    }
}
