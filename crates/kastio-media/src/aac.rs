// SPDX-License-Identifier: MIT OR Apache-2.0

//! AAC AudioSpecificConfig.

use crate::MediaError;

const RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

/// What a sink needs from an AudioSpecificConfig.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioConfig {
    /// Audio object type; 2 is AAC-LC.
    pub object_type: u8,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Channel configuration (1 mono, 2 stereo).
    pub channels: u8,
}

impl AudioConfig {
    /// Reads the leading fields of an AudioSpecificConfig.
    ///
    /// # Errors
    ///
    /// Returns [`MediaError::BadAudioConfig`] if it is too short or uses a
    /// reserved rate index.
    pub fn parse(asc: &[u8]) -> Result<Self, MediaError> {
        let bits = |from: usize, count: usize| -> Option<u32> {
            (from..from + count).try_fold(0u32, |acc, i| {
                let byte = asc.get(i / 8)?;
                Some((acc << 1) | u32::from((byte >> (7 - i % 8)) & 1))
            })
        };
        let bad = || MediaError::BadAudioConfig;
        let object_type = u8::try_from(bits(0, 5).ok_or_else(bad)?).map_err(|_| bad())?;
        let index = bits(5, 4).ok_or_else(bad)?;
        let (sample_rate, next) = if index == 15 {
            (bits(9, 24).ok_or_else(bad)?, 33)
        } else {
            let i = usize::try_from(index).map_err(|_| bad())?;
            (*RATES.get(i).ok_or_else(bad)?, 9)
        };
        let channels = u8::try_from(bits(next, 4).ok_or_else(bad)?).map_err(|_| bad())?;
        Ok(Self {
            object_type,
            sample_rate,
            channels,
        })
    }

    /// The RFC 6381 codec string, such as `mp4a.40.2`.
    #[must_use]
    pub fn codec_string(&self) -> String {
        format!("mp4a.40.{}", self.object_type)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_should_read_aac_lc_48k_stereo() {
        let config = AudioConfig::parse(&[0x11, 0x90]).unwrap();
        assert_eq!(
            config,
            AudioConfig {
                object_type: 2,
                sample_rate: 48_000,
                channels: 2
            }
        );
    }

    #[test]
    fn parse_should_read_explicit_rate() {
        // AAC-LC, index 15, rate 0x00bb80 (48000), stereo.
        let asc = [0x17, 0x80, 0x5d, 0xc0, 0x20];
        assert_eq!(AudioConfig::parse(&asc).unwrap().sample_rate, 48_000);
    }

    #[test]
    fn parse_should_reject_reserved_rate_index() {
        assert_eq!(
            AudioConfig::parse(&[0x16, 0x90]),
            Err(MediaError::BadAudioConfig)
        );
    }

    #[test]
    fn parse_should_reject_short_input() {
        assert_eq!(AudioConfig::parse(&[0x11]), Err(MediaError::BadAudioConfig));
    }

    #[test]
    fn codec_string_should_name_object_type() {
        assert_eq!(
            AudioConfig::parse(&[0x11, 0x90]).unwrap().codec_string(),
            "mp4a.40.2"
        );
    }
}
