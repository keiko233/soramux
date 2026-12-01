//! `ClusterRouterLayer`: `x-cluster-id` routing for ConnectRPC
//! (docs/architecture/multi-cluster-mesh.md#clusterrouterlayer).
//!
//! Runs after authorization, before ConnectRPC dispatch:
//!
//! 1. Read exactly one `x-cluster-id` (absent, empty, `"local"`, this daemon's id or its key
//!    fingerprint → local pass-through, unchanged).
//! 2. Otherwise resolve the target through `PeerRegistryActor` (by cluster id or alias):
//!    unknown → `not_found`, offline / unreachable → `unavailable`. There is **never** a
//!    fallback to local handling.
//! 3. Forward with the original method, path, body and end-to-end headers: hop-by-hop headers,
//!    `Host`, `Authorization` (the operator's credential never leaves this daemon) and any
//!    client-supplied `x-soramux-peer-*` headers are stripped; `x-cluster-id` is set to the
//!    peer's canonical id; the request is signed with this daemon's identity over pinned mTLS.
//! 4. The response status, headers (minus hop-by-hop) and body are relayed as a stream, so
//!    unary errors keep their Connect error details and server streams (`WatchEvents`) are
//!    relayed chunk by chunk with HTTP/2 flow control as backpressure — never buffered.
//!
//! Only the local operator may route (agents use the `target_cluster_id` / `to_cluster_id`
//! request fields instead), and requests from peers are never forwarded a second time.
//! `/ws/pty` routes by its `cluster_id` query parameter in `ws_pty.rs`.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use connectrpc::ConnectError;
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Version};
use http_body_util::{BodyExt as _, Limited};
use soramux_core::ids::ClusterId;
use soramux_transport::TransportError;
use soramux_transport::TransportKind;
use soramux_transport::peer::strip_peer_headers;
use tower::{Layer, Service};

use crate::actors::peer::{PeerRegistryMsg, ResolvedPeer};
use crate::context::{SharedCtx, call};
use crate::rpc::{CLUSTER_HEADER, Caller, Route, reject};

/// Largest request body forwarded to a peer (unary messages and stream requests).
const MAX_FORWARD_REQUEST_BYTES: usize = 16 * 1024 * 1024;

/// Hop-by-hop headers (RFC 9110 §7.6.1) plus legacy proxy headers.
const HOP_BY_HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Tower layer adding [`ClusterRouter`] in front of the ConnectRPC services.
#[derive(Debug, Clone)]
pub struct ClusterRouterLayer {
    ctx: SharedCtx,
}

impl ClusterRouterLayer {
    /// A router layer for this daemon.
    #[must_use]
    pub fn new(ctx: &SharedCtx) -> Self {
        Self { ctx: ctx.clone() }
    }
}

impl<S> Layer<S> for ClusterRouterLayer {
    type Service = ClusterRouter<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ClusterRouter {
            inner,
            ctx: self.ctx.clone(),
        }
    }
}

/// The routing service produced by [`ClusterRouterLayer`].
#[derive(Debug, Clone)]
pub struct ClusterRouter<S> {
    inner: S,
    ctx: SharedCtx,
}

/// Where a request goes.
enum Decision {
    Local,
    Forward(String),
}

/// Applies the header rules (see the module docs).
fn decide(ctx: &SharedCtx, request: &Request) -> Result<Decision, ConnectError> {
    if Route::of(request.method(), request.uri().path()) != Route::Rpc {
        return Ok(Decision::Local);
    }
    let mut values = request.headers().get_all(CLUSTER_HEADER).iter();
    let (first, extra) = (values.next(), values.next());
    if extra.is_some() {
        return Err(ConnectError::invalid_argument(
            "exactly one x-cluster-id header is allowed",
        ));
    }
    let target = first
        .map(|v| v.to_str())
        .transpose()
        .map_err(|_| ConnectError::invalid_argument("x-cluster-id must be ASCII"))?
        .unwrap_or_default()
        .trim();
    if ctx.is_local_cluster(target) {
        return Ok(Decision::Local);
    }
    let target =
        ClusterId::parse(target).map_err(|e| ConnectError::invalid_argument(e.to_string()))?;
    let transport = request
        .extensions()
        .get::<TransportKind>()
        .copied()
        .unwrap_or(TransportKind::WebLoopback);
    if transport == TransportKind::PeerFederation {
        return Err(ConnectError::permission_denied(format!(
            "cluster `{target}` is not served here; peer requests are never forwarded again"
        )));
    }
    match request.extensions().get::<Caller>() {
        Some(Caller::Operator) => Ok(Decision::Forward(target.as_str().to_owned())),
        Some(Caller::Agent(_)) => Err(ConnectError::permission_denied(
            "agent session tokens cannot route to other clusters; use target_cluster_id / to_cluster_id",
        )),
        _ => Err(ConnectError::permission_denied(
            "this caller cannot route to other clusters",
        )),
    }
}

/// A generated coordination client bound to a resolved peer.
pub(crate) struct ResolvedPeerClient {
    /// The peer's canonical cluster id.
    pub cluster_id: String,
    /// Pinned, signed client.
    pub client: soramux_proto::connect::soramux::v1::CoordinationServiceClient<
        soramux_transport::PeerClient,
    >,
}

/// Resolves a routing target through `PeerRegistryActor` (`not_found` / `unavailable`).
pub(crate) async fn resolve_peer(
    ctx: &SharedCtx,
    target: &str,
) -> Result<ResolvedPeer, ConnectError> {
    let peers = ctx.peers().map_err(ConnectError::from)?;
    call(
        &peers,
        |r| PeerRegistryMsg::Resolve {
            cluster_id: target.to_owned(),
            reply: r,
        },
        None,
    )
    .await
    .map_err(ConnectError::from)
}

/// Marks a peer offline after a connection-level failure (the health prober restores it).
pub(crate) fn note_transport_failure(ctx: &SharedCtx, cluster_id: &str, error: &TransportError) {
    if matches!(
        error,
        TransportError::PeerConnect { .. }
            | TransportError::PeerHandshake { .. }
            | TransportError::PeerTimeout { .. }
    ) && let Ok(peers) = ctx.peers()
    {
        let _ = peers.send_message(PeerRegistryMsg::RecordHealth {
            cluster_id: cluster_id.to_owned(),
            rtt_ms: 0,
            online: false,
        });
    }
}

/// Removes hop-by-hop headers, including any named by `Connection`.
fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let listed: Vec<HeaderName> = headers
        .get_all(http::header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| HeaderName::try_from(name.trim()).ok())
        .collect();
    for name in listed {
        headers.remove(name);
    }
    for name in HOP_BY_HOP {
        headers.remove(name);
    }
}

/// Forwards one ConnectRPC request to `target` and relays the response as a stream.
async fn forward(ctx: &SharedCtx, target: &str, request: Request) -> Response {
    let peer = match resolve_peer(ctx, target).await {
        Ok(peer) => peer,
        Err(error) => return reject(error),
    };
    let (parts, body) = request.into_parts();
    let mut headers = parts.headers;
    strip_hop_by_hop(&mut headers);
    strip_peer_headers(&mut headers);
    headers.remove(http::header::HOST);
    headers.remove(http::header::AUTHORIZATION);
    let Ok(cluster) = HeaderValue::try_from(peer.cluster_id.as_str()) else {
        return reject(ConnectError::internal(
            "peer cluster id is not a header value",
        ));
    };
    headers.insert(CLUSTER_HEADER, cluster);

    let path = parts
        .uri
        .path_and_query()
        .map_or("/", |p| p.as_str())
        .to_owned();
    let body = Limited::new(body, MAX_FORWARD_REQUEST_BYTES).boxed_unsync();
    let mut outbound = http::Request::new(body);
    *outbound.method_mut() = parts.method;
    *outbound.uri_mut() = match path.parse() {
        Ok(uri) => uri,
        Err(_) => return reject(ConnectError::invalid_argument("invalid request path")),
    };
    *outbound.headers_mut() = headers;

    match peer.client.send(outbound).await {
        Ok(response) => {
            let (mut parts, incoming) = response.into_parts();
            strip_hop_by_hop(&mut parts.headers);
            parts.version = Version::default();
            Response::from_parts(parts, Body::new(incoming))
        }
        Err(error) => {
            note_transport_failure(ctx, &peer.cluster_id, &error);
            tracing::debug!(cluster_id = %peer.cluster_id, %error, "forwarding to peer failed");
            reject(ConnectError::unavailable(format!(
                "peer `{}` is unreachable: {error}",
                peer.cluster_id
            )))
        }
    }
}

impl<S> Service<Request> for ClusterRouter<S>
where
    S: Service<Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let ctx = self.ctx.clone();
        // The readied service handles this request; a fresh clone takes its place.
        let clone = self.inner.clone();
        let mut inner = std::mem::replace(&mut self.inner, clone);
        Box::pin(async move {
            match decide(&ctx, &request) {
                Ok(Decision::Local) => inner.call(request).await,
                Ok(Decision::Forward(target)) => Ok(forward(&ctx, &target, request).await),
                Err(error) => Ok(reject(error)),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_hop_by_hop_and_connection_listed_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "connection",
            HeaderValue::from_static("keep-alive, x-private"),
        );
        headers.insert("x-private", HeaderValue::from_static("1"));
        headers.insert("te", HeaderValue::from_static("trailers"));
        headers.insert("upgrade", HeaderValue::from_static("h2c"));
        headers.insert(
            "content-type",
            HeaderValue::from_static("application/proto"),
        );
        headers.insert(CLUSTER_HEADER, HeaderValue::from_static("b"));
        strip_hop_by_hop(&mut headers);
        let names: Vec<_> = headers.keys().map(HeaderName::as_str).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(headers.contains_key("content-type"));
        assert!(headers.contains_key(CLUSTER_HEADER));
    }
}
