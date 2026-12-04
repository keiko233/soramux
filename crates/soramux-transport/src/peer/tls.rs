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
//! TLS 1.3 only on the shared `aws-lc-rs` provider ([`peer_crypto_provider`]), whose key-exchange
//! groups follow the configured [`PeerPqPolicy`]: hybrid post-quantum `X25519MLKEM768` first,
//! with an `X25519` fallback unless the policy is [`PeerPqPolicy::Required`] (ADR 0013).
//! Handshake signatures are verified by the rustls `WebPKI` helpers, so possession of the
//! private key is always proven.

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
use crate::crypto::{PeerPqPolicy, peer_crypto_provider};

/// ALPN id for HTTP/2 (ConnectRPC unary + server streaming).
pub(crate) const ALPN_H2: &[u8] = b"h2";
/// ALPN id for HTTP/1.1 (WebSocket upgrades for `/ws/pty`).
pub(crate) const ALPN_HTTP11: &[u8] = b"http/1.1";

/// The verified Ed25519 key of a federation client, attached as a request extension by
/// [`super::PeerListener`]. It proves possession of the private key (TLS handshake signature);
/// whether the key is *trusted* is decided against the peer registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerTlsIdentity(pub PeerPublicKey);

fn algorithms(provider: &CryptoProvider) -> WebPkiSupportedAlgorithms {
    provider.signature_verification_algorithms
}

/// The key-exchange group a completed handshake negotiated (`None` before completion).
pub(crate) fn negotiated_group(conn: &rustls::CommonState) -> Option<rustls::NamedGroup> {
    conn.negotiated_key_exchange_group()
        .map(rustls::crypto::SupportedKxGroup::name)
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

/// TLS 1.3 server config with `policy`'s key-exchange groups: our certificate, mandatory Ed25519 client certificates, and ALPN
/// `h2` + `http/1.1`.
///
/// # Errors
/// [`TransportError::Tls`] if rustls rejects the configuration.
pub(crate) fn server_config(
    identity: &PeerIdentity,
    policy: PeerPqPolicy,
) -> Result<ServerConfig, TransportError> {
    server_config_with(identity, peer_crypto_provider(policy))
}

fn server_config_with(
    identity: &PeerIdentity,
    provider: Arc<CryptoProvider>,
) -> Result<ServerConfig, TransportError> {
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

/// TLS 1.3 client config with `policy`'s key-exchange groups, presenting our certificate and pinning `pinned` (or capturing the key
/// into `capture` when `pinned` is `None`).
///
/// # Errors
/// [`TransportError::Tls`] if rustls rejects the configuration.
pub(crate) fn client_config(
    identity: &PeerIdentity,
    pinned: Option<PeerPublicKey>,
    capture: &ServerKeyCapture,
    alpn: &[u8],
    policy: PeerPqPolicy,
) -> Result<ClientConfig, TransportError> {
    client_config_with(
        identity,
        pinned,
        capture,
        alpn,
        peer_crypto_provider(policy),
    )
}

fn client_config_with(
    identity: &PeerIdentity,
    pinned: Option<PeerPublicKey>,
    capture: &ServerKeyCapture,
    alpn: &[u8],
    provider: Arc<CryptoProvider>,
) -> Result<ClientConfig, TransportError> {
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

#[cfg(test)]
mod tests {
    use rustls::NamedGroup;
    use rustls::crypto::aws_lc_rs::{self, kx_group};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    use super::*;

    /// A provider that only offers classical `X25519` (a pre-ADR-0013 peer).
    fn classical_only() -> Arc<CryptoProvider> {
        Arc::new(CryptoProvider {
            kx_groups: vec![kx_group::X25519],
            ..aws_lc_rs::default_provider()
        })
    }

    /// Runs one mTLS handshake over an in-memory pipe and returns the group both sides
    /// negotiated, or `Err` if either side rejected the handshake.
    async fn handshake(
        server: Arc<CryptoProvider>,
        client: Arc<CryptoProvider>,
    ) -> Result<NamedGroup, String> {
        let server_identity = PeerIdentity::generate().unwrap();
        let client_identity = PeerIdentity::generate().unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(
            server_config_with(&server_identity, server).unwrap(),
        ));
        let capture = ServerKeyCapture::default();
        let connector = TlsConnector::from(Arc::new(
            client_config_with(
                &client_identity,
                Some(server_identity.public_key()),
                &capture,
                ALPN_H2,
                client,
            )
            .unwrap(),
        ));
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(async move {
            let mut tls = acceptor
                .accept(server_io)
                .await
                .map_err(|e| e.to_string())?;
            let group = negotiated_group(tls.get_ref().1);
            let mut byte = [0_u8; 1];
            tls.read_exact(&mut byte).await.map_err(|e| e.to_string())?;
            Ok::<_, String>(group)
        });
        let server_name = ServerName::try_from("peer.invalid").unwrap();
        let client_result = connector.connect(server_name, client_io).await;
        // Keep the client side open until the server finished (it may still write tickets).
        let mut client_stream = None;
        let client_group = match client_result {
            Ok(mut tls) => {
                let group = negotiated_group(tls.get_ref().1);
                // TLS 1.3 client auth is only verified once the server reads application data.
                let _ = tls.write_all(b"x").await;
                let _ = tls.flush().await;
                client_stream = Some(tls);
                Ok(group)
            }
            Err(error) => Err(error.to_string()),
        };
        let server_group = server_task.await.unwrap();
        drop(client_stream);
        let (client_group, server_group) = (client_group?, server_group?);
        assert_eq!(client_group, server_group, "both sides agree on the group");
        client_group.ok_or_else(|| "no group negotiated".to_owned())
    }

    #[tokio::test]
    async fn preferred_peers_negotiate_hybrid_mlkem() {
        let group = handshake(
            peer_crypto_provider(PeerPqPolicy::Preferred),
            peer_crypto_provider(PeerPqPolicy::Preferred),
        )
        .await
        .unwrap();
        assert_eq!(group, NamedGroup::X25519MLKEM768);
    }

    #[tokio::test]
    async fn required_and_preferred_interoperate_on_hybrid_mlkem() {
        for (server, client) in [
            (PeerPqPolicy::Required, PeerPqPolicy::Preferred),
            (PeerPqPolicy::Preferred, PeerPqPolicy::Required),
            (PeerPqPolicy::Required, PeerPqPolicy::Required),
        ] {
            let group = handshake(peer_crypto_provider(server), peer_crypto_provider(client))
                .await
                .unwrap();
            assert_eq!(
                group,
                NamedGroup::X25519MLKEM768,
                "{server} server, {client} client"
            );
        }
    }

    #[tokio::test]
    async fn preferred_falls_back_to_x25519_for_classical_peers() {
        let as_server = handshake(
            peer_crypto_provider(PeerPqPolicy::Preferred),
            classical_only(),
        )
        .await
        .unwrap();
        assert_eq!(as_server, NamedGroup::X25519);
        let as_client = handshake(
            classical_only(),
            peer_crypto_provider(PeerPqPolicy::Preferred),
        )
        .await
        .unwrap();
        assert_eq!(as_client, NamedGroup::X25519);
    }

    #[tokio::test]
    async fn required_rejects_classical_peers() {
        let as_server = handshake(
            peer_crypto_provider(PeerPqPolicy::Required),
            classical_only(),
        )
        .await;
        assert!(
            as_server
                .as_ref()
                .is_err_and(|e| e.contains("HandshakeFailure")),
            "required server accepted {as_server:?}"
        );
        let as_client = handshake(
            classical_only(),
            peer_crypto_provider(PeerPqPolicy::Required),
        )
        .await;
        assert!(
            as_client
                .as_ref()
                .is_err_and(|e| e.contains("HandshakeFailure")),
            "required client accepted {as_client:?}"
        );
    }
}
