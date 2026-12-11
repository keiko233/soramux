//! Ed25519 daemon identity (docs/architecture/multi-cluster-mesh.md#peering-and-pairing).
//!
//! Every daemon owns one Ed25519 key pair, persisted as a PKCS#8 PEM file at
//! `<data_dir>/peer_identity.key` (`0600` on Unix). The private key never leaves the daemon and
//! is never logged ([`PeerIdentity`]'s `Debug` prints only the public fingerprint). The same key
//! signs the self-signed X.509 certificate presented for federation mTLS and the
//! `x-soramux-peer-*` request headers, so one public key binds the TLS identity, the header
//! identity and the [`PeerPublicKey::fingerprint`]-derived cluster id.

use std::fmt;
use std::fmt::Write as _;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use ed25519_dalek::pkcs8::{DecodePrivateKey as _, DecodePublicKey as _, EncodePrivateKey as _};
use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest as _, Sha256};

use crate::TransportError;

/// File name of the daemon's identity key inside its data directory.
pub const PEER_IDENTITY_FILE: &str = "peer_identity.key";

/// Prefix of a fingerprint-derived cluster id (`ed25519-<32 hex>`).
pub const FINGERPRINT_PREFIX: &str = "ed25519-";

/// Optional prefix accepted (and stripped) when decoding a public key.
const KEY_PREFIX: &str = "ed25519:";

/// A peer's Ed25519 public key.
///
/// Textual form ([`Self::encode`]): the 32 raw bytes as base64url without padding (43
/// characters). [`Self::decode`] also accepts standard base64, padding and an `ed25519:` prefix.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PeerPublicKey(VerifyingKey);

impl PeerPublicKey {
    /// Builds a key from its 32 raw bytes.
    ///
    /// # Errors
    /// [`TransportError::PeerKey`] if the bytes are not a valid Ed25519 point.
    pub fn from_bytes(bytes: &[u8; 32]) -> Result<Self, TransportError> {
        let key = VerifyingKey::from_bytes(bytes)
            .map_err(|_| TransportError::PeerKey("not a valid Ed25519 public key"))?;
        if key.is_weak() {
            return Err(TransportError::PeerKey(
                "weak (small-order) Ed25519 public key",
            ));
        }
        Ok(Self(key))
    }

    /// Parses the textual form produced by [`Self::encode`].
    ///
    /// # Errors
    /// [`TransportError::PeerKey`] for malformed base64, a wrong length or an invalid point.
    pub fn decode(text: &str) -> Result<Self, TransportError> {
        let text = text.trim();
        let text = text.strip_prefix(KEY_PREFIX).unwrap_or(text);
        let bytes = [URL_SAFE_NO_PAD, URL_SAFE, STANDARD_NO_PAD, STANDARD]
            .iter()
            .find_map(|engine| engine.decode(text).ok())
            .ok_or(TransportError::PeerKey("public key is not base64"))?;
        let bytes: [u8; 32] = bytes
            .try_into()
            .map_err(|_| TransportError::PeerKey("an Ed25519 public key is 32 bytes"))?;
        Self::from_bytes(&bytes)
    }

    /// Parses a DER `SubjectPublicKeyInfo` (as found in an X.509 certificate).
    ///
    /// # Errors
    /// [`TransportError::PeerKey`] if it is not an Ed25519 key.
    pub fn from_spki_der(der: &[u8]) -> Result<Self, TransportError> {
        let key = VerifyingKey::from_public_key_der(der)
            .map_err(|_| TransportError::PeerKey("certificate key is not Ed25519"))?;
        Self::from_bytes(key.as_bytes())
    }

    /// Extracts and parses the Ed25519 key of an X.509 certificate.
    ///
    /// # Errors
    /// [`TransportError::PeerKey`] if the certificate cannot be parsed or its key is not
    /// Ed25519.
    pub fn from_certificate(cert: &CertificateDer<'_>) -> Result<Self, TransportError> {
        let parsed = rustls::server::ParsedCertificate::try_from(cert)
            .map_err(|_| TransportError::PeerKey("malformed peer certificate"))?;
        Self::from_spki_der(parsed.subject_public_key_info().as_ref())
    }

    /// The textual form: base64url without padding.
    #[must_use]
    pub fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0.as_bytes())
    }

    /// The 32 raw key bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        self.0.as_bytes()
    }

    /// Stable fingerprint, usable as a `ClusterId`: `ed25519-` + the first 16 bytes of
    /// SHA-256(key) in lowercase hex.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let digest = Sha256::digest(self.0.as_bytes());
        digest[..16]
            .iter()
            .fold(FINGERPRINT_PREFIX.to_owned(), |mut out, byte| {
                let _ = write!(out, "{byte:02x}");
                out
            })
    }

    /// Short human fingerprint for out-of-band verification during pairing
    /// (`ab12:cd34:ef56:7890`, the first 8 bytes of SHA-256(key)).
    #[must_use]
    pub fn short_fingerprint(&self) -> String {
        let digest = Sha256::digest(self.0.as_bytes());
        digest[..8]
            .chunks(2)
            .map(|pair| format!("{:02x}{:02x}", pair[0], pair[1]))
            .collect::<Vec<_>>()
            .join(":")
    }

    /// Verifies an Ed25519 signature (strict: rejects malleable / small-order forms).
    #[must_use]
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        let Ok(signature) = ed25519_dalek::Signature::from_slice(signature) else {
            return false;
        };
        self.0.verify_strict(message, &signature).is_ok()
    }
}

impl fmt::Debug for PeerPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PeerPublicKey")
            .field(&self.fingerprint())
            .finish()
    }
}

impl fmt::Display for PeerPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

/// This daemon's Ed25519 identity plus its self-signed federation certificate.
pub struct PeerIdentity {
    signing: SigningKey,
    public: PeerPublicKey,
    cert: CertificateDer<'static>,
    key_der: Vec<u8>,
}

impl fmt::Debug for PeerIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeerIdentity")
            .field("fingerprint", &self.public.fingerprint())
            .finish_non_exhaustive()
    }
}

impl PeerIdentity {
    /// Generates a fresh identity from the operating-system CSPRNG.
    ///
    /// # Errors
    /// [`TransportError::KeyGeneration`] if the CSPRNG is unavailable, or
    /// [`TransportError::PeerIdentity`] if the certificate cannot be built.
    pub fn generate() -> Result<Self, TransportError> {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(TransportError::KeyGeneration)?;
        let signing = SigningKey::from_bytes(&seed);
        seed.fill(0);
        Self::from_signing_key(signing)
    }

    /// Loads `<data_dir>/peer_identity.key`, creating it (`0600`) on first use.
    ///
    /// Blocking file I/O: call it from a blocking context during start-up.
    ///
    /// # Errors
    /// [`TransportError::Io`] for filesystem failures and [`TransportError::PeerIdentity`] for
    /// an unreadable key file (which is never overwritten).
    pub fn load_or_create(data_dir: &Path) -> Result<Self, TransportError> {
        let path = data_dir.join(PEER_IDENTITY_FILE);
        match std::fs::read_to_string(&path) {
            Ok(pem) => {
                restrict_permissions(&path)?;
                let signing = SigningKey::from_pkcs8_pem(&pem).map_err(|_| {
                    TransportError::PeerIdentity(format!(
                        "`{}` is not a PKCS#8 Ed25519 private key",
                        path.display()
                    ))
                })?;
                Self::from_signing_key(signing)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let identity = Self::generate()?;
                identity.persist(&path)?;
                Ok(identity)
            }
            Err(source) => Err(TransportError::Io {
                context: "reading the peer identity key",
                source,
            }),
        }
    }

    fn from_signing_key(signing: SigningKey) -> Result<Self, TransportError> {
        let public = PeerPublicKey::from_bytes(signing.verifying_key().as_bytes())?;
        let key_der = signing
            .to_pkcs8_der()
            .map_err(|_| TransportError::PeerIdentity("cannot encode the identity key".into()))?
            .as_bytes()
            .to_vec();
        let cert = self_signed_certificate(&public, &key_der)?;
        Ok(Self {
            signing,
            public,
            cert,
            key_der,
        })
    }

    fn persist(&self, path: &Path) -> Result<(), TransportError> {
        use std::io::Write as _;
        let pem = self
            .signing
            .to_pkcs8_pem(ed25519_dalek::pkcs8::spki::der::pem::LineEnding::LF)
            .map_err(|_| TransportError::PeerIdentity("cannot encode the identity key".into()))?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let io = |context| move |source| TransportError::Io { context, source };
        let mut file = options
            .open(path)
            .map_err(io("creating the peer identity key"))?;
        file.write_all(pem.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(io("writing the peer identity key"))?;
        Ok(())
    }

    /// The public half.
    #[must_use]
    pub fn public_key(&self) -> PeerPublicKey {
        self.public
    }

    /// [`PeerPublicKey::fingerprint`] of this identity.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        self.public.fingerprint()
    }

    /// Signs `message` with the identity key.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing.sign(message).to_bytes()
    }

    /// The self-signed federation certificate (DER).
    #[must_use]
    pub fn certificate(&self) -> CertificateDer<'static> {
        self.cert.clone()
    }

    /// The private key in PKCS#8 DER form, for the TLS stack only.
    pub(crate) fn private_key_der(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone()))
    }
}

/// A self-signed Ed25519 X.509 certificate whose subject names the cluster fingerprint.
fn self_signed_certificate(
    public: &PeerPublicKey,
    key_der: &[u8],
) -> Result<CertificateDer<'static>, TransportError> {
    let cert_error = |e: rcgen::Error| TransportError::PeerIdentity(format!("certificate: {e}"));
    let key_pair = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(
        &PrivatePkcs8KeyDer::from(key_der),
        &rcgen::PKCS_ED25519,
    )
    .map_err(cert_error)?;
    let fingerprint = public.fingerprint();
    let mut params = rcgen::CertificateParams::new(vec![format!("{fingerprint}.soramux.invalid")])
        .map_err(cert_error)?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, format!("soramux {fingerprint}"));
    let cert = params.self_signed(&key_pair).map_err(cert_error)?;
    Ok(cert.der().clone())
}

/// Ensures an existing key file is owner-only (`0600`).
#[cfg_attr(
    not(unix),
    allow(
        clippy::unnecessary_wraps,
        reason = "Unix inspects and restricts key file permissions and may fail with I/O errors"
    )
)]
fn restrict_permissions(path: &Path) -> Result<(), TransportError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let io = |context| move |source| TransportError::Io { context, source };
        let mode = std::fs::metadata(path)
            .map_err(io("inspecting the peer identity key"))?
            .permissions()
            .mode();
        if mode & 0o077 != 0 {
            tracing::warn!(path = %path.display(), "peer identity key was group/world accessible; restricting to 0600");
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .map_err(io("restricting the peer identity key"))?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_round_trips_and_rejects_garbage() {
        let identity = PeerIdentity::generate().unwrap();
        let key = identity.public_key();
        let text = key.encode();
        assert_eq!(text.len(), 43);
        assert_eq!(PeerPublicKey::decode(&text).unwrap(), key);
        assert_eq!(
            PeerPublicKey::decode(&format!("ed25519:{}", STANDARD.encode(key.as_bytes()))).unwrap(),
            key
        );
        assert!(PeerPublicKey::decode("AAAA").is_err());
        assert!(PeerPublicKey::decode("not base64 at all!").is_err());
        // The all-zero point is small-order.
        assert!(PeerPublicKey::from_bytes(&[0u8; 32]).is_err());
    }

    #[test]
    fn fingerprint_is_a_valid_cluster_id() {
        let key = PeerIdentity::generate().unwrap().public_key();
        let fp = key.fingerprint();
        assert!(fp.starts_with(FINGERPRINT_PREFIX));
        assert_eq!(fp.len(), FINGERPRINT_PREFIX.len() + 32);
        assert!(soramux_core::ids::ClusterId::parse(&fp).is_ok());
        assert_eq!(key.short_fingerprint().len(), 19);
    }

    #[test]
    fn signatures_verify_only_for_the_right_key_and_message() {
        let a = PeerIdentity::generate().unwrap();
        let b = PeerIdentity::generate().unwrap();
        let sig = a.sign(b"hello");
        assert!(a.public_key().verify(b"hello", &sig));
        assert!(!a.public_key().verify(b"hellO", &sig));
        assert!(!b.public_key().verify(b"hello", &sig));
        assert!(!a.public_key().verify(b"hello", &sig[..10]));
    }

    #[test]
    fn certificate_binds_the_identity_key() {
        let identity = PeerIdentity::generate().unwrap();
        let from_cert = PeerPublicKey::from_certificate(&identity.certificate()).unwrap();
        assert_eq!(from_cert, identity.public_key());
    }

    #[test]
    fn load_or_create_persists_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let first = PeerIdentity::load_or_create(dir.path()).unwrap();
        let second = PeerIdentity::load_or_create(dir.path()).unwrap();
        assert_eq!(first.public_key(), second.public_key());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.path().join(PEER_IDENTITY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(!format!("{first:?}").contains("BEGIN"));
    }
}
