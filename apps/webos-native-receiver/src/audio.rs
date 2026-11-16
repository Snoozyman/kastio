// SPDX-License-Identifier: GPL-3.0-or-later

//! AAC-LC to 16-bit PCM. NDL DirectMedia 2 (webOS 5 and later) takes PCM,
//! MP3 or Opus but not AAC, so the receiver decodes in software.

use symphonia_codec_aac::AacDecoder as SymphoniaAac;
use symphonia_core::codecs::audio::well_known::CODEC_ID_AAC;
use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration, Timestamp};

/// Samples per channel in one AAC-LC frame.
pub const FRAME_SAMPLES: u64 = 1024;

/// Decodes raw AAC-LC frames (no ADTS) described by an AudioSpecificConfig.
pub struct AacDecoder {
    inner: SymphoniaAac,
    pcm: Vec<i16>,
}

impl AacDecoder {
    /// A decoder for the stream the AudioSpecificConfig describes.
    ///
    /// # Errors
    ///
    /// Returns the decoder's message if the configuration is not plain
    /// AAC-LC with at most two channels.
    pub fn new(asc: &[u8]) -> Result<Self, String> {
        let mut params = AudioCodecParameters::new();
        params.for_codec(CODEC_ID_AAC).with_extra_data(asc.into());
        let inner = SymphoniaAac::try_new(&params, &AudioDecoderOptions::default())
            .map_err(|e| e.to_string())?;
        Ok(Self {
            inner,
            pcm: Vec::new(),
        })
    }

    /// Decodes one frame into interleaved signed 16-bit samples.
    ///
    /// # Errors
    ///
    /// Returns the decoder's message for a frame it cannot decode; the next
    /// frame may still decode.
    pub fn decode(&mut self, frame: &[u8]) -> Result<&[i16], String> {
        let packet = PacketRef::new(0, Timestamp::ZERO, Duration::from(FRAME_SAMPLES), frame);
        let decoded = self.inner.decode_ref(&packet).map_err(|e| e.to_string())?;
        self.pcm.clear();
        decoded.copy_to_vec_interleaved(&mut self.pcm);
        Ok(&self.pcm)
    }
}

/// Little-endian bytes of interleaved samples, as NDL's S16LE expects.
#[must_use]
pub fn to_s16le(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Vec<u8>, Vec<Vec<u8>>) {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/kastio-media/tests/fixtures/clip.aac"
        );
        kastio_media::adts::frames(&std::fs::read(path).unwrap())
    }

    #[test]
    fn decoder_should_accept_aac_lc_48k_stereo() {
        assert!(AacDecoder::new(&[0x11, 0x90]).is_ok());
    }

    #[test]
    fn decode_should_give_1024_stereo_frames() {
        let (asc, frames) = fixture();
        let mut decoder = AacDecoder::new(&asc).unwrap();
        assert_eq!(decoder.decode(&frames[1]).unwrap().len(), 2048);
    }

    #[test]
    fn decoded_sine_should_not_be_silent() {
        let (asc, frames) = fixture();
        let mut decoder = AacDecoder::new(&asc).unwrap();
        let peak = frames
            .iter()
            .take(10)
            .filter_map(|f| {
                decoder
                    .decode(f)
                    .ok()
                    .map(|s| s.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0))
            })
            .max()
            .unwrap();
        assert!(peak > 1000, "peak {peak}");
    }

    #[test]
    fn garbage_should_not_panic() {
        let mut decoder = AacDecoder::new(&[0x11, 0x90]).unwrap();
        for len in [0, 1, 7, 300] {
            let _ = decoder.decode(&vec![0xa5; len]);
        }
    }

    #[test]
    fn to_s16le_should_write_little_endian() {
        assert_eq!(to_s16le(&[0x0102, -1]), [0x02, 0x01, 0xff, 0xff]);
    }
}
