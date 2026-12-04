//! Daemon-to-daemon client: HTTP/2 over pinned mTLS for ConnectRPC (unary and server
//! streaming) and HTTP/1.1 WebSocket upgrades for `/ws/pty`, every request signed with this daemon's
//! identity (`x-soramux-peer-*`).
//!
//! [`PeerClient`] keeps one multiplexed HTTP/2 connection per peer (re-dialled when it closes or
//! is [evicted](PeerClient::evict)) and implements [`connectrpc::client::ClientTransport`], so
//! generated `*ServiceClient<PeerClient>`s work unchanged. Request and response bodies are
//! passed through as streams: a proxied `WatchEvents` is relayed chunk by chunk with HTTP/2
//! flow control as backpressure, never buffered.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use connectrpc::client::{BoxFuture, ClientBody, ClientConfig, ClientTransport};
use http::uri::{Authority, PathAndQuery, Scheme};
use http::{HeaderValue, Method, Request, Response, Uri};
use http_body_util::BodyExt as _;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http2;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use super::auth::{CLUSTER_ID_HEADER, sign_request};
use super::identity::{PeerIdentity, PeerPublicKey};
use super::tls::{ALPN_H2, ALPN_HTTP11, ServerKeyCapture, client_config, negotiated_group};
use crate::crypto::PeerPqPolicy;
use crate::local::BoxError;
use crate::{TransportError, now_unix_ms};

/// Body type sent to a peer.
pub type PeerBody = UnsyncBoxBody<Bytes, BoxError>;

/// A `/ws/pty` WebSocket to a peer.
pub type PeerWebSocket = WebSocketStream<TlsStream<TcpStream>>;

/// Deadline for TCP connect + TLS handshake.
const DIAL_TIMEOUT: Duration = Duration::from_secs(10);
/// HTTP/2 keep-alive ping interval / timeout (detects dead peers on idle streams).
const KEEP_ALIVE: Duration = Duration::from_secs(20);
/// Largest single `/ws/pty` message accepted from a peer.
const MAX_WS_MESSAGE: usize = 4 * 1024 * 1024;

/// Parsed `https://host:port` endpoint.
#[derive(Debug, Clone)]
struct PeerEndpoint {
    url: String,
    host: String,
    port: u16,
    authority: Authority,
    server_name: ServerName<'static>,
}

impl PeerEndpoint {
    fn parse(url: &str) -> Result<Self, TransportError> {
        let invalid = |reason: &str| TransportError::PeerEndpoint(format!("`{url}`: {reason}"));
        let uri: Uri = url.parse().map_err(|_| invalid("not a URL"))?;
        if uri.scheme() != Some(&Scheme::HTTPS) {
            return Err(invalid("peer endpoints must use https://"));
        }
        if uri.path_and_query().is_some_and(|p| p.as_str() != "/") {
            return Err(invalid("peer endpoints must not have a path or query"));
        }
        let authority = uri
            .authority()
            .cloned()
            .ok_or_else(|| invalid("missing host"))?;
        if authority.as_str().contains('@') {
            return Err(invalid("peer endpoints must not carry credentials"));
        }
        let host = authority
            .host()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        if host.is_empty() {
            return Err(invalid("missing host"));
        }
        let port = authority.port_u16().unwrap_or(443);
        let server_name =
            ServerName::try_from(host.clone()).map_err(|_| invalid("invalid host name"))?;
        Ok(Self {
            url: format!("https://{authority}"),
            host,
            port,
            authority,
            server_name,
        })
    }
}

/// Validates a peer endpoint URL (`https://host[:port]`, no path, no credentials).
///
/// # Errors
/// [`TransportError::PeerEndpoint`] describing the problem.
pub fn validate_peer_endpoint(url: &str) -> Result<String, TransportError> {
    PeerEndpoint::parse(url).map(|e| e.url)
}

struct Inner {
    endpoint: PeerEndpoint,
    identity: Arc<PeerIdentity>,
    self_id: String,
    server_key: PeerPublicKey,
    h2: TlsConnector,
    h1: TlsConnector,
    connection: tokio::sync::Mutex<Option<http2::SendRequest<PeerBody>>>,
}

/// A pinned, authenticated client for one peer daemon. Cheap to clone.
#[derive(Clone)]
pub struct PeerClient {
    inner: Arc<Inner>,
}

impl fmt::Debug for PeerClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeerClient")
            .field("endpoint", &self.inner.endpoint.url)
            .field("server_key", &self.inner.server_key)
            .finish_non_exhaustive()
    }
}

fn connector(
    identity: &PeerIdentity,
    pinned: Option<PeerPublicKey>,
    capture: &ServerKeyCapture,
    alpn: &[u8],
    policy: PeerPqPolicy,
) -> Result<TlsConnector, TransportError> {
    Ok(TlsConnector::from(Arc::new(client_config(
        identity, pinned, capture, alpn, policy,
    )?)))
}

async fn dial(
    endpoint: &PeerEndpoint,
    tls: &TlsConnector,
) -> Result<TlsStream<TcpStream>, TransportError> {
    let connect = async {
        let tcp = TcpStream::connect((endpoint.host.as_str(), endpoint.port))
            .await
            .map_err(|source| TransportError::PeerConnect {
                endpoint: endpoint.url.clone(),
                source,
            })?;
        if let Err(error) = tcp.set_nodelay(true) {
            tracing::debug!(%error, "cannot set TCP_NODELAY on a peer connection");
        }
        let stream = tls
            .connect(endpoint.server_name.clone(), tcp)
            .await
            .map_err(|source| TransportError::PeerHandshake {
                endpoint: endpoint.url.clone(),
                source,
            })?;
        tracing::debug!(
            endpoint = %endpoint.url,
            kx_group = ?negotiated_group(stream.get_ref().1),
            "peer TLS handshake completed"
        );
        Ok(stream)
    };
    tokio::time::timeout(DIAL_TIMEOUT, connect)
        .await
        .map_err(|_| TransportError::PeerTimeout {
            endpoint: endpoint.url.clone(),
        })?
}

impl PeerClient {
    /// A client for the peer at `endpoint_url` whose TLS key must be `server_key`, signing
    /// requests as `self_id` with `identity` and offering `policy`'s key-exchange groups. No I/O
    /// happens until the first request.
    ///
    /// # Errors
    /// [`TransportError::PeerEndpoint`] for an invalid URL, [`TransportError::Tls`] for an
    /// unusable identity.
    pub fn new(
        endpoint_url: &str,
        server_key: PeerPublicKey,
        identity: Arc<PeerIdentity>,
        self_id: impl Into<String>,
        policy: PeerPqPolicy,
    ) -> Result<Self, TransportError> {
        let endpoint = PeerEndpoint::parse(endpoint_url)?;
        let capture = ServerKeyCapture::default();
        let h2 = connector(&identity, Some(server_key), &capture, ALPN_H2, policy)?;
        let h1 = connector(&identity, Some(server_key), &capture, ALPN_HTTP11, policy)?;
        Ok(Self {
            inner: Arc::new(Inner {
                endpoint,
                identity,
                self_id: self_id.into(),
                server_key,
                h2,
                h1,
                connection: tokio::sync::Mutex::new(None),
            }),
        })
    }

    /// First contact for pairing: completes an (unpinned) mTLS handshake with `endpoint_url` and
    /// returns the Ed25519 key the server proved it holds. The caller must have the operator
    /// verify its fingerprint out of band before trusting it.
    ///
    /// # Errors
    /// Connection, handshake or timeout failures.
    pub async fn fetch_server_key(
        endpoint_url: &str,
        identity: &PeerIdentity,
        policy: PeerPqPolicy,
    ) -> Result<PeerPublicKey, TransportError> {
        let endpoint = PeerEndpoint::parse(endpoint_url)?;
        let capture = ServerKeyCapture::default();
        let tls = connector(identity, None, &capture, ALPN_H2, policy)?;
        drop(dial(&endpoint, &tls).await?);
        capture.get().ok_or(TransportError::PeerKey(
            "the peer presented no Ed25519 certificate",
        ))
    }

    /// The normalized endpoint URL (`https://host:port`).
    #[must_use]
    pub fn endpoint_url(&self) -> &str {
        &self.inner.endpoint.url
    }

    /// The pinned server key.
    #[must_use]
    pub fn server_key(&self) -> PeerPublicKey {
        self.inner.server_key
    }

    /// A [`ClientConfig`] whose base URI is this peer's endpoint.
    #[must_use]
    pub fn client_config(&self) -> ClientConfig {
        let uri = Uri::builder()
            .scheme(Scheme::HTTPS)
            .authority(self.inner.endpoint.authority.clone())
            .path_and_query("/")
            .build()
            .unwrap_or_else(|_| Uri::from_static("https://peer.invalid/"));
        ClientConfig::new(uri)
    }

    /// Drops the pooled HTTP/2 connection (e.g. after a failed health probe). In-flight streams
    /// keep running; the next request dials a fresh connection.
    pub async fn evict(&self) {
        self.inner.connection.lock().await.take();
    }

    async fn sender(&self, fresh: bool) -> Result<http2::SendRequest<PeerBody>, TransportError> {
        let mut slot = self.inner.connection.lock().await;
        if !fresh
            && let Some(sender) = slot.as_ref()
            && !sender.is_closed()
        {
            return Ok(sender.clone());
        }
        let tls = dial(&self.inner.endpoint, &self.inner.h2).await?;
        if tls.get_ref().1.alpn_protocol() != Some(ALPN_H2) {
            return Err(TransportError::PeerProtocol(
                "the peer did not negotiate HTTP/2",
            ));
        }
        let (sender, connection) = http2::Builder::new(TokioExecutor::new())
            .timer(TokioTimer::new())
            .keep_alive_interval(KEEP_ALIVE)
            .keep_alive_timeout(KEEP_ALIVE)
            .keep_alive_while_idle(true)
            .handshake::<_, PeerBody>(TokioIo::new(tls))
            .await
            .map_err(TransportError::PeerHttp)?;
        let url = self.inner.endpoint.url.clone();
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                tracing::debug!(endpoint = %url, %error, "peer HTTP/2 connection ended");
            }
        });
        *slot = Some(sender.clone());
        Ok(sender)
    }

    /// Sends one request to the peer. The URI's path and query are kept; scheme and authority
    /// become the peer's, `Host` is dropped, any `x-soramux-peer-*` headers are replaced by this
    /// daemon's signature (the `x-cluster-id` header must already hold its final value).
    ///
    /// Only a connection that fails *before* the request is sent is retried (once), so
    /// non-idempotent mutations are never replayed.
    ///
    /// # Errors
    /// Connection / TLS / HTTP/2 failures (the response status is returned as-is).
    pub async fn send(
        &self,
        mut request: Request<PeerBody>,
    ) -> Result<Response<Incoming>, TransportError> {
        let path = request
            .uri()
            .path_and_query()
            .cloned()
            .unwrap_or_else(|| PathAndQuery::from_static("/"));
        let uri = Uri::builder()
            .scheme(Scheme::HTTPS)
            .authority(self.inner.endpoint.authority.clone())
            .path_and_query(path)
            .build()
            .map_err(|_| TransportError::InvalidUri)?;
        *request.uri_mut() = uri;
        *request.version_mut() = http::Version::HTTP_2;
        request.headers_mut().remove(http::header::HOST);
        let method = request.method().clone();
        let uri = request.uri().clone();
        sign_request(
            &self.inner.identity,
            &self.inner.self_id,
            &method,
            &uri,
            request.headers_mut(),
            now_unix_ms(),
        );

        let mut sender = self.sender(false).await?;
        if sender.ready().await.is_err() {
            sender = self.sender(true).await?;
            sender.ready().await.map_err(TransportError::PeerHttp)?;
        }
        sender
            .send_request(request)
            .await
            .map_err(TransportError::PeerHttp)
    }

    /// Opens a signed WebSocket to `path_and_query` (e.g. `/ws/pty?session_id=…`) on the peer,
    /// with `x-cluster-id: cluster_id`.
    ///
    /// # Errors
    /// Connection / TLS failures, or [`TransportError::PeerWebSocket`] when the peer refuses
    /// the upgrade (its HTTP status is in the message).
    pub async fn connect_websocket(
        &self,
        path_and_query: &str,
        cluster_id: &str,
    ) -> Result<PeerWebSocket, TransportError> {
        let url = format!("wss://{}{path_and_query}", self.inner.endpoint.authority);
        let mut request = url
            .into_client_request()
            .map_err(|e| TransportError::PeerWebSocket(e.to_string()))?;
        let cluster = HeaderValue::try_from(cluster_id).map_err(|_| TransportError::InvalidUri)?;
        request.headers_mut().insert(CLUSTER_ID_HEADER, cluster);
        let uri = request.uri().clone();
        sign_request(
            &self.inner.identity,
            &self.inner.self_id,
            &Method::GET,
            &uri,
            request.headers_mut(),
            now_unix_ms(),
        );
        let tls = dial(&self.inner.endpoint, &self.inner.h1).await?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_WS_MESSAGE))
            .max_frame_size(Some(MAX_WS_MESSAGE));
        let (socket, _response) =
            tokio_tungstenite::client_async_with_config(request, tls, Some(config))
                .await
                .map_err(|error| match error {
                    tokio_tungstenite::tungstenite::Error::Http(response) => {
                        TransportError::PeerWebSocket(format!(
                            "peer refused the upgrade with HTTP {}",
                            response.status()
                        ))
                    }
                    other => TransportError::PeerWebSocket(other.to_string()),
                })?;
        Ok(socket)
    }
}

impl ClientTransport for PeerClient {
    type ResponseBody = Incoming;
    type Error = TransportError;

    fn send(
        &self,
        request: Request<ClientBody>,
    ) -> BoxFuture<'static, Result<Response<Self::ResponseBody>, Self::Error>> {
        let client = self.clone();
        Box::pin(async move {
            let request =
                request.map(|body| body.map_err(|e| Box::new(e) as BoxError).boxed_unsync());
            Self::send(&client, request).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_validation() {
        assert_eq!(
            validate_peer_endpoint("https://peer.lan:7443").unwrap(),
            "https://peer.lan:7443"
        );
        assert_eq!(
            validate_peer_endpoint("https://[::1]:7443/").unwrap(),
            "https://[::1]:7443"
        );
        assert!(validate_peer_endpoint("http://peer.lan:7443").is_err());
        assert!(validate_peer_endpoint("https://peer.lan/x").is_err());
        assert!(validate_peer_endpoint("https://u:p@peer.lan").is_err());
        assert!(validate_peer_endpoint("nonsense").is_err());
    }
}
