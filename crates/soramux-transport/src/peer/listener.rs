//! Opt-in federation listener (`soramuxd --peer-listen <addr>`).
//!
//! HTTPS with **mandatory** mutual TLS 1.3: every connection must present an Ed25519 client
//! certificate that signs the handshake. Requests are served with HTTP/2 or HTTP/1.1 (ALPN; the
//! latter carries the `/ws/pty` WebSocket upgrade) and tagged with
//! [`TransportKind::PeerFederation`] plus the client's [`PeerTlsIdentity`]. The router then
//! requires the signed `x-soramux-peer-*` headers of a registered peer whose key equals the TLS
//! key. The listener is never opened unless federation is configured, so the default daemon
//! still opens zero TCP ports.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use http::{Request, Response};
use hyper::body::{Body, Bytes, Incoming};
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;
use tower::Service;

use super::identity::{PeerIdentity, PeerPublicKey};
use super::tls::{PeerTlsIdentity, negotiated_group, server_config};
use crate::crypto::PeerPqPolicy;
use crate::local::{BoxError, serve_tagged_connection};
use crate::web::is_transient_accept_error;
use crate::{TransportError, TransportKind};

/// Deadline for a client to complete the TLS handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// A bound federation listener.
pub struct PeerListener {
    listener: tokio::net::TcpListener,
    addr: SocketAddr,
    acceptor: TlsAcceptor,
}

impl std::fmt::Debug for PeerListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerListener")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl PeerListener {
    /// Binds `addr` and prepares the mTLS acceptor for `identity`, accepting only `policy`'s
    /// key-exchange groups.
    ///
    /// # Errors
    /// [`TransportError::Io`] if the address cannot be bound, [`TransportError::Tls`] for an
    /// unusable identity.
    pub async fn bind(
        addr: SocketAddr,
        identity: &PeerIdentity,
        policy: PeerPqPolicy,
    ) -> Result<Self, TransportError> {
        let acceptor = TlsAcceptor::from(Arc::new(server_config(identity, policy)?));
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|source| TransportError::Io {
                context: "binding the federation peer listener",
                source,
            })?;
        let addr = listener.local_addr().map_err(|source| TransportError::Io {
            context: "reading the federation peer listener address",
            source,
        })?;
        Ok(Self {
            listener,
            addr,
            acceptor,
        })
    }

    /// The bound address (with the OS-assigned port when binding port `0`).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Serves `service` until `shutdown`. Connections that fail the mTLS handshake are dropped
    /// before any HTTP is read.
    ///
    /// # Errors
    /// [`TransportError::Accept`] if the listener itself fails.
    pub async fn serve<S, B>(
        self,
        service: S,
        shutdown: CancellationToken,
    ) -> Result<(), TransportError>
    where
        S: Service<Request<Incoming>, Response = Response<B>> + Clone + Send + 'static,
        S::Future: Send + 'static,
        S::Error: Into<BoxError> + Send + 'static,
        B: Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                accepted = self.listener.accept() => {
                    let (stream, remote) = match accepted {
                        Ok(pair) => pair,
                        Err(source) if is_transient_accept_error(&source) => {
                            tracing::debug!(error = %source, "peer listener accept failed; retrying");
                            continue;
                        }
                        Err(source) => {
                            tracing::warn!(error = %source, "peer listener accept failed");
                            return Err(TransportError::Accept(source));
                        }
                    };
                    if let Err(error) = stream.set_nodelay(true) {
                        tracing::debug!(%error, "cannot set TCP_NODELAY on a peer connection");
                    }
                    let acceptor = self.acceptor.clone();
                    let connection_service = service.clone();
                    let connection_shutdown = shutdown.child_token();
                    tasks.spawn(async move {
                        let tls = match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                            Ok(Ok(tls)) => tls,
                            Ok(Err(error)) => {
                                tracing::debug!(%remote, %error, "peer TLS handshake rejected");
                                return;
                            }
                            Err(_) => {
                                tracing::debug!(%remote, "peer TLS handshake timed out");
                                return;
                            }
                        };
                        let conn = tls.get_ref().1;
                        tracing::debug!(
                            %remote,
                            kx_group = ?negotiated_group(conn),
                            "peer TLS handshake completed"
                        );
                        let key = conn
                            .peer_certificates()
                            .and_then(|certs| certs.first())
                            .and_then(|cert| PeerPublicKey::from_certificate(cert).ok());
                        let Some(key) = key else {
                            tracing::debug!(%remote, "peer presented no usable client certificate");
                            return;
                        };
                        if let Err(error) = serve_tagged_connection(
                            tls,
                            connection_service,
                            TransportKind::PeerFederation,
                            Some(PeerTlsIdentity(key)),
                            connection_shutdown,
                        )
                        .await
                        {
                            tracing::debug!(%remote, %error, "peer connection closed with error");
                        }
                    });
                }
                Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(error) = joined {
                        tracing::debug!(%error, "peer connection task failed");
                    }
                }
            }
        }
        tracing::debug!(addr = %self.addr, "federation peer listener shutting down");
        while tasks.join_next().await.is_some() {}
        Ok(())
    }
}
