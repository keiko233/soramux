//! Scoped HMAC-SHA256 session tokens (docs/SPEC.md §6.3).
//!
//! Each daemon instance holds one 32-byte CSPRNG key in memory and mints
//! short-lived tokens for spawned agents. A token is
//! `<base64url(json_payload)>.<base64url(hmac_sha256)>`; verification signs the
//! received payload segment byte-for-byte (no JSON re-serialization) and
//! compares MACs in constant time before trusting any claim.
//!
//! Token contents and keys are never logged. [`SessionTokenAuthority`]'s
//! `Debug` implementation redacts the key.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac as _};
use serde::Deserialize;
use sha2::Sha256;
use subtle::ConstantTimeEq as _;

use soramux_core::auth::SessionTokenClaims;

use crate::TransportError;

/// Length of the per-daemon HMAC key in bytes.
const KEY_LEN: usize = 32;

/// Refuse absurdly long inputs before allocating or decoding.
const MAX_TOKEN_LEN: usize = 8 * 1024;

/// On-the-wire payload. Kept private so the token format can evolve without
/// changing `soramux-core`'s domain type.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenPayload {
    cluster_id: String,
    session_id: String,
    project_id: Option<String>,
    expires_unix_ms: i64,
}

impl From<TokenPayload> for SessionTokenClaims {
    fn from(payload: TokenPayload) -> Self {
        Self {
            cluster_id: payload.cluster_id,
            session_id: payload.session_id,
            project_id: payload.project_id,
            expires_unix_ms: payload.expires_unix_ms,
        }
    }
}

/// Mints and verifies scoped agent session tokens for one daemon instance.
///
/// The key is generated with the operating system CSPRNG and lives only in
/// this process's memory; restarting the daemon invalidates outstanding tokens.
pub struct SessionTokenAuthority {
    key: [u8; KEY_LEN],
}

impl fmt::Debug for SessionTokenAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionTokenAuthority")
            .field("key", &"<redacted>")
            .finish()
    }
}

impl SessionTokenAuthority {
    /// Generates a fresh random key for this daemon instance.
    ///
    /// # Errors
    /// Returns [`TransportError::KeyGeneration`] when the OS CSPRNG fails.
    pub fn new() -> Result<Self, TransportError> {
        let mut key = [0u8; KEY_LEN];
        getrandom::fill(&mut key).map_err(TransportError::KeyGeneration)?;
        Ok(Self { key })
    }

    /// Mints a token carrying `claims`.
    ///
    /// Minting does not check [`SessionTokenClaims::expires_unix_ms`]; an
    /// already-expired payload is rejected by [`Self::verify`].
    #[must_use]
    pub fn mint(&self, claims: &SessionTokenClaims) -> String {
        let payload = serde_json::json!({
            "cluster_id": &claims.cluster_id,
            "session_id": &claims.session_id,
            "project_id": &claims.project_id,
            "expires_unix_ms": claims.expires_unix_ms,
        })
        .to_string();
        let encoded_payload = URL_SAFE_NO_PAD.encode(payload.as_bytes());
        let encoded_mac = URL_SAFE_NO_PAD.encode(self.sign(encoded_payload.as_bytes()));
        format!("{encoded_payload}.{encoded_mac}")
    }

    /// Verifies `token` at `now_unix_ms` and returns its claims.
    ///
    /// The signature is checked before the payload is parsed or expiry is
    /// consulted, so tampered tokens never influence claim handling.
    ///
    /// # Errors
    /// - [`TransportError::TokenMalformed`] for a wrong segment count,
    ///   non-base64url data, oversized input, or invalid JSON claims.
    /// - [`TransportError::TokenSignatureInvalid`] when the HMAC does not match.
    /// - [`TransportError::TokenExpired`] when `now_unix_ms >= expires_unix_ms`.
    pub fn verify(
        &self,
        token: &str,
        now_unix_ms: i64,
    ) -> Result<SessionTokenClaims, TransportError> {
        if token.len() > MAX_TOKEN_LEN {
            return Err(TransportError::TokenMalformed("token is too long"));
        }
        let Some((encoded_payload, encoded_mac)) = token.split_once('.') else {
            return Err(TransportError::TokenMalformed(
                "expected `<payload>.<signature>`",
            ));
        };
        if encoded_payload.is_empty() || encoded_mac.is_empty() || encoded_mac.contains('.') {
            return Err(TransportError::TokenMalformed(
                "expected exactly two non-empty segments",
            ));
        }

        let provided_mac = URL_SAFE_NO_PAD
            .decode(encoded_mac)
            .map_err(|_| TransportError::TokenMalformed("signature is not base64url"))?;
        let expected_mac = self.sign(encoded_payload.as_bytes());
        if expected_mac
            .as_slice()
            .ct_eq(provided_mac.as_slice())
            .unwrap_u8()
            == 0
        {
            return Err(TransportError::TokenSignatureInvalid);
        }

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(encoded_payload)
            .map_err(|_| TransportError::TokenMalformed("payload is not base64url"))?;
        let payload: TokenPayload = serde_json::from_slice(&payload_bytes)
            .map_err(|_| TransportError::TokenMalformed("payload is not valid JSON claims"))?;
        if now_unix_ms >= payload.expires_unix_ms {
            return Err(TransportError::TokenExpired {
                expires_unix_ms: payload.expires_unix_ms,
            });
        }
        Ok(payload.into())
    }

    /// HMAC-SHA256 over `bytes`, keyed with this authority's secret.
    fn sign(&self, bytes: &[u8]) -> [u8; 32] {
        let mut mac = self.mac();
        mac.update(bytes);
        let mut output = [0u8; 32];
        output.copy_from_slice(&mac.finalize().into_bytes());
        output
    }

    #[allow(
        clippy::expect_used,
        reason = "HMAC-SHA256 accepts keys of any length, so new_from_slice cannot fail"
    )]
    fn mac(&self) -> Hmac<Sha256> {
        Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC-SHA256 accepts keys of any length")
    }
}

/// Current wall-clock time as Unix milliseconds.
///
/// `jiff` is the workspace's only time source (docs/SPEC.md §4.2); callers pass
/// the result to [`SessionTokenAuthority::verify`].
#[must_use]
pub fn now_unix_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(expires_unix_ms: i64) -> SessionTokenClaims {
        SessionTokenClaims {
            cluster_id: "local".to_owned(),
            session_id: "0199d1f0-2ac3-7d6a-8c2f-8f2a9b4d5c6e".to_owned(),
            project_id: Some("0199d1f0-2ac3-7d6a-8c2f-8f2a9b4d5c6f".to_owned()),
            expires_unix_ms,
        }
    }

    #[test]
    fn mint_and_verify_round_trip() {
        let authority = SessionTokenAuthority::new().unwrap();
        let now = now_unix_ms();
        let expected = claims(now + 60_000);

        let token = authority.mint(&expected);

        assert_eq!(authority.verify(&token, now).unwrap(), expected);
    }

    #[test]
    fn expired_token_is_rejected() {
        let authority = SessionTokenAuthority::new().unwrap();
        let now = now_unix_ms();
        let token = authority.mint(&claims(now.saturating_sub(1)));

        assert!(matches!(
            authority.verify(&token, now),
            Err(TransportError::TokenExpired { .. })
        ));
    }

    #[test]
    fn expires_boundary_is_exclusive() {
        let authority = SessionTokenAuthority::new().unwrap();
        let expires = now_unix_ms() + 1_000;
        let token = authority.mint(&claims(expires));

        assert!(authority.verify(&token, expires - 1).is_ok());
        assert!(matches!(
            authority.verify(&token, expires),
            Err(TransportError::TokenExpired { expires_unix_ms }) if expires_unix_ms == expires
        ));
    }

    #[test]
    fn tampered_payload_is_rejected() {
        let authority = SessionTokenAuthority::new().unwrap();
        let token = authority.mint(&claims(now_unix_ms() + 60_000));
        let (payload, mac) = token.split_once('.').unwrap();
        let mut tampered = payload.as_bytes().to_vec();
        tampered[0] = if tampered[0] == b'A' { b'B' } else { b'A' };
        let tampered = format!("{}.{}", String::from_utf8(tampered).unwrap(), mac);

        assert!(matches!(
            authority.verify(&tampered, now_unix_ms()),
            Err(TransportError::TokenSignatureInvalid)
        ));
    }

    #[test]
    fn tampered_signature_is_rejected() {
        let authority = SessionTokenAuthority::new().unwrap();
        let token = authority.mint(&claims(now_unix_ms() + 60_000));
        let (payload, mac) = token.split_once('.').unwrap();
        let mut signature = mac.as_bytes().to_vec();
        signature[0] = if signature[0] == b'A' { b'B' } else { b'A' };
        let tampered = format!("{}.{}", payload, String::from_utf8(signature).unwrap());

        assert!(matches!(
            authority.verify(&tampered, now_unix_ms()),
            Err(TransportError::TokenSignatureInvalid)
        ));
    }

    #[test]
    fn token_from_another_key_is_rejected() {
        let authority = SessionTokenAuthority::new().unwrap();
        let other = SessionTokenAuthority {
            key: [0x42; KEY_LEN],
        };
        let token = authority.mint(&claims(now_unix_ms() + 60_000));

        assert!(matches!(
            other.verify(&token, now_unix_ms()),
            Err(TransportError::TokenSignatureInvalid)
        ));
    }

    #[test]
    fn malformed_tokens_are_rejected() {
        let authority = SessionTokenAuthority::new().unwrap();

        for token in ["", "only-one-segment", "a.b.c", ".", "abc."] {
            assert!(matches!(
                authority.verify(token, now_unix_ms()),
                Err(TransportError::TokenMalformed(_))
            ));
        }
    }

    #[test]
    fn signed_but_invalid_json_is_rejected() {
        let authority = SessionTokenAuthority::new().unwrap();
        let encoded_payload = URL_SAFE_NO_PAD.encode(b"not-json");
        let encoded_mac = URL_SAFE_NO_PAD.encode(authority.sign(encoded_payload.as_bytes()));
        let token = format!("{encoded_payload}.{encoded_mac}");

        assert!(matches!(
            authority.verify(&token, now_unix_ms()),
            Err(TransportError::TokenMalformed(_))
        ));
    }

    #[test]
    fn debug_redacts_the_key() {
        let authority = SessionTokenAuthority {
            key: [0x5a; KEY_LEN],
        };
        let debug = format!("{authority:?}");

        assert!(debug.contains("redacted"));
        assert!(!debug.contains("5a"));
    }
}
