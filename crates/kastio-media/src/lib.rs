// SPDX-License-Identifier: MIT OR Apache-2.0

//! Media helpers every sink needs: Annex B to length-prefixed NAL units, the
//! `avcC` and `esds` decoder configurations, and a fragmented MP4 writer for
//! MSE or files. No I/O; compiles for `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

pub mod aac;
pub mod adts;
pub mod annexb;
pub mod avc;
pub mod mp4;
mod mux;

pub use mux::Muxer;

/// Malformed media input.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MediaError {
    /// The H.264 configuration lacks an SPS or PPS.
    #[error("H.264 configuration needs an SPS and a PPS")]
    NoParameterSets,
    /// The SPS is shorter than its fixed header.
    #[error("SPS is too short")]
    ShortSps,
    /// The AudioSpecificConfig cannot be read.
    #[error("malformed AudioSpecificConfig")]
    BadAudioConfig,
    /// The track id is not one the muxer was built with.
    #[error("unknown track {0}")]
    UnknownTrack(u32),
    /// A NAL unit or sample does not fit the 32-bit size fields.
    #[error("sample too large")]
    TooLarge,
}
