// SPDX-License-Identifier: MIT OR Apache-2.0

//! The fixed 16-byte message header (spec: "Wire format").

use core::ops::BitOr;

/// Size in bytes of the header in front of every message.
pub const HEADER_LEN: usize = 16;

/// Largest message, header included, that may be sent or accepted.
pub const MAX_MESSAGE_LEN: usize = 4 * 1024 * 1024;

/// The `type` byte of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MessageType {
    /// `0x00`: a JSON control message.
    Control,
    /// `0x01`: one encoded video access unit.
    Video,
    /// `0x02`: one encoded audio frame.
    Audio,
    /// `0x03`: one pointer event from the sink (spec: "Input back-channel").
    Input,
    /// Any other value. Receivers skip these messages.
    Other(u8),
}

impl MessageType {
    /// Maps a `type` byte to its message type.
    #[must_use]
    pub const fn from_byte(byte: u8) -> Self {
        match byte {
            0x00 => Self::Control,
            0x01 => Self::Video,
            0x02 => Self::Audio,
            0x03 => Self::Input,
            other => Self::Other(other),
        }
    }

    /// Returns the `type` byte for this message type.
    #[must_use]
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::Control => 0x00,
            Self::Video => 0x01,
            Self::Audio => 0x02,
            Self::Input => 0x03,
            Self::Other(byte) => byte,
        }
    }
}

/// The `flags` byte. Reserved bits are carried unchanged and never checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Flags(u8);

impl Flags {
    /// No flags set.
    pub const NONE: Self = Self(0);
    /// Bit 0: the payload decodes without any earlier frame.
    pub const KEY: Self = Self(1 << 0);
    /// Bit 1: the payload is decoder configuration, not a frame.
    pub const CONFIG: Self = Self(1 << 1);
    /// Bit 2: no later frame depends on this one.
    pub const DISCARDABLE: Self = Self(1 << 2);

    /// Wraps a raw `flags` byte, keeping reserved bits as they are.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    /// Returns the raw `flags` byte.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Returns true if every bit of `other` is set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Flags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// A decoded message header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Header {
    /// What the payload is.
    pub kind: MessageType,
    /// KEY, CONFIG and DISCARDABLE bits.
    pub flags: Flags,
    /// Track number assigned in `select`; zero for control.
    pub track: u8,
    /// Per-track counter, wrapping at 2^32.
    pub seq: u32,
    /// Presentation time in microseconds on the source media clock.
    pub pts: u64,
}

/// A message that cannot be framed or parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    /// Fewer bytes than a header.
    #[error("message of {len} bytes is shorter than the {HEADER_LEN}-byte header")]
    Truncated {
        /// Length of the received message.
        len: usize,
    },
    /// More bytes than [`MAX_MESSAGE_LEN`].
    #[error("message of {len} bytes exceeds the {MAX_MESSAGE_LEN}-byte limit")]
    Oversized {
        /// Length of the message.
        len: usize,
    },
}

impl Header {
    /// A control message header: track, seq and pts are zero.
    #[must_use]
    pub const fn control() -> Self {
        Self {
            kind: MessageType::Control,
            flags: Flags::NONE,
            track: 0,
            seq: 0,
            pts: 0,
        }
    }

    /// Encodes the header into its 16 wire bytes. The reserved byte is zero.
    #[must_use]
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0] = self.kind.to_byte();
        out[1] = self.flags.bits();
        out[2] = self.track;
        out[4..8].copy_from_slice(&self.seq.to_be_bytes());
        out[8..16].copy_from_slice(&self.pts.to_be_bytes());
        out
    }

    /// Splits a whole message into its header and payload.
    ///
    /// # Errors
    ///
    /// Returns [`WireError`] if the message is shorter than a header or longer
    /// than [`MAX_MESSAGE_LEN`].
    pub fn decode(message: &[u8]) -> Result<(Self, &[u8]), WireError> {
        let len = message.len();
        if len > MAX_MESSAGE_LEN {
            return Err(WireError::Oversized { len });
        }
        let (Some(head), Some(payload)) = (
            message.first_chunk::<HEADER_LEN>(),
            message.get(HEADER_LEN..),
        ) else {
            return Err(WireError::Truncated { len });
        };
        let [kind, flags, track, _reserved, s0, s1, s2, s3, p @ ..] = *head;
        let header = Self {
            kind: MessageType::from_byte(kind),
            flags: Flags::from_bits(flags),
            track,
            seq: u32::from_be_bytes([s0, s1, s2, s3]),
            pts: u64::from_be_bytes(p),
        };
        Ok((header, payload))
    }
}

/// Builds a whole message from a header and payload.
///
/// # Errors
///
/// Returns [`WireError::Oversized`] if the result would exceed
/// [`MAX_MESSAGE_LEN`].
pub fn encode_message(header: &Header, payload: &[u8]) -> Result<Vec<u8>, WireError> {
    let len = HEADER_LEN.saturating_add(payload.len());
    if len > MAX_MESSAGE_LEN {
        return Err(WireError::Oversized { len });
    }
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(payload);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn sample() -> Header {
        Header {
            kind: MessageType::Video,
            flags: Flags::KEY | Flags::CONFIG,
            track: 1,
            seq: 0x0102_0304,
            pts: 0x1122_3344_5566_7788,
        }
    }

    #[test]
    fn encode_should_lay_out_fields_big_endian() {
        let expected = [
            0x01, 0x03, 0x01, 0x00, 0x01, 0x02, 0x03, 0x04, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66,
            0x77, 0x88,
        ];
        assert_eq!(sample().encode(), expected);
    }

    #[test]
    fn decode_should_ignore_reserved_byte() {
        let mut bytes = sample().encode();
        bytes[3] = 0xff;
        assert_eq!(Header::decode(&bytes).unwrap().0, sample());
    }

    #[test]
    fn decode_should_keep_reserved_flag_bits() {
        let mut bytes = sample().encode();
        bytes[1] = 0b1000_0001;
        assert_eq!(Header::decode(&bytes).unwrap().0.flags.bits(), 0b1000_0001);
    }

    #[test]
    fn decode_should_return_payload_after_header() {
        let message = encode_message(&sample(), b"abc").unwrap();
        assert_eq!(Header::decode(&message).unwrap().1, b"abc");
    }

    #[test]
    fn decode_should_accept_header_without_payload() {
        assert!(Header::decode(&sample().encode()).unwrap().1.is_empty());
    }

    #[test]
    fn decode_should_reject_short_message() {
        assert_eq!(
            Header::decode(&[0; 15]),
            Err(WireError::Truncated { len: 15 })
        );
    }

    #[test]
    fn decode_should_reject_oversized_message() {
        let message = vec![0; MAX_MESSAGE_LEN + 1];
        assert_eq!(
            Header::decode(&message),
            Err(WireError::Oversized {
                len: MAX_MESSAGE_LEN + 1
            })
        );
    }

    #[test]
    fn encode_message_should_reject_oversized_payload() {
        let payload = vec![0; MAX_MESSAGE_LEN - HEADER_LEN + 1];
        assert!(encode_message(&sample(), &payload).is_err());
    }

    #[test]
    fn encode_message_should_accept_largest_payload() {
        let payload = vec![0; MAX_MESSAGE_LEN - HEADER_LEN];
        assert!(encode_message(&sample(), &payload).is_ok());
    }

    #[test]
    fn message_type_should_map_unknown_bytes_to_other() {
        assert_eq!(MessageType::from_byte(0x80), MessageType::Other(0x80));
    }

    #[test]
    fn flags_contains_should_require_every_bit() {
        assert!(!Flags::KEY.contains(Flags::KEY | Flags::CONFIG));
    }

    proptest! {
        #[test]
        fn decode_should_invert_encode(
            kind in any::<u8>(), flags in any::<u8>(), track in any::<u8>(),
            seq in any::<u32>(), pts in any::<u64>(),
            payload in proptest::collection::vec(any::<u8>(), 0..64),
        ) {
            let header = Header {
                kind: MessageType::from_byte(kind),
                flags: Flags::from_bits(flags),
                track, seq, pts,
            };
            let message = encode_message(&header, &payload).unwrap();
            prop_assert_eq!(Header::decode(&message).unwrap(), (header, payload.as_slice()));
        }

        #[test]
        fn decode_should_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..64)) {
            let _ = Header::decode(&bytes);
        }
    }
}
