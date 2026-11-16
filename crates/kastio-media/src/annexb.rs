// SPDX-License-Identifier: MIT OR Apache-2.0

//! H.264 Annex B byte streams.

use crate::MediaError;

/// NAL unit type of a sequence parameter set.
pub const NAL_SPS: u8 = 7;
/// NAL unit type of a picture parameter set.
pub const NAL_PPS: u8 = 8;
/// NAL unit type of an IDR slice.
pub const NAL_IDR: u8 = 5;

/// Splits an Annex B stream into NAL units, without start codes.
pub fn nal_units(stream: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = skip_start_code(stream);
    core::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = find_start_code(rest).unwrap_or(rest.len());
        let (unit, tail) = rest.split_at(end);
        rest = skip_start_code(tail);
        // A 4-byte start code leaves its leading zero on the previous unit.
        let unit = unit.strip_suffix(&[0]).unwrap_or(unit);
        Some(unit)
    })
    .filter(|u| !u.is_empty())
}

/// The `nal_unit_type` of a NAL unit.
#[must_use]
pub fn nal_type(unit: &[u8]) -> Option<u8> {
    unit.first().map(|b| b & 0x1f)
}

/// Rewrites an Annex B access unit with 4-byte big-endian lengths, as MP4
/// samples need.
///
/// # Errors
///
/// Returns [`MediaError::TooLarge`] if a NAL unit exceeds 4 GiB.
pub fn to_length_prefixed(stream: &[u8]) -> Result<Vec<u8>, MediaError> {
    let mut out = Vec::with_capacity(stream.len() + 16);
    for unit in nal_units(stream) {
        let len = u32::try_from(unit.len()).map_err(|_| MediaError::TooLarge)?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(unit);
    }
    Ok(out)
}

/// The first SPS and PPS in an Annex B stream.
#[must_use]
pub fn parameter_sets(stream: &[u8]) -> Option<(&[u8], &[u8])> {
    let sps = nal_units(stream).find(|u| nal_type(u) == Some(NAL_SPS))?;
    let pps = nal_units(stream).find(|u| nal_type(u) == Some(NAL_PPS))?;
    Some((sps, pps))
}

/// Splits an Annex B elementary stream into access units, each with 4-byte
/// start codes. A unit starts at an SEI, SPS or PPS, or at a slice once the
/// current unit already holds one. Enough for streams without B-frames.
#[must_use]
pub fn access_units(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut units: Vec<Vec<u8>> = Vec::new();
    let mut has_slice = false;
    for nal in nal_units(stream) {
        let kind = nal_type(nal).unwrap_or(0);
        let is_slice = matches!(kind, 1 | NAL_IDR);
        if units.is_empty() || (has_slice && (matches!(kind, 6..=8) || is_slice)) {
            units.push(Vec::new());
            has_slice = false;
        }
        if let Some(unit) = units.last_mut() {
            unit.extend_from_slice(&[0, 0, 0, 1]);
            unit.extend_from_slice(nal);
        }
        has_slice |= is_slice;
    }
    units
}

/// True if the access unit holds an IDR slice.
#[must_use]
pub fn is_idr(unit: &[u8]) -> bool {
    nal_units(unit).any(|n| nal_type(n) == Some(NAL_IDR))
}

fn find_start_code(data: &[u8]) -> Option<usize> {
    data.windows(3).position(|w| w == [0, 0, 1])
}

fn skip_start_code(data: &[u8]) -> &[u8] {
    match find_start_code(data) {
        Some(i) if data[..i].iter().all(|&b| b == 0) => &data[i + 3..],
        _ => data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nal_units_should_split_on_three_and_four_byte_codes() {
        let stream = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4,
        ];
        let units: Vec<_> = nal_units(&stream).collect();
        assert_eq!(units, [&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 4]]);
    }

    #[test]
    fn nal_units_should_yield_nothing_for_empty_input() {
        assert_eq!(nal_units(&[]).count(), 0);
    }

    #[test]
    fn to_length_prefixed_should_replace_start_codes() {
        let stream = [0, 0, 0, 1, 0x65, 9, 9, 0, 0, 1, 0x41, 7];
        assert_eq!(
            to_length_prefixed(&stream).unwrap(),
            [0, 0, 0, 3, 0x65, 9, 9, 0, 0, 0, 2, 0x41, 7]
        );
    }

    #[test]
    fn parameter_sets_should_find_sps_and_pps() {
        let stream = [0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3];
        assert_eq!(
            parameter_sets(&stream),
            Some((&[0x67, 1][..], &[0x68, 2][..]))
        );
    }

    #[test]
    fn access_units_should_start_new_unit_at_next_slice() {
        let stream = [
            0, 0, 1, 0x67, 1, 0, 0, 1, 0x65, 2, 0, 0, 1, 0x41, 3, 0, 0, 1, 0x41, 4,
        ];
        assert_eq!(access_units(&stream).len(), 3);
    }

    #[test]
    fn is_idr_should_find_idr_slice() {
        assert!(is_idr(&[0, 0, 1, 0x67, 1, 0, 0, 1, 0x65, 2]));
    }

    #[test]
    fn parameter_sets_should_need_both() {
        assert_eq!(parameter_sets(&[0, 0, 1, 0x67, 1]), None);
    }
}
