//! Hardened `--web` loopback bridge (docs/SPEC.md §6.2,
//! docs/protocols/connectrpc-and-pty.md#--web-loopback-bridge).
//!
//! The bridge is the only TCP surface the daemon ever opens, and only when the operator asks
//! for it. It binds an ephemeral **loopback** port and defends the browser-facing surface in
//! layers:
//!
//! 1. **Host allowlist** (DNS-rebinding defense): only `127.0.0.1:<port>`, `localhost:<port>`
//!    and `[::1]:<port>` are served; anything else — or no `Host` at all — is `403`.
//! 2. **Origin exact match** (CSRF / cross-site WebSocket hijacking defense): when `Origin` is
//!    present it must be exactly `http://127.0.0.1:<port>`, `http://localhost:<port>` or
//!    `http://[::1]:<port>`; anything else is `403`. This runs **before** a WebSocket upgrade.
//! 3. **Bearer token**: a 256-bit CSPRNG [`WebToken`] handed to the operator in the URL
//!    fragment (`http://127.0.0.1:<port>/#token=…`, never sent to servers, logs or `Referer`).
//!    The token check itself belongs to the router, which knows which routes need it; the
//!    listener tags every request with [`TransportKind::WebLoopback`] so it can tell.
//!
//! Layers 1 and 2 are enforced here by [`WebListener::serve`] for every request, so no router
//! served on the bridge can forget them.

use std::fmt;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::header::{CACHE_CONTROL, CONTENT_TYPE, HOST, ORIGIN};
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode, Uri};
use http_body_util::{Either, Full};
use hyper::body::{Body, Bytes, Incoming};
use subtle::ConstantTimeEq as _;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tower::Service;

use crate::local::{BoxError, serve_http_connection};
use crate::{TransportError, TransportKind};

/// Bytes of CSPRNG entropy in a [`WebToken`].
const TOKEN_BYTES: usize = 32;

/// Hostnames served by the bridge. Combined with the bound port they form the Host allowlist
/// and (prefixed with `http://`) the Origin allowlist.
const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];

/// The loopback bearer token for one `--web` bridge.
///
/// 32 bytes from the operating-system CSPRNG, base64url without padding (43 characters). It
/// lives only in this process's memory and the operator URL; restarting the daemon rotates it.
/// [`fmt::Debug`] redacts it, so it never reaches `tracing` through a derived `Debug`.
#[derive(Clone)]
pub struct WebToken(String);

impl WebToken {
    /// Generates a fresh token from the operating-system CSPRNG.
    ///
    /// # Errors
    /// [`TransportError::WebTokenGeneration`] if the CSPRNG is unavailable.
    pub fn generate() -> Result<Self, TransportError> {
        let mut bytes = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes).map_err(TransportError::WebTokenGeneration)?;
        Ok(Self(URL_SAFE_NO_PAD.encode(bytes)))
    }

    /// The token text, for the operator URL only. Never log it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Constant-time comparison against a presented token.
    ///
    /// Only the (public, fixed) token length can leak through timing; the content cannot.
    #[must_use]
    pub fn verify(&self, candidate: &str) -> bool {
        self.0.as_bytes().ct_eq(candidate.as_bytes()).into()
    }
}

impl fmt::Debug for WebToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WebToken(<redacted>)")
    }
}

/// Configuration for [`WebListener::bind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebBridgeConfig {
    /// Address to bind. Must be a loopback address; defaults to `127.0.0.1:0` (an ephemeral
    /// port chosen by the OS).
    pub bind: SocketAddr,
}

impl Default for WebBridgeConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        }
    }
}

/// Why the bridge refused a request before routing it. Every variant maps to `403 Forbidden`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WebRejection {
    /// Neither a `Host` header nor an absolute-form / `:authority` request target.
    #[error("missing Host")]
    MissingHost,
    /// More than one `Host` header.
    #[error("duplicate Host headers")]
    DuplicateHost,
    /// `Host` (or the request authority) is not a loopback name with the bridge's port.
    #[error("Host is not allowed")]
    ForbiddenHost,
    /// More than one `Origin` header.
    #[error("duplicate Origin headers")]
    DuplicateOrigin,
    /// `Origin` is present but is not the bridge's own loopback origin.
    #[error("cross-origin request is not allowed")]
    ForbiddenOrigin,
}

/// Host allowlist + Origin exact-match policy for a bridge bound to one port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebGuard {
    hosts: [String; 3],
    origins: [String; 3],
}

impl WebGuard {
    /// The policy for a bridge listening on `port`.
    #[must_use]
    pub fn new(port: u16) -> Self {
        Self {
            hosts: LOOPBACK_HOSTS.map(|host| format!("{host}:{port}")),
            origins: LOOPBACK_HOSTS.map(|host| format!("http://{host}:{port}")),
        }
    }

    /// Whether `host` (a `Host` header or request authority) is exactly one of
    /// `127.0.0.1:<port>`, `localhost:<port>` or `[::1]:<port>`, ignoring ASCII case.
    #[must_use]
    pub fn is_allowed_host(&self, host: &str) -> bool {
        self.hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host))
    }

    /// Whether `origin` is exactly one of `http://127.0.0.1:<port>`, `http://localhost:<port>`
    /// or `http://[::1]:<port>`, ignoring ASCII case. `null`, other schemes, other ports, paths
    /// and trailing slashes are all rejected.
    #[must_use]
    pub fn is_allowed_origin(&self, origin: &str) -> bool {
        self.origins
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(origin))
    }

    /// Applies the Host allowlist and Origin exact match to one request.
    ///
    /// Both the `Host` header (HTTP/1.1) and the request-target authority (HTTP/1.1
    /// absolute-form, HTTP/2 `:authority`) are checked when present; at least one is required.
    ///
    /// # Errors
    /// The [`WebRejection`] to answer with `403 Forbidden`.
    pub fn check(&self, uri: &Uri, headers: &HeaderMap) -> Result<(), WebRejection> {
        let host = single(headers, &HOST).map_err(|()| WebRejection::DuplicateHost)?;
        let authority = uri.authority().map(http::uri::Authority::as_str);
        if host.is_none() && authority.is_none() {
            return Err(WebRejection::MissingHost);
        }
        if let Some(host) = host
            && !host.to_str().is_ok_and(|h| self.is_allowed_host(h))
        {
            return Err(WebRejection::ForbiddenHost);
        }
        if let Some(authority) = authority
            && !self.is_allowed_host(authority)
        {
            return Err(WebRejection::ForbiddenHost);
        }
        if let Some(origin) =
            single(headers, &ORIGIN).map_err(|()| WebRejection::DuplicateOrigin)?
            && !origin.to_str().is_ok_and(|o| self.is_allowed_origin(o))
        {
            return Err(WebRejection::ForbiddenOrigin);
        }
        Ok(())
    }
}

/// The only value of `name`, `Ok(None)` if absent, `Err(())` if repeated.
fn single<'a>(
    headers: &'a HeaderMap,
    name: &http::header::HeaderName,
) -> Result<Option<&'a HeaderValue>, ()> {
    let mut values = headers.get_all(name).iter();
    let first = values.next();
    if values.next().is_some() {
        return Err(());
    }
    Ok(first)
}

/// Response body of a bridge-served request: the router's own body, or a `403` refusal.
pub type WebBody<B> = Either<B, Full<Bytes>>;

fn forbidden<B>(rejection: WebRejection) -> Response<WebBody<B>> {
    let mut response = Response::new(Either::Right(Full::new(Bytes::from(format!(
        "403 Forbidden: {rejection}\n"
    )))));
    *response.status_mut() = StatusCode::FORBIDDEN;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Tower service that refuses requests failing the [`WebGuard`] before they reach `inner`.
#[derive(Debug, Clone)]
struct Guarded<S> {
    inner: S,
    guard: WebGuard,
}

impl<S, B> Service<Request<Incoming>> for Guarded<S>
where
    S: Service<Request<Incoming>, Response = Response<B>> + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    B: Send + 'static,
{
    type Response = Response<WebBody<B>>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<Incoming>) -> Self::Future {
        if let Err(rejection) = self.guard.check(request.uri(), request.headers()) {
            // Never log the request target or headers: a token could be in either.
            tracing::debug!(%rejection, "web bridge refused a request");
            return Box::pin(std::future::ready(Ok(forbidden(rejection))));
        }
        let future = self.inner.call(request);
        Box::pin(async move { future.await.map(|r| r.map(Either::Left)) })
    }
}

/// A bound `--web` loopback listener and its bearer token.
pub struct WebListener {
    listener: tokio::net::TcpListener,
    addr: SocketAddr,
    token: WebToken,
}

impl fmt::Debug for WebListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebListener")
            .field("addr", &self.addr)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl WebListener {
    /// Binds the loopback TCP listener and generates its bearer token.
    ///
    /// # Errors
    /// [`TransportError::NonLoopbackBind`] for a non-loopback address,
    /// [`TransportError::WebTokenGeneration`] if the CSPRNG fails, or
    /// [`TransportError::Io`] if the bind fails.
    pub async fn bind(config: WebBridgeConfig) -> Result<Self, TransportError> {
        if !config.bind.ip().is_loopback() {
            return Err(TransportError::NonLoopbackBind { addr: config.bind });
        }
        let token = WebToken::generate()?;
        let listener = tokio::net::TcpListener::bind(config.bind)
            .await
            .map_err(|source| TransportError::Io {
                context: "binding the loopback web listener",
                source,
            })?;
        let addr = listener.local_addr().map_err(|source| TransportError::Io {
            context: "reading the loopback web listener address",
            source,
        })?;
        Ok(Self {
            listener,
            addr,
            token,
        })
    }

    /// The bound loopback address (with the OS-assigned port).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// The bearer token required by the router on this bridge.
    #[must_use]
    pub fn token(&self) -> &WebToken {
        &self.token
    }

    /// The operator URL `http://127.0.0.1:<port>/#token=<token>`. Contains the token: print it
    /// once for the operator, never log it.
    #[must_use]
    pub fn url(&self) -> String {
        operator_url(self.addr, &self.token)
    }

    /// The Host / Origin policy for this listener's port.
    #[must_use]
    pub fn guard(&self) -> WebGuard {
        WebGuard::new(self.addr.port())
    }

    /// Serves `service` over HTTP/1.1 + h2c until `shutdown`, refusing (`403`) every request
    /// that fails the Host allowlist or Origin exact match and tagging the rest with
    /// [`TransportKind::WebLoopback`]. WebSocket upgrades stay enabled for `/ws/pty`; they are
    /// checked like any other request **before** the upgrade.
    ///
    /// The returned future completes after every accepted connection has drained.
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
        let guarded = Guarded {
            inner: service,
            guard: self.guard(),
        };
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                accepted = self.listener.accept() => {
                    let (stream, peer) = match accepted {
                        Ok(pair) => pair,
                        Err(source) if is_transient_accept_error(&source) => {
                            tracing::debug!(error = %source, "web bridge accept failed; retrying");
                            continue;
                        }
                        Err(source) => {
                            tracing::warn!(error = %source, "web bridge accept failed");
                            return Err(TransportError::Accept(source));
                        }
                    };
                    // Unreachable for a loopback bind, but cheap defense in depth.
                    if !peer.ip().is_loopback() {
                        tracing::warn!(%peer, "rejecting non-loopback web bridge peer");
                        continue;
                    }
                    if let Err(error) = stream.set_nodelay(true) {
                        tracing::debug!(%error, "cannot set TCP_NODELAY on a web bridge connection");
                    }
                    let connection_service = guarded.clone();
                    let connection_shutdown = shutdown.child_token();
                    tasks.spawn(async move {
                        if let Err(error) = serve_http_connection(
                            stream,
                            connection_service,
                            TransportKind::WebLoopback,
                            connection_shutdown,
                        )
                        .await
                        {
                            tracing::debug!(%error, "web bridge connection closed with error");
                        }
                    });
                }
                Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(error) = joined {
                        tracing::debug!(%error, "web bridge connection task failed");
                    }
                }
            }
        }

        tracing::debug!(addr = %self.addr, "web bridge listener shutting down");
        while tasks.join_next().await.is_some() {}
        Ok(())
    }
}

/// `http://<addr>/#token=<token>` (IPv6 addresses are bracketed).
#[must_use]
pub fn operator_url(addr: SocketAddr, token: &WebToken) -> String {
    format!("http://{addr}/#token={}", token.expose())
}

/// Per-connection accept errors that must not take the whole listener down.
pub(crate) fn is_transient_accept_error(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        error.kind(),
        ErrorKind::Interrupted | ErrorKind::ConnectionAborted | ErrorKind::ConnectionReset
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    fn path() -> Uri {
        Uri::from_static("/soramux.v1.ClusterService/GetClusterInfo")
    }

    #[test]
    fn host_allowlist_is_exact_and_case_insensitive() {
        let guard = WebGuard::new(4321);
        for ok in [
            "127.0.0.1:4321",
            "localhost:4321",
            "LocalHost:4321",
            "[::1]:4321",
        ] {
            assert!(guard.is_allowed_host(ok), "{ok}");
        }
        for bad in [
            "evil.com",
            "evil.com:4321",
            "127.0.0.1",
            "localhost",
            "127.0.0.1:4322",
            "127.0.0.1:43210",
            "localhost.:4321",
            "localhost.evil.com:4321",
            "127.0.0.2:4321",
            "0.0.0.0:4321",
            "[::1]",
            "::1:4321",
            "user@127.0.0.1:4321",
            "127.0.0.1:4321 ",
            "",
        ] {
            assert!(!guard.is_allowed_host(bad), "{bad}");
        }
    }

    #[test]
    fn origin_is_exact_match() {
        let guard = WebGuard::new(4321);
        for ok in [
            "http://127.0.0.1:4321",
            "http://localhost:4321",
            "HTTP://LOCALHOST:4321",
            "http://[::1]:4321",
        ] {
            assert!(guard.is_allowed_origin(ok), "{ok}");
        }
        for bad in [
            "https://evil.com",
            "http://evil.com:4321",
            "https://127.0.0.1:4321",
            "http://127.0.0.1:4321/",
            "http://127.0.0.1",
            "http://127.0.0.1:1234",
            "http://localhost.evil.com:4321",
            "null",
            "",
        ] {
            assert!(!guard.is_allowed_origin(bad), "{bad}");
        }
    }

    #[test]
    fn check_enforces_host_and_origin() {
        let guard = WebGuard::new(4321);
        assert_eq!(
            guard.check(&path(), &headers(&[("host", "127.0.0.1:4321")])),
            Ok(())
        );
        assert_eq!(
            guard.check(
                &path(),
                &headers(&[
                    ("host", "localhost:4321"),
                    ("origin", "http://localhost:4321")
                ])
            ),
            Ok(())
        );
        assert_eq!(
            guard.check(&path(), &HeaderMap::new()),
            Err(WebRejection::MissingHost)
        );
        assert_eq!(
            guard.check(&path(), &headers(&[("host", "evil.com")])),
            Err(WebRejection::ForbiddenHost)
        );
        assert_eq!(
            guard.check(
                &path(),
                &headers(&[("host", "127.0.0.1:4321"), ("host", "evil.com")])
            ),
            Err(WebRejection::DuplicateHost)
        );
        assert_eq!(
            guard.check(
                &path(),
                &headers(&[("host", "127.0.0.1:4321"), ("origin", "https://evil.com")])
            ),
            Err(WebRejection::ForbiddenOrigin)
        );
        assert_eq!(
            guard.check(
                &path(),
                &headers(&[
                    ("host", "127.0.0.1:4321"),
                    ("origin", "http://127.0.0.1:4321"),
                    ("origin", "https://evil.com")
                ])
            ),
            Err(WebRejection::DuplicateOrigin)
        );
        // Absolute-form target / HTTP/2 `:authority` is checked too, with or without `Host`.
        let absolute = Uri::from_static("http://evil.com/soramux.v1.ClusterService/Ping");
        assert_eq!(
            guard.check(&absolute, &headers(&[("host", "127.0.0.1:4321")])),
            Err(WebRejection::ForbiddenHost)
        );
        let h2 = Uri::from_static("http://[::1]:4321/soramux.v1.ClusterService/Ping");
        assert_eq!(guard.check(&h2, &HeaderMap::new()), Ok(()));
    }

    #[test]
    fn token_is_random_redacted_and_verified_in_constant_time() {
        let token = WebToken::generate().unwrap();
        let other = WebToken::generate().unwrap();
        assert_eq!(
            token.expose().len(),
            43,
            "32 bytes, base64url without padding"
        );
        assert!(
            token
                .expose()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_ne!(token.expose(), other.expose());

        assert!(token.verify(token.expose()));
        assert!(!token.verify(other.expose()));
        assert!(!token.verify(""));
        assert!(!token.verify(&token.expose()[..42]));
        assert!(!token.verify(&format!("{}x", token.expose())));

        let debug = format!("{token:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains(token.expose()));
    }

    #[tokio::test]
    async fn binds_loopback_only_and_formats_the_operator_url() {
        let listener = WebListener::bind(WebBridgeConfig::default()).await.unwrap();
        let addr = listener.local_addr();
        assert!(addr.ip().is_loopback());
        assert_ne!(addr.port(), 0);
        assert_eq!(
            listener.url(),
            format!(
                "http://127.0.0.1:{}/#token={}",
                addr.port(),
                listener.token().expose()
            )
        );
        assert!(!format!("{listener:?}").contains(listener.token().expose()));

        let lan = WebBridgeConfig {
            bind: SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        };
        assert!(matches!(
            WebListener::bind(lan).await,
            Err(TransportError::NonLoopbackBind { .. })
        ));
    }
}
