// SPDX-License-Identifier: MIT OR Apache-2.0

//! The input back-channel's payload (spec: "Input back-channel"): one
//! pointer event, which the sink sends and the source replays.

/// Bytes in an input payload.
pub const INPUT_LEN: usize = 10;

/// The largest position on either axis: the far edge of the picture.
pub const POSITION_MAX: u16 = u16::MAX;

/// What the pointer did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointerKind {
    /// Moved to the position.
    Move,
    /// A button went down at the position.
    Press(Button),
    /// A button came up at the position.
    Release(Button),
    /// Scrolled at the position, by `dx` and `dy` pixels of the picture.
    Scroll {
        /// Positive moves the view right.
        dx: i16,
        /// Positive moves the view down.
        dy: i16,
    },
}

/// A pointer button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    /// The main button: a left click.
    Primary,
    /// A right click.
    Secondary,
    /// A middle click.
    Middle,
}

impl Button {
    const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Primary),
            2 => Some(Self::Secondary),
            3 => Some(Self::Middle),
            _ => None,
        }
    }

    const fn to_byte(self) -> u8 {
        match self {
            Self::Primary => 1,
            Self::Secondary => 2,
            Self::Middle => 3,
        }
    }
}

/// One pointer event at a position in the picture, each axis from 0 to
/// [`POSITION_MAX`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pointer {
    /// What happened.
    pub kind: PointerKind,
    /// From the left edge (0) to the right edge ([`POSITION_MAX`]).
    pub x: u16,
    /// From the top edge (0) to the bottom edge ([`POSITION_MAX`]).
    pub y: u16,
}

impl Pointer {
    /// The 10-byte payload.
    #[must_use]
    pub fn encode(&self) -> [u8; INPUT_LEN] {
        let (kind, button, dx, dy) = match self.kind {
            PointerKind::Move => (1, 0, 0, 0),
            PointerKind::Press(b) => (2, b.to_byte(), 0, 0),
            PointerKind::Release(b) => (3, b.to_byte(), 0, 0),
            PointerKind::Scroll { dx, dy } => (4, 0, dx, dy),
        };
        let mut out = [0; INPUT_LEN];
        out[0] = kind;
        out[1] = button;
        out[2..4].copy_from_slice(&self.x.to_be_bytes());
        out[4..6].copy_from_slice(&self.y.to_be_bytes());
        out[6..8].copy_from_slice(&dx.to_be_bytes());
        out[8..10].copy_from_slice(&dy.to_be_bytes());
        out
    }

    /// Reads a payload; `None` for one that is too short or names a kind or
    /// button this version does not know. Bytes after the tenth are ignored.
    #[must_use]
    pub fn decode(payload: &[u8]) -> Option<Self> {
        let bytes: &[u8; INPUT_LEN] = payload.get(..INPUT_LEN)?.try_into().ok()?;
        let pair = |i: usize| [bytes[i], bytes[i + 1]];
        let kind = match bytes[0] {
            1 => PointerKind::Move,
            2 => PointerKind::Press(Button::from_byte(bytes[1])?),
            3 => PointerKind::Release(Button::from_byte(bytes[1])?),
            4 => PointerKind::Scroll {
                dx: i16::from_be_bytes(pair(6)),
                dy: i16::from_be_bytes(pair(8)),
            },
            _ => return None,
        };
        Some(Self {
            kind,
            x: u16::from_be_bytes(pair(2)),
            y: u16::from_be_bytes(pair(4)),
        })
    }

    /// The position in a picture of `width` x `height` pixels, each axis
    /// from 0 to one less than its size.
    #[must_use]
    pub fn position_in(&self, width: u32, height: u32) -> (u32, u32) {
        (scale(self.x, width), scale(self.y, height))
    }
}

/// Maps 0..=65535 onto 0..size, the last pixel included.
fn scale(value: u16, size: u32) -> u32 {
    let wide = u64::from(value) * u64::from(size) / (u64::from(POSITION_MAX) + 1);
    u32::try_from(wide).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_kind() -> [Pointer; 4] {
        let at = |kind| Pointer {
            kind,
            x: 0x1234,
            y: 0xFEDC,
        };
        [
            at(PointerKind::Move),
            at(PointerKind::Press(Button::Secondary)),
            at(PointerKind::Release(Button::Middle)),
            at(PointerKind::Scroll { dx: -120, dy: 7 }),
        ]
    }

    #[test]
    fn decode_should_read_back_every_kind() {
        for pointer in every_kind() {
            assert_eq!(Pointer::decode(&pointer.encode()), Some(pointer));
        }
    }

    #[test]
    fn encode_should_lay_out_fields_big_endian() {
        let scroll = every_kind()[3];
        assert_eq!(
            scroll.encode(),
            [4, 0, 0x12, 0x34, 0xFE, 0xDC, 0xFF, 0x88, 0x00, 0x07]
        );
    }

    #[test]
    fn decode_should_skip_a_short_payload() {
        assert_eq!(Pointer::decode(&[1, 0, 0, 0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn decode_should_skip_unknown_kinds_and_buttons() {
        assert_eq!(Pointer::decode(&[9, 0, 0, 0, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(Pointer::decode(&[2, 7, 0, 0, 0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn decode_should_ignore_bytes_after_the_tenth() {
        let mut long = every_kind()[0].encode().to_vec();
        long.extend([0xAA, 0xBB]);
        assert_eq!(Pointer::decode(&long), Some(every_kind()[0]));
    }

    #[test]
    fn position_in_should_span_the_whole_picture() {
        let at = |x, y| Pointer {
            kind: PointerKind::Move,
            x,
            y,
        };
        assert_eq!(at(0, 0).position_in(1920, 1080), (0, 0));
        assert_eq!(
            at(POSITION_MAX, POSITION_MAX).position_in(1920, 1080),
            (1919, 1079)
        );
        assert_eq!(at(32768, 32768).position_in(1920, 1080), (960, 540));
    }
}
