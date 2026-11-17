// SPDX-License-Identifier: MIT OR Apache-2.0

//! ADTS, the self-framing AAC format that tools such as ffmpeg write.

use crate::MediaError;

/// Raw AAC frames and the AudioSpecificConfig from an ADTS stream. Stops at
/// the first malformed header.
#[must_use]
pub fn frames(stream: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut out = Vec::new();
    let mut asc = Vec::new();
    let mut pos = 0;
    while let Some(h) = stream.get(pos..pos + 7) {
        if h[0] != 0xff || h[1] & 0xf0 != 0xf0 {
            break;
        }
        let header = if h[1] & 1 == 1 { 7 } else { 9 };
        let len = (usize::from(h[3] & 3) << 11) | (usize::from(h[4]) << 3) | usize::from(h[5] >> 5);
        let Some(frame) = stream.get(pos + header..pos + len) else {
            break;
        };
        if asc.is_empty() {
            let object = u16::from((h[2] >> 6) + 1);
            let rate = u16::from((h[2] >> 2) & 0xf);
            let channels = u16::from(((h[2] & 1) << 2) | (h[3] >> 6));
            asc = ((object << 11) | (rate << 7) | (channels << 3))
                .to_be_bytes()
                .to_vec();
        }
        out.push(frame.to_vec());
        pos += len;
    }
    (asc, out)
}

/// A 7-byte ADTS header (no CRC) for one raw AAC frame of `payload_len`
/// bytes, with the object type, rate and channels of the AudioSpecificConfig
/// `asc`. Lets a decoder that expects ADTS take frames sent raw.
///
/// # Errors
///
/// Returns [`MediaError::BadAudioConfig`] if `asc` is too short or describes
/// something ADTS cannot carry, and [`MediaError::TooLarge`] if the frame
/// does not fit ADTS's 13-bit length.
pub fn header(asc: &[u8], payload_len: usize) -> Result<[u8; 7], MediaError> {
    let [a, b, ..] = *asc else {
        return Err(MediaError::BadAudioConfig);
    };
    let object = a >> 3;
    let rate_index = ((a & 7) << 1) | (b >> 7);
    let channels = (b >> 3) & 0xf;
    // ADTS has two bits for the profile (object types 1 to 4) and no escape
    // for an explicit sample rate (index 15).
    if !(1..=4).contains(&object) || rate_index >= 13 || channels > 7 {
        return Err(MediaError::BadAudioConfig);
    }
    let len = payload_len + 7;
    if len > 0x1fff {
        return Err(MediaError::TooLarge);
    }
    let len = u16::try_from(len).map_err(|_| MediaError::TooLarge)?;
    Ok([
        0xff,
        0xf1,
        ((object - 1) << 6) | (rate_index << 2) | (channels >> 2),
        ((channels & 3) << 6) | u8::try_from(len >> 11).map_err(|_| MediaError::TooLarge)?,
        u8::try_from((len >> 3) & 0xff).map_err(|_| MediaError::TooLarge)?,
        (u8::try_from(len & 7).map_err(|_| MediaError::TooLarge)? << 5) | 0x1f,
        0xfc,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AAC-LC, 48 kHz, stereo.
    const ASC: [u8; 2] = [0x11, 0x90];

    #[test]
    fn header_should_round_trip_through_frames() {
        let payload = vec![7u8; 300];
        let mut stream = header(&ASC, payload.len()).unwrap().to_vec();
        stream.extend_from_slice(&payload);
        assert_eq!(frames(&stream), (ASC.to_vec(), vec![payload]));
    }

    #[test]
    fn header_should_reject_short_config() {
        assert_eq!(header(&[0x11], 10), Err(MediaError::BadAudioConfig));
    }

    #[test]
    fn header_should_reject_oversized_frame() {
        assert_eq!(header(&ASC, 9000), Err(MediaError::TooLarge));
    }

    #[test]
    fn frames_should_read_header_and_payload() {
        // AAC-LC, 48 kHz (index 3), stereo, frame length 9 (7 + 2 bytes).
        let stream = [0xff, 0xf1, 0x4c, 0x80, 0x01, 0x3f, 0xfc, 0xaa, 0xbb];
        assert_eq!(frames(&stream), (vec![0x11, 0x90], vec![vec![0xaa, 0xbb]]));
    }

    #[test]
    fn frames_should_stop_at_garbage() {
        assert_eq!(frames(&[1, 2, 3, 4, 5, 6, 7, 8]).1.len(), 0);
    }

    #[test]
    fn frames_should_stop_at_truncated_frame() {
        let stream = [0xff, 0xf1, 0x4c, 0x80, 0x01, 0x3f, 0xfc, 0xaa];
        assert_eq!(frames(&stream).1.len(), 0);
    }
}
