//! TLS 1.3 mutual authentication bound to Ed25519 peer identities.
//!
//! There is no CA: each daemon presents a self-signed Ed25519 certificate
//! ([`PeerIdentity::certificate`]) and trust is decided by **key pinning**:
//!
//! - **Client side** ([`client_config`]): the server certificate's key must equal the pinned
//!   [`PeerPublicKey`] from the peer registry. Hostnames are not used for trust. The only unpinned
//!   mode is the explicit first-contact fetch ([`ServerKeyCapture`]) used by the pairing ceremony,
//!   whose result the operator verifies out of band by fingerprint.
//! - **Server side** ([`server_config`]): a client certificate is **mandatory** and must carry an
//!   Ed25519 key that signed the handshake. Which keys are *trusted* is an application decision:
//!   the listener exposes the key as a [`PeerTlsIdentity`] request extension and the daemon
//!   compares it with the key registered for the `x-soramux-peer-id` that signed the request.
//!
//! The `ring` provider and TLS 1.3 only; handshake signatures are verified by the rustls `WebPKI`
//! helpers, so possession of the private key is always proven.

use std::fmt;
use std::sync::{Arc, Mutex};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    SignatureScheme,
};

use super::identity::{PeerIdentity, PeerPublicKey};
use crate::TransportError;

/// ALPN id for HTTP/2 (ConnectRPC unary + server streaming).
pub(crate) const ALPN_H2: &[u8] = b"h2";
/// ALPN id for HTTP/1.1 (WebSocket upgrades for `/ws/pty`).
pub(crate) const ALPN_HTTP11: &[u8] = b"http/1.1";

/// The verified Ed25519 key of a federation client, attached as a request extension by
/// [`super::PeerListener`]. It proves possession of the private key (TLS handshake signature);
/// whether the key is *trusted* is decided against the peer registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerTlsIdentity(pub PeerPublicKey);

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn algorithms(provider: &CryptoProvider) -> WebPkiSupportedAlgorithms {
    provider.signature_verification_algorithms
}

#[expect(clippy::needless_pass_by_value, reason = "used as a `map_err` adaptor")]
fn tls_error(error: Error) -> TransportError {
    TransportError::Tls(error.to_string())
}

/// Parses a presented certificate's Ed25519 key, as a rustls error.
fn certificate_key(cert: &CertificateDer<'_>) -> Result<PeerPublicKey, Error> {
    PeerPublicKey::from_certificate(cert)
        .map_err(|_| Error::InvalidCertificate(CertificateError::BadEncoding))
}

/// Requires a client certificate with an Ed25519 key that signs the handshake.
#[derive(Debug)]
struct AnyEd25519ClientVerifier {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for AnyEd25519ClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        certificate_key(end_entity).map(|_| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }
}

/// Server certificate verifier that pins (or, for first contact, captures) the server key.
struct PinnedServerVerifier {
    algorithms: WebPkiSupportedAlgorithms,
    pinned: Option<PeerPublicKey>,
    observed: Arc<Mutex<Option<PeerPublicKey>>>,
}

impl fmt::Debug for PinnedServerVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedServerVerifier")
            .field("pinned", &self.pinned)
            .finish_non_exhaustive()
    }
}

impl ServerCertVerifier for PinnedServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let key = certificate_key(end_entity)?;
        if let Ok(mut slot) = self.observed.lock() {
            *slot = Some(key);
        }
        match self.pinned {
            Some(pinned) if pinned != key => Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            )),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// Holds the key a first-contact handshake observed (see [`super::PeerClient::fetch_server_key`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct ServerKeyCapture(Arc<Mutex<Option<PeerPublicKey>>>);

impl ServerKeyCapture {
    pub(crate) fn get(&self) -> Option<PeerPublicKey> {
        self.0.lock().ok().and_then(|slot| *slot)
    }
}

/// TLS 1.3 server config: our certificate, mandatory Ed25519 client certificates, and ALPN
/// `h2` + `http/1.1`.
///
/// # Errors
/// [`TransportError::Tls`] if rustls rejects the configuration.
pub(crate) fn server_config(identity: &PeerIdentity) -> Result<ServerConfig, TransportError> {
    let provider = provider();
    let verifier = Arc::new(AnyEd25519ClientVerifier {
        algorithms: algorithms(&provider),
    });
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls_error)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.certificate()], identity.private_key_der())
        .map_err(tls_error)?;
    config.alpn_protocols = vec![ALPN_H2.to_vec(), ALPN_HTTP11.to_vec()];
    Ok(config)
}

/// TLS 1.3 client config presenting our certificate and pinning `pinned` (or capturing the key
/// into `capture` when `pinned` is `None`).
///
/// # Errors
/// [`TransportError::Tls`] if rustls rejects the configuration.
pub(crate) fn client_config(
    identity: &PeerIdentity,
    pinned: Option<PeerPublicKey>,
    capture: &ServerKeyCapture,
    alpn: &[u8],
) -> Result<ClientConfig, TransportError> {
    let provider = provider();
    let verifier = Arc::new(PinnedServerVerifier {
        algorithms: algorithms(&provider),
        pinned,
        observed: Arc::clone(&capture.0),
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(tls_error)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![identity.certificate()], identity.private_key_der())
        .map_err(tls_error)?;
    config.alpn_protocols = vec![alpn.to_vec()];
    Ok(config)
}
