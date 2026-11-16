// SPDX-License-Identifier: MIT OR Apache-2.0

//! ADTS, the self-framing AAC format that tools such as ffmpeg write.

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

#[cfg(test)]
mod tests {
    use super::*;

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
