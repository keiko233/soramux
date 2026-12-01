//! Per-session restricted UDS proxy for containerized agents
//! (docs/architecture/runtime-isolation.md#container--daemon-socket, docs/SPEC.md §2.4, §6.3).
//!
//! Containers never receive the host admin socket. Each container session gets its own Unix
//! socket at `<data_dir>/run/<session_id>.sock` (`0600`, `SO_PEERCRED`-checked by the local
//! listener), bind-mounted at `/run/soramux/agent.sock`. It serves the same ConnectRPC services
//! as the daemon, behind a stricter gate:
//!
//! - every request must carry `Authorization: Bearer <SORAMUX_SESSION_TOKEN>`
//!   (`unauthenticated` otherwise — there is no operator mode on this socket);
//! - the token's `session_id` must be the proxy's own session (`permission_denied`);
//! - the procedure must be on the agent allowlist (`permission_denied`), and `/ws/*` is closed.
//!
//! Handlers then pin session/project arguments to the token claims exactly as on the main
//! socket. [`AgentProxy::shutdown`] stops the listener and unlinks the socket file.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use connectrpc::ConnectError;
use soramux_core::auth::is_procedure_allowed_for_agent;
use soramux_transport::{LocalEndpoint, LocalListener, TransportError};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::context::SharedCtx;
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::{CLUSTER_HEADER, Caller, connect_services, reject, verify_bearer};

/// Directory (under the data dir) holding per-session proxy sockets.
pub const RUN_DIR: &str = "run";

/// How long [`AgentProxy::shutdown`] waits for in-flight connections to drain.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// `<data_dir>/run/<session_id>.sock`.
#[must_use]
pub fn proxy_socket_path(data_dir: &Path, session_id: &str) -> PathBuf {
    data_dir.join(RUN_DIR).join(format!("{session_id}.sock"))
}

#[derive(Clone)]
struct ProxyState {
    ctx: SharedCtx,
    session_id: Arc<str>,
}

/// Agent-only authorization for one session's proxy socket.
async fn authorize_session(
    State(state): State<ProxyState>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    if path.starts_with("/ws/") {
        return reject(ConnectError::permission_denied(
            "`/ws/*` is not available on the agent proxy socket",
        ));
    }
    if let Some(value) = request.headers().get(CLUSTER_HEADER)
        && !state
            .ctx
            .is_local_cluster(value.to_str().unwrap_or_default())
    {
        return reject(ConnectError::permission_denied(
            "the agent proxy only serves its own cluster",
        ));
    }
    let claims = match verify_bearer(&state.ctx, &request) {
        None => {
            return reject(ConnectError::unauthenticated(
                "the agent proxy requires `Authorization: Bearer <SORAMUX_SESSION_TOKEN>`",
            ));
        }
        Some(Err(error)) => return reject(error),
        Some(Ok(claims)) => claims,
    };
    if claims.session_id != *state.session_id {
        return reject(ConnectError::permission_denied(
            "the session token does not belong to this proxy's session",
        ));
    }
    if !is_procedure_allowed_for_agent(&path) {
        return reject(ConnectError::permission_denied(format!(
            "`{path}` is not available to agent session tokens"
        )));
    }
    request.extensions_mut().insert(Caller::Agent(claims));
    next.run(request).await
}

/// A running per-session proxy. Dropping it without [`AgentProxy::shutdown`] still stops the
/// listener (the socket file is removed when the listener task ends).
pub struct AgentProxy {
    session_id: String,
    path: PathBuf,
    shutdown: CancellationToken,
    task: Option<JoinHandle<Result<(), TransportError>>>,
}

impl std::fmt::Debug for AgentProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentProxy")
            .field("session_id", &self.session_id)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl AgentProxy {
    /// Binds `<data_dir>/run/<session_id>.sock` (`0600`) and starts serving.
    ///
    /// # Errors
    /// `failed_precondition` if the socket is already served (a live proxy for the session),
    /// `unavailable` if binding fails.
    pub(crate) async fn spawn(ctx: &SharedCtx, session_id: &str) -> DaemonResult<Self> {
        let path = proxy_socket_path(&ctx.data_dir, session_id);
        let listener = LocalListener::bind(LocalEndpoint::Unix(path.clone()))
            .await
            .map_err(|e| match e {
                TransportError::AlreadyInUse { .. } => DaemonError::precondition(format!(
                    "an agent proxy for session `{session_id}` is already running"
                )),
                other => DaemonError::unavailable(format!(
                    "cannot bind agent proxy `{}`: {other}",
                    path.display()
                )),
            })?;
        let app = axum::Router::new()
            .fallback_service(connect_services(ctx))
            .layer(axum::middleware::from_fn_with_state(
                ProxyState {
                    ctx: Arc::clone(ctx),
                    session_id: Arc::from(session_id),
                },
                authorize_session,
            ));
        // Ends with the session, or with the daemon at the latest.
        let shutdown = ctx.shutdown.child_token();
        let task = tokio::spawn(listener.serve(app, shutdown.clone()));
        tracing::debug!(%session_id, path = %path.display(), "agent proxy listening");
        Ok(Self {
            session_id: session_id.to_owned(),
            path,
            shutdown,
            task: Some(task),
        })
    }

    /// Host path of the proxy socket.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stops the listener, waits briefly for connections to drain, and unlinks the socket.
    /// Idempotent with respect to the socket file.
    pub async fn shutdown(mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.task.take() {
            match tokio::time::timeout(DRAIN_TIMEOUT, task).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(error))) => {
                    tracing::warn!(session_id = %self.session_id, %error, "agent proxy failed");
                }
                Ok(Err(join)) => {
                    tracing::warn!(session_id = %self.session_id, error = %join, "agent proxy task failed");
                }
                Err(_) => {
                    tracing::warn!(session_id = %self.session_id, "agent proxy did not drain in time");
                }
            }
        }
        remove_socket(&self.path).await;
    }
}

impl Drop for AgentProxy {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn remove_socket(path: &Path) {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "cannot remove agent proxy socket");
        }
    }
}
