//! ConnectRPC services on `axum`, the `/ws/pty` WebSocket, and caller authorization
//! (docs/protocols/connectrpc-and-pty.md, docs/SPEC.md §6).
//!
//! Handlers are thin translators: they authorize the caller, resolve an actor, send a typed
//! message and map the reply. Read-only snapshots (`ListSessions`, `GetTranscript`, …) are
//! served straight from SQLite.
//!
//! ## Callers
//!
//! The daemon listens only on the local UDS / named pipe, which the OS already restricts to
//! the daemon's user (`SO_PEERCRED`, SDDL DACL). A request **without** `Authorization` is a
//! trusted local operator. A request **with** `Authorization: Bearer <token>` is a managed
//! agent: the scoped HMAC token is verified (`unauthenticated` on failure) and the procedure
//! must be on the agent allowlist (`permission_denied` otherwise); handlers additionally pin
//! session/project arguments to the token's claims.

mod account;
mod cluster;
mod coordination;
mod session;
mod workspace;
mod ws_pty;

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use connectrpc::{ConnectError, ConnectRpcService, RequestContext};
use soramux_core::auth::{SessionTokenClaims, is_procedure_allowed_for_agent};
use soramux_proto::connect::soramux::v1::{
    AccountServiceExt as _, ClusterServiceExt as _, CoordinationServiceExt as _,
    SessionServiceExt as _, WorkspaceServiceExt as _,
};

use crate::actors::peer::PeerRegistryMsg;
use crate::context::{SharedCtx, call, now_ms};
use crate::error::{DaemonError, DaemonResult};

/// Routing-hint header (docs/protocols/connectrpc-and-pty.md#x-cluster-id).
pub const CLUSTER_HEADER: &str = "x-cluster-id";

/// Who is calling.
#[derive(Debug, Clone)]
pub enum Caller {
    /// Trusted local operator (OS-authenticated local IPC, no bearer token).
    Operator,
    /// A managed agent holding a verified scoped session token.
    Agent(SessionTokenClaims),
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
            Self::Operator => Ok(session_id.to_owned()),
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
            Self::Operator => Ok(()),
            Self::Agent(claims) if claims.project_id.as_deref() == Some(project_id) => Ok(()),
            Self::Agent(_) => Err(DaemonError::PermissionDenied(
                "the session token does not cover this project".to_owned(),
            )),
        }
    }
}

fn reject(err: ConnectError) -> Response {
    err.into_response()
}

/// Authorization middleware for every ConnectRPC route (`/ws/pty` authenticates in-band).
async fn authorize(State(ctx): State<SharedCtx>, mut request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    if path.starts_with("/ws/") {
        return next.run(request).await;
    }

    if let Some(value) = request.headers().get(CLUSTER_HEADER) {
        let cluster = value.to_str().unwrap_or_default();
        if !ctx.is_local_cluster(cluster) {
            let known = match ctx.peers() {
                Ok(peers) => call(
                    &peers,
                    |r| PeerRegistryMsg::IsKnown {
                        cluster_id: cluster.to_owned(),
                        reply: r,
                    },
                    None,
                )
                .await
                .unwrap_or(false),
                Err(_) => false,
            };
            return reject(if known {
                ConnectError::unavailable(format!(
                    "cluster `{cluster}` is a known peer but cross-cluster routing is not available yet"
                ))
            } else {
                ConnectError::not_found(format!("unknown cluster `{cluster}`"))
            });
        }
    }

    let caller = match request.headers().get(http::header::AUTHORIZATION) {
        None => Caller::Operator,
        Some(value) => {
            let Some(token) = value
                .to_str()
                .ok()
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(str::trim)
                .filter(|t| !t.is_empty())
            else {
                return reject(ConnectError::unauthenticated(
                    "Authorization must be `Bearer <session token>`",
                ));
            };
            let claims = match ctx.tokens.verify(token, now_ms()) {
                Ok(claims) => claims,
                // The error text names the failure class, never the token.
                Err(error) => return reject(ConnectError::unauthenticated(error.to_string())),
            };
            if claims.cluster_id != ctx.cluster.cluster_id {
                return reject(ConnectError::unauthenticated(
                    "session token was issued for another cluster",
                ));
            }
            if !is_procedure_allowed_for_agent(&path) {
                return reject(ConnectError::permission_denied(format!(
                    "`{path}` is not available to agent session tokens"
                )));
            }
            Caller::Agent(claims)
        }
    };
    request.extensions_mut().insert(caller);
    next.run(request).await
}

/// Builds the daemon's HTTP application: ConnectRPC services + `GET /ws/pty`.
pub fn router(ctx: &SharedCtx) -> axum::Router {
    let connect = connectrpc::Router::new();
    let connect = Arc::new(cluster::ClusterRpc::new(ctx)).register(connect);
    let connect = Arc::new(account::AccountRpc::new(ctx)).register(connect);
    let connect = Arc::new(session::SessionRpc::new(ctx)).register(connect);
    let connect = Arc::new(coordination::CoordinationRpc::new(ctx)).register(connect);
    let connect = Arc::new(workspace::WorkspaceRpc::new(ctx)).register(connect);

    axum::Router::new()
        .route("/ws/pty", get(ws_pty::upgrade))
        .fallback_service(ConnectRpcService::new(connect))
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
