// SPDX-License-Identifier: MIT OR Apache-2.0

//! How a Kastio sink is found and started: it answers SSDP searches on the
//! local network and takes the launch parameters by HTTP POST, the role an LG
//! TV's built-in second-screen service and SSAP launch play for the TV
//! receivers. Bootstrap only; the wire protocol is in `kastio-proto`.

pub mod announce;

/// What can go wrong while announcing or serving the launch handshake.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A socket call failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A peer sent an HTTP request this server does not accept.
    #[error("bad request: {0}")]
    BadRequest(&'static str),
}

/// Result with this crate's [`Error`].
pub type Result<T = ()> = std::result::Result<T, Error>;
