// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pairing token, session id, nonces and the `auth` proof (spec: "Security").

use core::fmt;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::Role;

/// Length in bytes of the pairing token.
pub const TOKEN_LEN: usize = 32;
/// Length in bytes of a nonce.
pub const NONCE_LEN: usize = 16;
/// Length in bytes of an `auth` mac.
pub const MAC_LEN: usize = 32;
/// Length in characters of a session id (16 bytes as lowercase hex).
pub const SESSION_ID_LEN: usize = 32;

const MAC_LABEL: &[u8] = b"cast-auth-v1";

/// A value that does not have the form the spec requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// The pairing token is not 32 bytes of base64url without padding.
    #[error("pairing token must be 32 bytes of base64url without padding")]
    BadToken,
    /// The session id is not 32 lowercase hex characters.
    #[error("session id must be 32 lowercase hex characters")]
    BadSessionId,
    /// A nonce is not 16 bytes of standard base64.
    #[error("nonce must be 16 bytes of standard base64")]
    BadNonce,
    /// A mac is not 32 bytes of standard base64.
    #[error("mac must be 32 bytes of standard base64")]
    BadMac,
}

/// The 32-byte secret shared out of band. Its bytes never cross the wire.
#[derive(Clone, PartialEq, Eq)]
pub struct Token([u8; TOKEN_LEN]);

impl Token {
    /// Wraps raw token bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; TOKEN_LEN]) -> Self {
        Self(bytes)
    }

    /// Parses the base64url form used in launch parameters.
    ///
    /// # Errors
    ///
    /// Returns [`AuthError::BadToken`] unless the text is exactly 32 bytes of
    /// base64url without padding.
    pub fn from_base64url(text: &str) -> Result<Self, AuthError> {
        decode_exact(&URL_SAFE_NO_PAD, text)
            .map(Self)
            .ok_or(AuthError::BadToken)
    }

    /// Returns the base64url form used in launch parameters.
    #[must_use]
    pub fn to_base64url(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }
}

impl fmt::Debug for Token {
    // Never print the secret, even in debug logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

/// A one-time session id: 16 random bytes as 32 lowercase hex characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionId(String);

impl TryFrom<String> for SessionId {
    type Error = AuthError;

    fn try_from(text: String) -> Result<Self, AuthError> {
        Self::parse(&text)
    }
}

impl From<SessionId> for String {
    fn from(id: SessionId) -> Self {
        id.0
    }
}

impl SessionId {
    /// Builds a session id from 16 random bytes.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let text = bytes
            .iter()
            .flat_map(|b| [HEX[usize::from(b >> 4)], HEX[usize::from(b & 0x0f)]])
            .map(char::from)
            .collect();
        Self(text)
    }

    /// Parses a session id from its hex form.
    ///
    /// # Errors
    ///
    /// Returns [`AuthError::BadSessionId`] unless the text is exactly 32
    /// lowercase hex characters.
    pub fn parse(text: &str) -> Result<Self, AuthError> {
        let valid = text.len() == SESSION_ID_LEN
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(AuthError::BadSessionId)
        }
    }

    /// Returns the hex form.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A 16-byte random value sent in `hello`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Nonce([u8; NONCE_LEN]);

impl TryFrom<String> for Nonce {
    type Error = AuthError;

    fn try_from(text: String) -> Result<Self, AuthError> {
        Self::from_base64(&text)
    }
}

impl From<Nonce> for String {
    fn from(nonce: Nonce) -> Self {
        nonce.to_base64()
    }
}

impl Nonce {
    /// Wraps random bytes supplied by the caller.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; NONCE_LEN]) -> Self {
        Self(bytes)
    }

    /// Parses standard base64 with padding.
    ///
    /// # Errors
    ///
    /// Returns [`AuthError::BadNonce`] unless the text is exactly 16 bytes.
    pub fn from_base64(text: &str) -> Result<Self, AuthError> {
        decode_exact(&STANDARD, text)
            .map(Self)
            .ok_or(AuthError::BadNonce)
    }

    /// Returns standard base64 with padding.
    #[must_use]
    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
    }
}

/// The inputs both sides combine into an `auth` mac.
#[derive(Debug, Clone, Copy)]
pub struct Transcript<'a> {
    /// Nonce from the source's `hello`.
    pub source_nonce: &'a Nonce,
    /// Nonce from the sink's `hello`.
    pub sink_nonce: &'a Nonce,
    /// Session id from the connect URI.
    pub session: &'a SessionId,
}

impl Transcript<'_> {
    /// Computes the mac that `sender` puts in its `auth` message.
    #[must_use]
    pub fn mac(&self, token: &Token, sender: Role) -> [u8; MAC_LEN] {
        self.hmac(token, sender).finalize().into_bytes().into()
    }

    /// Checks a received mac in constant time.
    #[must_use]
    pub fn verify(&self, token: &Token, sender: Role, mac: &[u8]) -> bool {
        self.hmac(token, sender).verify_slice(mac).is_ok()
    }

    fn hmac(&self, token: &Token, sender: Role) -> Hmac<Sha256> {
        let role_byte = match sender {
            Role::Source => 0x01,
            Role::Sink => 0x02,
        };
        // RFC 2104 zero-pads a key shorter than the hash block to the block
        // size, so this equals HMAC keyed with the 32 token bytes, and unlike
        // `new_from_slice` it cannot fail.
        let mut key = [0u8; 64];
        key[..TOKEN_LEN].copy_from_slice(&token.0);
        let mut mac = <Hmac<Sha256> as KeyInit>::new(&key.into());
        mac.update(MAC_LABEL);
        mac.update(&[0x00, role_byte]);
        mac.update(&self.source_nonce.0);
        mac.update(&self.sink_nonce.0);
        mac.update(self.session.as_str().as_bytes());
        mac
    }
}

/// Encodes a mac as standard base64 with padding, as `auth` carries it.
#[must_use]
pub fn mac_to_base64(mac: &[u8; MAC_LEN]) -> String {
    STANDARD.encode(mac)
}

/// Parses a mac from standard base64 with padding.
///
/// # Errors
///
/// Returns [`AuthError::BadMac`] unless the text is exactly 32 bytes.
pub fn mac_from_base64(text: &str) -> Result<[u8; MAC_LEN], AuthError> {
    decode_exact(&STANDARD, text).ok_or(AuthError::BadMac)
}

fn decode_exact<const N: usize>(engine: &impl Engine, text: &str) -> Option<[u8; N]> {
    engine.decode(text).ok()?.try_into().ok()
}

/// The fixed pairing token of the USB profile (spec: "USB profile"): SHA-256
/// of `cast-usb-v1 token`. Public, so only a loopback listener behind a
/// pairing-gated port forward may use it.
#[must_use]
pub fn usb_token() -> Token {
    Token::from_bytes(Sha256::digest(b"cast-usb-v1 token").into())
}

/// The fixed session id of the USB profile (spec: "USB profile"): the first
/// 16 bytes of SHA-256 of `cast-usb-v1 session`.
#[must_use]
pub fn usb_session() -> SessionId {
    let digest: [u8; 32] = Sha256::digest(b"cast-usb-v1 session").into();
    SessionId::from_bytes(core::array::from_fn(|i| digest[i]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: [u8; 32] = [0x11; 32];

    fn session() -> SessionId {
        SessionId::parse("00112233445566778899aabbccddeeff").unwrap()
    }

    fn with_transcript<T>(f: impl FnOnce(Transcript<'_>) -> T) -> T {
        let source = Nonce::from_bytes([0xaa; 16]);
        let sink = Nonce::from_bytes([0xbb; 16]);
        let session = session();
        f(Transcript {
            source_nonce: &source,
            sink_nonce: &sink,
            session: &session,
        })
    }

    #[test]
    fn mac_should_match_reference_for_source() {
        // Reference value computed independently with Python's hmac module.
        let expected = "m/y1woGR70B7HUV5f2jD3kCqE6MNEqGEVftviPZNClk=";
        let mac = with_transcript(|t| t.mac(&Token::from_bytes(TOKEN), Role::Source));
        assert_eq!(mac_to_base64(&mac), expected);
    }

    #[test]
    fn mac_should_match_reference_for_sink() {
        let expected = "u/S3kWpnaPYy+6els3OfQdUVpzgU59L66J2JiisW9Aw=";
        let mac = with_transcript(|t| t.mac(&Token::from_bytes(TOKEN), Role::Sink));
        assert_eq!(mac_to_base64(&mac), expected);
    }

    #[test]
    fn verify_should_accept_matching_mac() {
        let token = Token::from_bytes(TOKEN);
        let ok = with_transcript(|t| t.verify(&token, Role::Sink, &t.mac(&token, Role::Sink)));
        assert!(ok);
    }

    #[test]
    fn verify_should_reject_mac_from_other_role() {
        let token = Token::from_bytes(TOKEN);
        let ok = with_transcript(|t| t.verify(&token, Role::Sink, &t.mac(&token, Role::Source)));
        assert!(!ok);
    }

    #[test]
    fn verify_should_reject_mac_made_with_other_token() {
        let other = Token::from_bytes([0x22; 32]);
        let token = Token::from_bytes(TOKEN);
        let ok = with_transcript(|t| t.verify(&token, Role::Sink, &t.mac(&other, Role::Sink)));
        assert!(!ok);
    }

    #[test]
    fn verify_should_reject_truncated_mac() {
        let token = Token::from_bytes(TOKEN);
        let ok =
            with_transcript(|t| t.verify(&token, Role::Sink, &t.mac(&token, Role::Sink)[..31]));
        assert!(!ok);
    }

    #[test]
    fn token_should_round_trip_through_base64url() {
        let token = Token::from_bytes([0xfb; 32]);
        assert_eq!(Token::from_base64url(&token.to_base64url()), Ok(token));
    }

    #[test]
    fn token_should_reject_padding() {
        let padded = format!("{}=", Token::from_bytes(TOKEN).to_base64url());
        assert_eq!(Token::from_base64url(&padded), Err(AuthError::BadToken));
    }

    #[test]
    fn token_should_reject_wrong_length() {
        assert_eq!(Token::from_base64url("AAAA"), Err(AuthError::BadToken));
    }

    #[test]
    fn token_debug_should_not_reveal_bytes() {
        assert_eq!(
            format!("{:?}", Token::from_bytes(TOKEN)),
            "Token(<redacted>)"
        );
    }

    #[test]
    fn session_id_should_render_bytes_as_lowercase_hex() {
        let id = SessionId::from_bytes([
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ]);
        assert_eq!(id, session());
    }

    #[test]
    fn session_id_should_reject_uppercase() {
        assert_eq!(
            SessionId::parse("00112233445566778899AABBCCDDEEFF"),
            Err(AuthError::BadSessionId)
        );
    }

    #[test]
    fn session_id_should_reject_wrong_length() {
        assert_eq!(SessionId::parse("0011"), Err(AuthError::BadSessionId));
    }

    #[test]
    fn nonce_should_round_trip_through_base64() {
        let nonce = Nonce::from_bytes([7; 16]);
        assert_eq!(Nonce::from_base64(&nonce.to_base64()), Ok(nonce));
    }

    #[test]
    fn nonce_should_reject_unpadded_base64() {
        let unpadded = Nonce::from_bytes([7; 16]).to_base64().replace('=', "");
        assert_eq!(Nonce::from_base64(&unpadded), Err(AuthError::BadNonce));
    }

    #[test]
    fn mac_from_base64_should_reject_wrong_length() {
        assert_eq!(mac_from_base64("AAAA"), Err(AuthError::BadMac));
    }
}

#[cfg(test)]
mod usb_tests {
    use super::*;

    #[test]
    fn usb_token_should_match_spec_hex() {
        let spec: [u8; 32] = [
            0x13, 0x2a, 0x29, 0x1b, 0x68, 0x1e, 0xcc, 0xee, 0xff, 0xa7, 0xef, 0xff, 0xc2, 0x50,
            0xb2, 0x26, 0x3e, 0x7e, 0xbb, 0xc2, 0x73, 0xa8, 0x60, 0xf3, 0x3a, 0x64, 0x3c, 0x00,
            0x18, 0xea, 0x9e, 0x98,
        ];
        assert_eq!(
            usb_token().to_base64url(),
            Token::from_bytes(spec).to_base64url()
        );
    }

    #[test]
    fn usb_session_should_match_spec_hex() {
        assert_eq!(usb_session().as_str(), "2f354077a3405dda5ee6c33579ae5417");
    }
}
