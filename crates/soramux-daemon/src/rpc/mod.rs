//! ConnectRPC services on `axum`, the `/ws/pty` WebSocket, and caller authorization
//! (docs/protocols/connectrpc-and-pty.md, docs/SPEC.md §6).
//!
//! Handlers are thin translators: they authorize the caller, resolve an actor, send a typed
//! message and map the reply. Read-only snapshots (`ListSessions`, `GetTranscript`, …) are
//! served straight from SQLite.
//!
//! ## Callers
//!
//! Every request carries the [`TransportKind`] of the listener that accepted it.
//!
//! - **Local IPC** (UDS / named pipe) is already restricted by the OS to the daemon's user
//!   (`SO_PEERCRED`, SDDL DACL), so a request **without** `Authorization` is a trusted local
//!   operator.
//! - **`--web` loopback bridge**: the listener has already enforced the Host allowlist and
//!   Origin exact match (`403`), but every ConnectRPC call must still present
//!   `Authorization: Bearer <token>` (`401` otherwise). `GET /ws/pty` authenticates in-band
//!   with a non-empty `AuthHandshake.bearer_token`; static WebUI assets need no token (a
//!   browser navigation cannot send one; the token lives in the URL fragment).
//!
//! On either transport, `Bearer <web token>` (constant-time match) is the operator. Any other
//! bearer is a managed agent: the scoped HMAC token is verified (`unauthenticated` on failure)
//! and the procedure must be on the agent allowlist (`permission_denied` otherwise); handlers
//! additionally pin session/project arguments to the token's claims.
//!
//! - **Federation listener** (`--peer-listen`, mutual TLS): every request — RPC and `/ws/pty`
//!   alike — must carry `x-soramux-peer-*` headers signed by the key that authenticated the TLS
//!   connection, inside the replay window, for a cluster id paired with exactly that key
//!   ([`Caller::Peer`]). An unpaired key may only call `ClusterService.RegisterPeer`
//!   ([`Caller::PairingPeer`]); `Authorization` headers are ignored there.
//!
//! After authorization, [`cluster_router::ClusterRouterLayer`] routes on `x-cluster-id`:
//! local targets run the handlers below, paired peers are proxied, unknown ids fail closed.

mod account;
pub(crate) mod agent_proxy;
mod automation;
mod cluster;
mod cluster_remote;
pub(crate) mod cluster_router;
mod coordination;
mod coordination_specs;
mod multi_repo_and_failover;
mod session;
mod session_turns;
mod web_static;
mod workspace;
mod workspace_git;
mod workspace_preview;
mod ws_pty;

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use connectrpc::{ConnectError, ConnectRpcService, RequestContext};
use http::{HeaderMap, Method};
use soramux_core::auth::{SessionTokenClaims, is_procedure_allowed_for_agent};
use soramux_proto::connect::soramux::v1::{
    AccountServiceExt as _, AutomationServiceExt as _, ClusterServiceExt as _,
    CoordinationServiceExt as _, SessionServiceExt as _, WorkspaceServiceExt as _,
};
use soramux_transport::peer::SignedPeerHeaders;
use soramux_transport::{PeerPublicKey, PeerTlsIdentity, TransportKind};

/// Request body cap for every ConnectRPC route: 16 MiB attachments plus protobuf framing.
pub(crate) const CONNECT_MAX_BODY_BYTES: usize = 24 * 1024 * 1024;

use crate::actors::peer::PeerRegistryMsg;
use crate::context::{SharedCtx, call_infallible, now_ms};
use crate::error::{DaemonError, DaemonResult};

/// Routing-hint header (docs/protocols/connectrpc-and-pty.md#x-cluster-id).
pub const CLUSTER_HEADER: &str = "x-cluster-id";

/// Path prefix of every ConnectRPC procedure (`/soramux.v1.<Service>/<Method>`).
const CONNECT_PREFIX: &str = "/soramux.";

/// What a request path is, for authorization purposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// `/ws/*`: authenticates in-band (`AuthHandshake`).
    Pty,
    /// A ConnectRPC procedure, or anything that is not a plain `GET` / `HEAD`.
    Rpc,
    /// A `GET` / `HEAD` for the WebUI (served only on the `--web` bridge).
    Static,
}

impl Route {
    pub(crate) fn of(method: &Method, path: &str) -> Self {
        if path.starts_with("/ws/") {
            Self::Pty
        } else if path.starts_with(CONNECT_PREFIX)
            || !(method == Method::GET || method == Method::HEAD)
        {
            Self::Rpc
        } else {
            Self::Static
        }
    }
}

/// `ClusterService.RegisterPeer`, the only procedure an unpaired peer key may call.
const REGISTER_PEER: &str = "/soramux.v1.ClusterService/RegisterPeer";
/// Procedures a paired peer may not call (trust-store administration stays local).
const PEER_DENIED: &[&str] = &["/soramux.v1.ClusterService/RemovePeer"];

/// Who is calling.
#[derive(Debug, Clone)]
pub enum Caller {
    /// Trusted local operator (OS-authenticated local IPC, no bearer token).
    Operator,
    /// A managed agent holding a verified scoped session token.
    Agent(SessionTokenClaims),
    /// A paired peer daemon (verified mTLS key + signed headers); acts with operator scope on
    /// this cluster on behalf of its own operator / agents.
    Peer(String),
    /// A daemon with a proven but not (yet) paired key, allowed only to call `RegisterPeer`.
    PairingPeer {
        /// Its claimed cluster id (`x-soramux-peer-id`).
        peer_id: String,
        /// The key proven by mTLS and the header signature.
        key: PeerPublicKey,
    },
}

impl Caller {
    /// The caller attached by [`authorize`].
    pub fn of(ctx: &RequestContext) -> Self {
        ctx.extensions()
            .get::<Self>()
            .cloned()
            .unwrap_or(Self::Operator)
    }

    /// Fills an empty `session_id` with the agent's own and rejects foreign sessions.
    pub fn scope_session(&self, session_id: &str) -> DaemonResult<String> {
        match self {
            Self::Operator | Self::Peer(_) => Ok(session_id.to_owned()),
            Self::PairingPeer { .. } => Err(DaemonError::PermissionDenied(
                "an unpaired peer may only call RegisterPeer".to_owned(),
            )),
            Self::Agent(claims) if session_id.is_empty() || session_id == claims.session_id => {
                Ok(claims.session_id.clone())
            }
            Self::Agent(_) => Err(DaemonError::PermissionDenied(
                "the session token does not cover this session".to_owned(),
            )),
        }
    }

    /// Rejects projects other than the agent's own.
    pub fn scope_project(&self, project_id: &str) -> DaemonResult<()> {
        match self {
            Self::Operator | Self::Peer(_) => Ok(()),
            Self::PairingPeer { .. } => Err(DaemonError::PermissionDenied(
                "an unpaired peer may only call RegisterPeer".to_owned(),
            )),
            Self::Agent(claims) if claims.project_id.as_deref() == Some(project_id) => Ok(()),
            Self::Agent(_) => Err(DaemonError::PermissionDenied(
                "the session token does not cover this project".to_owned(),
            )),
        }
    }
}

pub(crate) fn reject(err: ConnectError) -> Response {
    err.into_response()
}

/// Authorization middleware for every route. ConnectRPC calls are authenticated here;
/// `/ws/pty` authenticates in-band and WebUI assets need no token.
async fn authorize(State(ctx): State<SharedCtx>, mut request: Request, next: Next) -> Response {
    // Fail closed: a request no listener tagged is treated as untrusted bridge traffic. The
    // normalized kind is re-inserted so `/ws/pty` can always extract it.
    let transport = request
        .extensions()
        .get::<TransportKind>()
        .copied()
        .unwrap_or(TransportKind::WebLoopback);
    request.extensions_mut().insert(transport);

    let path = request.uri().path().to_owned();
    if transport == TransportKind::PeerFederation {
        let proven = prove_peer(&request);
        return match authenticate_peer(&ctx, proven, &path).await {
            Ok(caller) => {
                request.extensions_mut().insert(caller);
                next.run(request).await
            }
            Err(error) => reject(error),
        };
    }
    match (transport, Route::of(request.method(), &path)) {
        (_, Route::Pty) | (TransportKind::WebLoopback, Route::Static) => {
            return next.run(request).await;
        }
        _ => {}
    }

    let caller = match authenticate(&ctx, transport, request.headers(), &path) {
        Ok(caller) => caller,
        Err(error) => return reject(error),
    };
    request.extensions_mut().insert(caller);
    next.run(request).await
}

/// Authenticates a request that arrived on the federation listener.
///
/// The header signature is always verified with the key that authenticated the TLS connection,
/// so a peer can neither borrow another key's identity nor replay a signature outside the
/// window; the claimed peer id must then be paired with exactly that key.
fn prove_peer(request: &Request) -> Result<(String, PeerPublicKey), ConnectError> {
    let Some(PeerTlsIdentity(tls_key)) = request.extensions().get::<PeerTlsIdentity>().copied()
    else {
        return Err(ConnectError::unauthenticated(
            "federation requests require a verified mTLS client certificate",
        ));
    };
    let signed = SignedPeerHeaders::from_headers(request.headers())
        .map_err(|e| ConnectError::unauthenticated(e.to_string()))?;
    signed
        .verify(
            &tls_key,
            request.method(),
            request.uri(),
            request.headers(),
            now_ms(),
        )
        .map_err(|e| ConnectError::unauthenticated(e.to_string()))?;
    Ok((signed.peer_id, tls_key))
}

/// Resolves the [`Caller`] for a signature already proven with the TLS key ([`prove_peer`]).
async fn authenticate_peer(
    ctx: &SharedCtx,
    proven: Result<(String, PeerPublicKey), ConnectError>,
    path: &str,
) -> Result<Caller, ConnectError> {
    let (peer_id, tls_key) = proven?;
    let peers = ctx.peers().map_err(ConnectError::from)?;
    let registered = call_infallible(
        &peers,
        |r| PeerRegistryMsg::KeyOf {
            cluster_id: peer_id.clone(),
            reply: r,
        },
        None,
    )
    .await
    .map_err(ConnectError::from)?;
    match registered {
        Some(key) if key == tls_key => {
            if PEER_DENIED.contains(&path) {
                return Err(ConnectError::permission_denied(format!(
                    "`{path}` is not available to peer daemons"
                )));
            }
            Ok(Caller::Peer(peer_id))
        }
        Some(_) => Err(ConnectError::unauthenticated(format!(
            "peer `{peer_id}` is paired with a different key"
        ))),
        None if path == REGISTER_PEER => Ok(Caller::PairingPeer {
            peer_id,
            key: tls_key,
        }),
        None => Err(ConnectError::unauthenticated(format!(
            "unknown peer `{peer_id}`; pair it first"
        ))),
    }
}

/// Resolves the caller of a ConnectRPC request from its `Authorization` header.
///
/// Error texts name the failure class, never the presented token.
fn authenticate(
    ctx: &SharedCtx,
    transport: TransportKind,
    headers: &HeaderMap,
    path: &str,
) -> Result<Caller, ConnectError> {
    let mut values = headers.get_all(http::header::AUTHORIZATION).iter();
    let (value, extra) = (values.next(), values.next());
    let Some(value) = value else {
        return match transport {
            TransportKind::LocalIpc => Ok(Caller::Operator),
            TransportKind::WebLoopback if ctx.web_no_auth => Ok(Caller::Operator),
            TransportKind::WebLoopback | TransportKind::PeerFederation => {
                Err(ConnectError::unauthenticated(
                    "the web bridge requires `Authorization: Bearer <token>`",
                ))
            }
        };
    };
    if extra.is_some() {
        return Err(ConnectError::unauthenticated(
            "exactly one Authorization header is allowed",
        ));
    }
    let Some(token) = value
        .to_str()
        .ok()
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return Err(ConnectError::unauthenticated(
            "Authorization must be `Bearer <token>`",
        ));
    };
    if ctx.is_web_token(token) {
        return Ok(Caller::Operator);
    }
    let claims = ctx
        .tokens
        .verify(token, now_ms())
        .map_err(|error| ConnectError::unauthenticated(error.to_string()))?;
    if claims.cluster_id != ctx.cluster.cluster_id {
        return Err(ConnectError::unauthenticated(
            "session token was issued for another cluster",
        ));
    }
    if !is_procedure_allowed_for_agent(path) {
        return Err(ConnectError::permission_denied(format!(
            "`{path}` is not available to agent session tokens"
        )));
    }
    Ok(Caller::Agent(claims))
}

/// Every ConnectRPC service. Callers wrap it with their own authorization middleware.
pub(crate) fn connect_services(ctx: &SharedCtx) -> ConnectRpcService {
    let connect = connectrpc::Router::new();
    let connect = Arc::new(cluster::ClusterRpc::new(ctx)).register(connect);
    let connect = Arc::new(account::AccountRpc::new(ctx)).register(connect);
    let connect = Arc::new(session::SessionRpc::new(ctx)).register(connect);
    let connect = Arc::new(coordination::CoordinationRpc::new(ctx)).register(connect);
    let connect = Arc::new(workspace::WorkspaceRpc::new(ctx)).register(connect);
    let connect = Arc::new(automation::AutomationRpc::new(ctx)).register(connect);
    // Attachment uploads carry a 16 MiB payload plus protobuf framing; the connect-rust
    // default (4 MiB) would reject legitimate uploads before the handler can validate them.
    ConnectRpcService::new(connect).with_limits(
        connectrpc::Limits::default()
            .with_max_request_body_size(CONNECT_MAX_BODY_BYTES)
            .with_max_message_size(CONNECT_MAX_BODY_BYTES),
    )
}

/// Verifies the bearer token in `Authorization` (`None` when the header is absent).
pub(crate) fn verify_bearer(
    ctx: &SharedCtx,
    request: &Request,
) -> Option<Result<SessionTokenClaims, ConnectError>> {
    let value = request.headers().get(http::header::AUTHORIZATION)?;
    let Some(token) = value
        .to_str()
        .ok()
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return Some(Err(ConnectError::unauthenticated(
            "Authorization must be `Bearer <session token>`",
        )));
    };
    let claims = match ctx.tokens.verify(token, now_ms()) {
        Ok(claims) => claims,
        // The error text names the failure class, never the token.
        Err(error) => return Some(Err(ConnectError::unauthenticated(error.to_string()))),
    };
    if claims.cluster_id != ctx.cluster.cluster_id {
        return Some(Err(ConnectError::unauthenticated(
            "session token was issued for another cluster",
        )));
    }
    Some(Ok(claims))
}

/// ConnectRPC services + `GET /ws/pty`, before authorization.
fn routes(ctx: &SharedCtx) -> axum::Router<SharedCtx> {
    axum::Router::new()
        .route("/ws/pty", get(ws_pty::upgrade))
        .fallback_service(connect_services(ctx))
        // 16 MiB attachment uploads plus protobuf framing overhead.
        .layer(axum::extract::DefaultBodyLimit::max(CONNECT_MAX_BODY_BYTES))
}

/// The daemon's HTTP application for the local IPC listener (and the federation listener):
/// ConnectRPC services + `GET /ws/pty`, behind authorization and `ClusterRouterLayer`.
pub fn router(ctx: &SharedCtx) -> axum::Router {
    routes(ctx)
        .layer(cluster_router::ClusterRouterLayer::new(ctx))
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(ctx),
            authorize,
        ))
        .with_state(Arc::clone(ctx))
}

/// The daemon's HTTP application for the `--web` bridge: [`router`] plus the WebUI assets
/// (`static_dir`, with SPA fallback to `index.html`, or a placeholder page on `GET /`).
pub fn web_router(ctx: &SharedCtx, static_dir: Option<PathBuf>) -> axum::Router {
    routes(ctx)
        .layer(cluster_router::ClusterRouterLayer::new(ctx))
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(web_static::WebAssets::new(static_dir)),
            web_static::serve,
        ))
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(ctx),
            authorize,
        ))
        .with_state(Arc::clone(ctx))
}

/// Maps an actor/storage result into a Connect result.
pub(crate) fn rpc<T>(result: DaemonResult<T>) -> Result<connectrpc::Response<T>, ConnectError> {
    result
        .map(connectrpc::Response::new)
        .map_err(ConnectError::from)
}
