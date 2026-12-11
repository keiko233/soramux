//! VAPID ES256 authentication (RFC 8292) and Web Push `aes128gcm` payload encryption (RFC 8291 /
//! RFC 8188) implemented exclusively on `aws-lc-rs` + `hmac` + `sha2` + `base64` (ADR 0013,
//! ADR 0021). Zero `ring` or OpenSSL dependencies.

use aws_lc_rs::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::agreement;
use aws_lc_rs::rand::{SystemRandom, fill as csprng_fill};
use aws_lc_rs::signature::{self, EcdsaKeyPair, KeyPair as _};
use base64::Engine as _;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac as _};
use serde::Serialize;
use sha2::Sha256;

use crate::error::{DaemonError, DaemonResult};

type HmacSha256 = Hmac<Sha256>;

/// Standard single-record size in octets for RFC 8291 Web Push `aes128gcm` payloads.
const WEB_PUSH_RECORD_SIZE: u32 = 4096;
/// Maximum plaintext payload bytes fitting inside a single 4096-byte `aes128gcm` record
/// (`4096 - 86 header - 16 GCM tag - 1 delimiter = 3993`, capped conservatively at 3800).
const MAX_WEB_PUSH_PLAINTEXT_BYTES: usize = 3800;
/// Length of an uncompressed SEC1 P-256 public point (`0x04 || X || Y`).
const P256_UNCOMPRESSED_PUBKEY_LEN: usize = 65;
/// Required length of a Web Push subscriber `auth` secret (RFC 8291 §3.2).
const WEB_PUSH_AUTH_SECRET_LEN: usize = 16;
/// Length of the `aes128gcm` content-coding header (`16 salt + 4 rs + 1 idlen + 65 keyid`).
pub(crate) const AES128GCM_HEADER_LEN: usize = 86;
/// Maximum permitted VAPID JWT expiration horizon (12 hours, RFC 8292 §2).
const MAX_VAPID_TTL_SECS: i64 = 12 * 3600;

/// Daemon ECDSA P-256 VAPID signing identity.
pub(crate) struct VapidIdentity {
    key_pair: EcdsaKeyPair,
    pkcs8_der: Vec<u8>,
    public_key_base64url: String,
}

impl std::fmt::Debug for VapidIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VapidIdentity")
            .field("public_key_base64url", &self.public_key_base64url)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize)]
struct VapidJwtClaims<'a> {
    aud: &'a str,
    exp: i64,
    sub: &'a str,
}

impl VapidIdentity {
    /// Generates a fresh ECDSA P-256 VAPID keypair via `aws-lc-rs`.
    pub(crate) fn generate() -> DaemonResult<Self> {
        let rng = SystemRandom::new();
        let doc = EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|_| {
            DaemonError::Internal("failed to generate VAPID P-256 keypair".into())
        })?;
        Self::from_pkcs8(doc.as_ref())
    }

    /// Restores an ECDSA P-256 VAPID keypair from PKCS#8 v1 DER bytes.
    pub(crate) fn from_pkcs8(pkcs8_der: &[u8]) -> DaemonResult<Self> {
        let key_pair =
            EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8_der)
                .map_err(|e| {
                    DaemonError::Internal(format!("invalid persisted VAPID PKCS#8 key: {e}"))
                })?;
        let pub_bytes = key_pair.public_key().as_ref();
        if pub_bytes.len() != P256_UNCOMPRESSED_PUBKEY_LEN || pub_bytes[0] != 0x04 {
            return Err(DaemonError::Internal(
                "unexpected VAPID P-256 uncompressed public key encoding".into(),
            ));
        }
        let public_key_base64url = URL_SAFE_NO_PAD.encode(pub_bytes);
        Ok(Self {
            key_pair,
            pkcs8_der: pkcs8_der.to_vec(),
            public_key_base64url,
        })
    }

    /// Raw PKCS#8 v1 DER bytes for SQLite persistence.
    pub(crate) fn pkcs8_der(&self) -> &[u8] {
        &self.pkcs8_der
    }

    /// 65-byte uncompressed P-256 public key as unpadded `base64url` (`applicationServerKey`).
    pub(crate) fn public_key_base64url(&self) -> &str {
        &self.public_key_base64url
    }

    /// Builds an RFC 8292 `Authorization: vapid t=<jwt>, k=<pubkey>` header value for `endpoint`.
    #[allow(
        dead_code,
        reason = "exercised by Web Push delivery dispatch and RFC 8292 verification unit tests"
    )]
    pub(crate) fn authorization_header(
        &self,
        endpoint: &str,
        subject: &str,
        now_unix_secs: i64,
        ttl_secs: i64,
    ) -> DaemonResult<String> {
        let jwt = self.sign_jwt(endpoint, subject, now_unix_secs, ttl_secs)?;
        Ok(format!("vapid t={jwt}, k={}", self.public_key_base64url))
    }

    /// Signs an ES256 VAPID JWT (`typ: JWT`, `alg: ES256`) scoped to `endpoint`'s origin.
    pub(crate) fn sign_jwt(
        &self,
        endpoint: &str,
        subject: &str,
        now_unix_secs: i64,
        ttl_secs: i64,
    ) -> DaemonResult<String> {
        let audience = extract_push_origin(endpoint)?;
        let subject = subject.trim();
        if !(subject.starts_with("mailto:") || subject.starts_with("https://")) {
            return Err(DaemonError::invalid(
                "VAPID subject must be a `mailto:` or `https://` URI",
            ));
        }
        let clamped_ttl = ttl_secs.clamp(60, MAX_VAPID_TTL_SECS);
        let exp = now_unix_secs.saturating_add(clamped_ttl);

        let header_b64 = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims_json = serde_json::to_vec(&VapidJwtClaims {
            aud: &audience,
            exp,
            sub: subject,
        })
        .map_err(|e| DaemonError::Internal(format!("serializing VAPID claims: {e}")))?;
        let claims_b64 = URL_SAFE_NO_PAD.encode(&claims_json);

        let signing_input = format!("{header_b64}.{claims_b64}");
        let rng = SystemRandom::new();
        let sig = self
            .key_pair
            .sign(&rng, signing_input.as_bytes())
            .map_err(|_| DaemonError::Internal("VAPID ES256 signing failed".into()))?;
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.as_ref());
        Ok(format!("{signing_input}.{sig_b64}"))
    }
}

/// Validates and extracts `<scheme>://<authority>` from a Web Push subscription endpoint URL.
///
/// Production Web Push endpoints use `https://`; loopback `http://127.0.0.1` and
/// `http://localhost` are also accepted for hermetic local testing.
pub(crate) fn extract_push_origin(endpoint: &str) -> DaemonResult<String> {
    let uri: http::Uri = endpoint
        .trim()
        .parse()
        .map_err(|_| DaemonError::invalid("push endpoint is not a valid URI"))?;
    let scheme = uri
        .scheme_str()
        .ok_or_else(|| DaemonError::invalid("push endpoint URI is missing a scheme"))?;
    let authority = uri
        .authority()
        .ok_or_else(|| DaemonError::invalid("push endpoint URI is missing an authority"))?;
    let host = authority.host();
    let allowed = scheme.eq_ignore_ascii_case("https")
        || (scheme.eq_ignore_ascii_case("http")
            && (host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost")));
    if !allowed {
        return Err(DaemonError::invalid(
            "push endpoint must use https:// (or loopback http:// for local tests)",
        ));
    }
    Ok(format!(
        "{}://{}",
        scheme.to_ascii_lowercase(),
        authority.as_str()
    ))
}

/// Decodes `base64url` input accepting either unpadded or `=`-padded browser encodings.
pub(crate) fn decode_base64url(input: &str, field: &'static str) -> DaemonResult<Vec<u8>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(DaemonError::invalid(format!("{field} must not be empty")));
    }
    URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| URL_SAFE.decode(trimmed))
        .map_err(|_| DaemonError::invalid(format!("{field} is not valid base64url")))
}

/// Validates subscriber `p256dh` (65-byte uncompressed P-256 point on curve) and `auth` (16-byte
/// secret) fields before persisting a `RegisterPushSubscriptionRequest`.
pub(crate) fn validate_subscriber_keys(
    p256dh_base64url: &str,
    auth_base64url: &str,
) -> DaemonResult<(
    [u8; P256_UNCOMPRESSED_PUBKEY_LEN],
    [u8; WEB_PUSH_AUTH_SECRET_LEN],
)> {
    let pub_vec = decode_base64url(p256dh_base64url, "p256dh_base64url")?;
    let ua_public: [u8; P256_UNCOMPRESSED_PUBKEY_LEN] = pub_vec.try_into().map_err(|_| {
        DaemonError::invalid("p256dh_base64url must decode to a 65-byte uncompressed P-256 key")
    })?;
    if ua_public[0] != 0x04 {
        return Err(DaemonError::invalid(
            "p256dh_base64url must start with uncompressed point prefix 0x04",
        ));
    }
    let parsed_check: Result<agreement::ParsedPublicKey, _> =
        agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &ua_public[..]).try_into();
    if parsed_check.is_err() {
        return Err(DaemonError::invalid(
            "p256dh_base64url is not a valid NIST P-256 curve point",
        ));
    }

    let auth_vec = decode_base64url(auth_base64url, "auth_base64url")?;
    let auth_secret: [u8; WEB_PUSH_AUTH_SECRET_LEN] = auth_vec.try_into().map_err(|_| {
        DaemonError::invalid("auth_base64url must decode to a 16-byte Web Push auth secret")
    })?;

    Ok((ua_public, auth_secret))
}

/// RFC 5869 §2.2 `HKDF-Extract(salt, IKM)` over HMAC-SHA256.
fn hkdf_sha256_extract(salt: &[u8], ikm: &[u8]) -> DaemonResult<[u8; 32]> {
    let effective_salt = if salt.is_empty() {
        &[0_u8; 32][..]
    } else {
        salt
    };
    let mut mac = HmacSha256::new_from_slice(effective_salt)
        .map_err(|_| DaemonError::Internal("HKDF-Extract HMAC key init failed".into()))?;
    mac.update(ikm);
    let bytes = mac.finalize().into_bytes();
    let mut prk = [0_u8; 32];
    prk.copy_from_slice(&bytes);
    Ok(prk)
}

/// RFC 5869 §2.3 single-block `HKDF-Expand(PRK, info, L)` for `L <= 32`.
fn hkdf_sha256_expand_single<const L: usize>(prk: &[u8; 32], info: &[u8]) -> DaemonResult<[u8; L]> {
    const { assert!(L > 0 && L <= 32) };
    let mut mac = HmacSha256::new_from_slice(prk)
        .map_err(|_| DaemonError::Internal("HKDF-Expand HMAC key init failed".into()))?;
    mac.update(info);
    mac.update(&[0x01]);
    let digest = mac.finalize().into_bytes();
    let mut out = [0_u8; L];
    out.copy_from_slice(&digest[..L]);
    Ok(out)
}

/// Derives the 16-byte AES-128-GCM Content Encryption Key (CEK) and 12-byte nonce per RFC 8291
/// §3.3–3.4 and RFC 8188 §2.2–2.3.
fn derive_web_push_cek_and_nonce(
    ecdh_secret: &[u8],
    auth_secret: &[u8; WEB_PUSH_AUTH_SECRET_LEN],
    ua_public: &[u8; P256_UNCOMPRESSED_PUBKEY_LEN],
    as_public: &[u8; P256_UNCOMPRESSED_PUBKEY_LEN],
    salt: &[u8; 16],
) -> DaemonResult<([u8; 16], [u8; 12])> {
    let prk_key = hkdf_sha256_extract(auth_secret, ecdh_secret)?;

    let mut key_info = Vec::with_capacity(14 + P256_UNCOMPRESSED_PUBKEY_LEN * 2);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_public);
    key_info.extend_from_slice(as_public);
    let ikm: [u8; 32] = hkdf_sha256_expand_single(&prk_key, &key_info)?;

    let prk = hkdf_sha256_extract(salt, &ikm)?;
    let cek: [u8; 16] = hkdf_sha256_expand_single(&prk, b"Content-Encoding: aes128gcm\0")?;
    let nonce: [u8; 12] = hkdf_sha256_expand_single(&prk, b"Content-Encoding: nonce\0")?;
    Ok((cek, nonce))
}

/// Encrypts `plaintext` into a complete RFC 8291 / RFC 8188 `Content-Encoding: aes128gcm` HTTP
/// body (`86-byte header || ciphertext || 16-byte GCM tag`).
#[allow(
    dead_code,
    reason = "exercised by Web Push notification encryption and RFC 8291 unit tests"
)]
pub(crate) fn encrypt_web_push_aes128gcm(
    p256dh_base64url: &str,
    auth_base64url: &str,
    plaintext: &[u8],
) -> DaemonResult<Vec<u8>> {
    if plaintext.len() > MAX_WEB_PUSH_PLAINTEXT_BYTES {
        return Err(DaemonError::invalid(format!(
            "Web Push payload ({} bytes) exceeds {MAX_WEB_PUSH_PLAINTEXT_BYTES}-byte single-record limit",
            plaintext.len()
        )));
    }
    let (ua_public, auth_secret) = validate_subscriber_keys(p256dh_base64url, auth_base64url)?;

    let mut salt = [0_u8; 16];
    csprng_fill(&mut salt)
        .map_err(|_| DaemonError::Internal("CSPRNG failed generating Web Push salt".into()))?;

    let as_private = agreement::PrivateKey::generate(&agreement::ECDH_P256).map_err(|_| {
        DaemonError::Internal("failed to generate ephemeral Web Push ECDH key".into())
    })?;
    encrypt_with_ephemeral_and_salt(&as_private, &ua_public, &auth_secret, &salt, plaintext)
}

fn encrypt_with_ephemeral_and_salt(
    as_private: &agreement::PrivateKey,
    ua_public: &[u8; P256_UNCOMPRESSED_PUBKEY_LEN],
    auth_secret: &[u8; WEB_PUSH_AUTH_SECRET_LEN],
    salt: &[u8; 16],
    plaintext: &[u8],
) -> DaemonResult<Vec<u8>> {
    let as_pub_raw = as_private
        .compute_public_key()
        .map_err(|_| DaemonError::Internal("failed to compute ephemeral ECDH public key".into()))?;
    let as_public: [u8; P256_UNCOMPRESSED_PUBKEY_LEN] =
        as_pub_raw.as_ref().try_into().map_err(|_| {
            DaemonError::Internal("unexpected ephemeral P-256 public key length".into())
        })?;

    let peer_pub = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &ua_public[..]);
    let (cek, nonce_bytes) = agreement::agree(
        as_private,
        peer_pub,
        DaemonError::invalid("ECDH P-256 key agreement with subscriber p256dh failed"),
        |ecdh_secret| {
            derive_web_push_cek_and_nonce(ecdh_secret, auth_secret, ua_public, &as_public, salt)
        },
    )?;

    let unbound = UnboundKey::new(&AES_128_GCM, &cek)
        .map_err(|_| DaemonError::Internal("AES-128-GCM key init failed".into()))?;
    let sealing_key = LessSafeKey::new(unbound);

    let mut out = Vec::with_capacity(AES128GCM_HEADER_LEN + plaintext.len() + 1 + 16);
    out.extend_from_slice(salt);
    out.extend_from_slice(&WEB_PUSH_RECORD_SIZE.to_be_bytes());
    out.push(u8::try_from(P256_UNCOMPRESSED_PUBKEY_LEN).unwrap_or(65));
    out.extend_from_slice(&as_public);

    let record_start = out.len();
    out.extend_from_slice(plaintext);
    out.push(0x02);

    let tag = sealing_key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::empty(),
            &mut out[record_start..],
        )
        .map_err(|_| DaemonError::Internal("AES-128-GCM seal failed".into()))?;
    out.extend_from_slice(tag.as_ref());
    Ok(out)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "crypto unit tests assert RFC 8291 and RFC 8292 round-trip invariants"
)]
mod tests {
    use super::*;

    fn decrypt_web_push_aes128gcm(
        ua_private: &agreement::PrivateKey,
        auth_secret: &[u8; WEB_PUSH_AUTH_SECRET_LEN],
        body: &[u8],
    ) -> DaemonResult<Vec<u8>> {
        if body.len() < AES128GCM_HEADER_LEN + 1 + 16 {
            return Err(DaemonError::invalid("truncated aes128gcm body"));
        }
        let mut salt = [0_u8; 16];
        salt.copy_from_slice(&body[0..16]);
        let rs = u32::from_be_bytes([body[16], body[17], body[18], body[19]]);
        if rs < 18 {
            return Err(DaemonError::invalid("invalid record size"));
        }
        let idlen = usize::from(body[20]);
        if idlen != P256_UNCOMPRESSED_PUBKEY_LEN {
            return Err(DaemonError::invalid("unexpected keyid length"));
        }
        let mut as_public = [0_u8; P256_UNCOMPRESSED_PUBKEY_LEN];
        as_public.copy_from_slice(&body[21..86]);

        let ua_pub_raw = ua_private.compute_public_key().unwrap();
        let ua_public: [u8; P256_UNCOMPRESSED_PUBKEY_LEN] = ua_pub_raw.as_ref().try_into().unwrap();

        let sender_pub = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &as_public[..]);
        let (cek, nonce_bytes) = agreement::agree(
            ua_private,
            sender_pub,
            DaemonError::invalid("receiver ECDH failed"),
            |ecdh_secret| {
                derive_web_push_cek_and_nonce(
                    ecdh_secret,
                    auth_secret,
                    &ua_public,
                    &as_public,
                    &salt,
                )
            },
        )?;

        let unbound = UnboundKey::new(&AES_128_GCM, &cek).unwrap();
        let opening_key = LessSafeKey::new(unbound);
        let mut cipher_and_tag = body[AES128GCM_HEADER_LEN..].to_vec();
        let decrypted = opening_key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce_bytes),
                Aad::empty(),
                &mut cipher_and_tag,
            )
            .map_err(|_| {
                DaemonError::Unauthenticated("AES-128-GCM tag verification failed".into())
            })?;

        let trimmed_end = decrypted
            .iter()
            .rposition(|&b| b != 0x00)
            .ok_or_else(|| DaemonError::invalid("missing padding delimiter"))?;
        if decrypted[trimmed_end] != 0x02 {
            return Err(DaemonError::invalid("expected 0x02 final record delimiter"));
        }
        Ok(decrypted[..trimmed_end].to_vec())
    }

    #[test]
    fn vapid_es256_keypair_roundtrips_pkcs8_and_verifies_jwt_signature() {
        let generated = VapidIdentity::generate().unwrap();
        let reloaded = VapidIdentity::from_pkcs8(generated.pkcs8_der()).unwrap();
        assert_eq!(
            generated.public_key_base64url(),
            reloaded.public_key_base64url()
        );

        let pub_bytes =
            decode_base64url(reloaded.public_key_base64url(), "public_key_base64url").unwrap();
        assert_eq!(pub_bytes.len(), 65);
        assert_eq!(pub_bytes[0], 0x04);

        let auth_header = reloaded
            .authorization_header(
                "https://fcm.googleapis.com/fcm/send/example-sub",
                "mailto:i@majokeiko.com",
                1_796_950_000,
                900,
            )
            .unwrap();
        assert!(auth_header.starts_with("vapid t="));
        assert!(auth_header.contains(&format!(", k={}", reloaded.public_key_base64url())));

        let jwt = reloaded
            .sign_jwt(
                "https://web.push.apple.com:443/Qh123/sub",
                "mailto:i@majokeiko.com",
                1_796_950_000,
                900,
            )
            .unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);

        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        assert_eq!(sig_bytes.len(), 64);

        let verifier =
            signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &pub_bytes);
        verifier
            .verify(signing_input.as_bytes(), &sig_bytes)
            .unwrap();

        let claims_raw = URL_SAFE_NO_PAD.decode(parts[1]).unwrap();
        let claims: serde_json::Value = serde_json::from_slice(&claims_raw).unwrap();
        assert_eq!(claims["aud"], "https://web.push.apple.com:443");
        assert_eq!(claims["exp"], 1_796_950_900);
        assert_eq!(claims["sub"], "mailto:i@majokeiko.com");

        let tampered = format!("{}.{}", parts[0], URL_SAFE_NO_PAD.encode(b"{}"));
        assert!(verifier.verify(tampered.as_bytes(), &sig_bytes).is_err());
    }

    #[test]
    fn rfc8291_aes128gcm_encrypts_and_roundtrips_with_tamper_detection() {
        let subscriber_priv = agreement::PrivateKey::generate(&agreement::ECDH_P256).unwrap();
        let subscriber_pub = subscriber_priv.compute_public_key().unwrap();
        let p256dh_b64 = URL_SAFE_NO_PAD.encode(subscriber_pub.as_ref());

        let auth_secret = [0x42_u8; WEB_PUSH_AUTH_SECRET_LEN];
        let auth_b64 = URL_SAFE_NO_PAD.encode(auth_secret);

        let payload = br#"{"title":"Waiting for approval","sessionId":"sess-019b","kind":"ASK"}"#;
        let encrypted = encrypt_web_push_aes128gcm(&p256dh_b64, &auth_b64, payload).unwrap();

        assert_eq!(
            encrypted.len(),
            AES128GCM_HEADER_LEN + payload.len() + 1 + 16
        );
        assert_eq!(
            u32::from_be_bytes([encrypted[16], encrypted[17], encrypted[18], encrypted[19]]),
            WEB_PUSH_RECORD_SIZE
        );
        assert_eq!(encrypted[20], 65);
        assert_eq!(encrypted[21], 0x04);

        let opened =
            decrypt_web_push_aes128gcm(&subscriber_priv, &auth_secret, &encrypted).unwrap();
        assert_eq!(opened, payload);

        let wrong_auth = [0x24_u8; WEB_PUSH_AUTH_SECRET_LEN];
        assert!(decrypt_web_push_aes128gcm(&subscriber_priv, &wrong_auth, &encrypted).is_err());

        let mut tampered = encrypted.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(decrypt_web_push_aes128gcm(&subscriber_priv, &auth_secret, &tampered).is_err());
    }
}
