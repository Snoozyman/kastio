// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `avcC` AVCDecoderConfigurationRecord (ISO/IEC 14496-15).

use crate::MediaError;

/// Builds `avcC` from one SPS and one PPS (NAL units without start codes).
///
/// For High profiles the record ends with the chroma and bit-depth fields;
/// they are written as 4:2:0 at 8 bits, which is what Android hardware
/// encoders produce for the MVP.
///
/// # Errors
///
/// Returns [`MediaError`] if the SPS is shorter than its header or a unit
/// exceeds 64 KiB.
pub fn decoder_config(sps: &[u8], pps: &[u8]) -> Result<Vec<u8>, MediaError> {
    let [_, profile, compatibility, level, ..] = *sps else {
        return Err(MediaError::ShortSps);
    };
    let sps_len = u16::try_from(sps.len()).map_err(|_| MediaError::TooLarge)?;
    let pps_len = u16::try_from(pps.len()).map_err(|_| MediaError::TooLarge)?;
    let mut out = vec![1, profile, compatibility, level, 0xff, 0xe1];
    out.extend_from_slice(&sps_len.to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1);
    out.extend_from_slice(&pps_len.to_be_bytes());
    out.extend_from_slice(pps);
    if matches!(profile, 100 | 110 | 122 | 144) {
        // chroma_format_idc 1, bit depths 8, no SPS extensions.
        out.extend_from_slice(&[0xfd, 0xf8, 0xf8, 0]);
    }
    Ok(out)
}

/// The RFC 6381 codec string, such as `avc1.640028`.
#[must_use]
pub fn codec_string(sps: &[u8]) -> Option<String> {
    let [_, profile, compatibility, level, ..] = *sps else {
        return None;
    };
    Some(format!("avc1.{profile:02x}{compatibility:02x}{level:02x}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: [u8; 5] = [0x67, 0x64, 0x00, 0x28, 0xac];
    const PPS: [u8; 2] = [0x68, 0xee];

    #[test]
    fn decoder_config_should_lay_out_record() {
        let expected = [
            1, 0x64, 0, 0x28, 0xff, 0xe1, 0, 5, 0x67, 0x64, 0, 0x28, 0xac, 1, 0, 2, 0x68, 0xee,
            0xfd, 0xf8, 0xf8, 0,
        ];
        assert_eq!(decoder_config(&SPS, &PPS).unwrap(), expected);
    }

    #[test]
    fn baseline_should_omit_high_profile_fields() {
        let sps = [0x67, 0x42, 0xc0, 0x1f];
        assert_eq!(
            decoder_config(&sps, &PPS).unwrap().len(),
            6 + 2 + 4 + 1 + 2 + 2
        );
    }

    #[test]
    fn short_sps_should_be_rejected() {
        assert_eq!(
            decoder_config(&[0x67, 0x64], &PPS),
            Err(MediaError::ShortSps)
        );
    }

    #[test]
    fn codec_string_should_use_profile_and_level() {
        assert_eq!(codec_string(&SPS).as_deref(), Some("avc1.640028"));
    }
}
