//! `GET /ws/pty?session_id=<id>&cluster_id=<id>`: binary protobuf PTY frames
//! (docs/protocols/connectrpc-and-pty.md#wspty-binary-framing).
//!
//! - Every binary message is exactly one `WsClientFrame` / `WsServerFrame`; text → close `1003`.
//! - The first frame must be `auth` within 5 s (else `1008`), answered by `auth_ack`. On the
//!   local IPC endpoint an empty `bearer_token` is the OS-authenticated operator; on the
//!   `--web` bridge it is refused (`auth_ack{ok=false}`, `1008`) and the token must be the
//!   loopback web token or a scoped token for this session.
//! - Optional scrollback replay (≤ 256 KiB), then live `stdout_data`; `stdin_data`, `resize`
//!   (non-zero) and `ping_nonce` → `pong_nonce`; `exited` then close `1000`.
//! - 30 s without any client frame (2 missed heartbeats) closes with `1001`; a lagging socket
//!   is closed with `1013` and should reconnect with `replay_scrollback = true`.
//!
//! ## Cross-cluster (`cluster_id` names a paired peer)
//!
//! The gateway authenticates the client locally (empty token only on local IPC; this daemon's
//! own scoped tokens never cover a remote session), resolves the peer (`auth_ack{ok=false}` +
//! `1008` if unknown, `1011` if unreachable), opens a signed, pinned-mTLS WebSocket to the peer's
//! `/ws/pty` and relays binary `WsClientFrame` / `WsServerFrame` messages **verbatim** in both
//! directions — including the peer's `auth_ack`, `exited` frames and close codes. The only
//! frame that may be rewritten is the client's `auth` frame when it carries this daemon's
//! loopback web token: that credential never leaves the daemon, so it is replaced by the empty
//! (peer-operator) token. Any other token is relayed untouched and validated by the owning peer.
//! On the federation listener an empty token is accepted only from a verified paired peer.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{Query, State};
use axum::response::Response;
use buffa::Message as _;
use futures::{SinkExt as _, StreamExt as _};
use ractor::ActorRef;
use serde::Deserialize;
use soramux_core::ids::SessionId;
use soramux_core::proto::__buffa::oneof::ws_client_frame::Payload as ClientPayload;
use soramux_core::proto::__buffa::oneof::ws_server_frame::Payload as ServerPayload;
use soramux_core::proto::{
    AgentTransport, AuthAck, AuthHandshake, PtyAttachRole, PtyKind, WsClientFrame, WsServerFrame,
};
use soramux_core::storage::SessionStore as _;
use soramux_transport::TransportKind;
use soramux_transport::peer::PeerWebSocket;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as PeerMessage;
use tokio_tungstenite::tungstenite::protocol::CloseFrame as PeerCloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode as PeerCloseCode;

use crate::actors::pty_io::{PtyAttachAck, PtyIoMsg};
use crate::actors::session::SessionMsg;
use crate::actors::session_supervisor::SessionSupervisorMsg;
use crate::context::{SharedCtx, call, call_infallible, now_ms};
use crate::error::DaemonError;
use crate::rpc::Caller;
use crate::rpc::cluster_router::{note_transport_failure, resolve_peer};
use crate::rpc::session::live_session;

/// Deadline for the first (`auth`) frame.
const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
/// Client silence (2 missed 15 s heartbeats) after which the socket is closed.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Per-socket outbound frame queue; overflow closes with `1013`.
const FRAME_QUEUE: usize = 1_024;
/// Close code for a server-side failure (`1011`, Proposed in the protocol doc).
const CLOSE_INTERNAL: u16 = close_code::ERROR;

/// Query string of the upgrade request.
#[derive(Debug, Deserialize)]
pub struct PtyQuery {
    session_id: String,
    #[serde(default)]
    cluster_id: String,
}

/// Upgrades `GET /ws/pty`. Host / Origin were already enforced by the `--web` listener
/// before this runs; `transport` is attached by the `authorize` middleware.
pub async fn upgrade(
    State(ctx): State<SharedCtx>,
    Extension(transport): Extension<TransportKind>,
    caller: Option<Extension<Caller>>,
    Query(query): Query<PtyQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let peer_caller = matches!(caller, Some(Extension(Caller::Peer(_))));
    ws.on_upgrade(move |socket| serve(ctx, transport, peer_caller, query, socket))
}

fn server_frame(payload: ServerPayload) -> Message {
    Message::Binary(
        WsServerFrame {
            payload: Some(payload),
            ..Default::default()
        }
        .encode_to_vec()
        .into(),
    )
}

async fn close(socket: &mut WebSocket, code: u16, reason: &str) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    if let Err(error) = socket.send(Message::Close(Some(frame))).await {
        tracing::debug!(%error, "failed to send /ws/pty close frame");
    }
}

async fn ack(
    socket: &mut WebSocket,
    ok: bool,
    message: &str,
    granted_role: PtyAttachRole,
    controller_client_id: &str,
) -> bool {
    socket
        .send(server_frame(ServerPayload::AuthAck(Box::new(AuthAck {
            ok,
            message: message.to_owned(),
            granted_role: granted_role.into(),
            controller_client_id: controller_client_id.to_owned(),
            ..Default::default()
        }))))
        .await
        .is_ok()
}

fn resolve_requested_role(role: buffa::EnumValue<PtyAttachRole>) -> Result<PtyAttachRole, String> {
    let role = role
        .as_known()
        .ok_or_else(|| format!("unknown PtyAttachRole value `{}`", role.to_i32()))?;
    Ok(crate::actors::pty_io::resolve_attach_role(role))
}

/// Reads the `auth` frame (decoded, plus its original bytes for verbatim relaying),
/// enforcing the 5 s deadline and binary framing.
async fn read_auth(socket: &mut WebSocket) -> Result<(AuthHandshake, Bytes), (u16, &'static str)> {
    let first = tokio::time::timeout(AUTH_TIMEOUT, socket.recv())
        .await
        .map_err(|_| (close_code::POLICY, "auth frame not received within 5 s"))?;
    match first {
        Some(Ok(Message::Binary(bytes))) => match WsClientFrame::decode_from_slice(&bytes) {
            Ok(WsClientFrame {
                payload: Some(ClientPayload::Auth(handshake)),
                ..
            }) => Ok((*handshake, bytes)),
            _ => Err((close_code::POLICY, "first frame must be auth")),
        },
        Some(Ok(Message::Text(_))) => Err((close_code::UNSUPPORTED, "binary frames only")),
        _ => Err((close_code::POLICY, "first frame must be auth")),
    }
}

/// Authenticated caller class for a `/ws/pty` connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WsCaller {
    /// Local IPC operator, `--web` loopback token operator, or verified paired peer operator.
    Operator,
    /// Scoped agent session token (`SORAMUX_SESSION_TOKEN`).
    Agent,
}

/// Validates and resolves `(requested_kind, session_transport, caller)` according to ADR 0010
/// §5.3.1–§5.3.2.
fn resolve_pty_kind(
    requested_kind: PtyKind,
    session_transport: AgentTransport,
    caller: WsCaller,
) -> Result<PtyKind, (u16, String)> {
    let resolved = match requested_kind {
        PtyKind::PTY_KIND_UNSPECIFIED => match session_transport {
            AgentTransport::AGENT_TRANSPORT_TERMINAL => PtyKind::PTY_KIND_TERMINAL,
            AgentTransport::AGENT_TRANSPORT_PTY => PtyKind::PTY_KIND_AGENT,
            AgentTransport::AGENT_TRANSPORT_ACP => {
                return Err((
                    close_code::POLICY,
                    "specify PTY_KIND_TERMINAL to open an operator shell on an ACP session"
                        .to_owned(),
                ));
            }
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED => {
                return Err((
                    close_code::POLICY,
                    "session has an unspecified transport".to_owned(),
                ));
            }
        },
        PtyKind::PTY_KIND_AGENT => {
            if session_transport != AgentTransport::AGENT_TRANSPORT_PTY {
                return Err((
                    close_code::POLICY,
                    "PTY_KIND_AGENT is only valid on AGENT_TRANSPORT_PTY sessions".to_owned(),
                ));
            }
            PtyKind::PTY_KIND_AGENT
        }
        PtyKind::PTY_KIND_TERMINAL => PtyKind::PTY_KIND_TERMINAL,
    };
    if resolved == PtyKind::PTY_KIND_TERMINAL && caller != WsCaller::Operator {
        return Err((
            close_code::POLICY,
            "PTY_KIND_TERMINAL requires operator authentication; agent tokens are rejected"
                .to_owned(),
        ));
    }
    Ok(resolved)
}

/// Authenticates the `AuthHandshake.bearer_token` before any session lookup.
fn authenticate_ws_caller(
    ctx: &SharedCtx,
    transport: TransportKind,
    peer_caller: bool,
    query: &PtyQuery,
    handshake: &AuthHandshake,
) -> Result<WsCaller, (u16, String)> {
    let token = handshake.bearer_token.as_str();
    if token.is_empty() {
        // Empty token: only the OS-authenticated local IPC operator, or a verified paired peer
        // relaying its own operator's request over the federation listener.
        let trusted = match transport {
            TransportKind::LocalIpc => true,
            TransportKind::PeerFederation => peer_caller,
            TransportKind::WebLoopback => ctx.web_no_auth,
        };
        if !trusted {
            return Err((
                close_code::POLICY,
                "the web bridge requires AuthHandshake.bearer_token".to_owned(),
            ));
        }
        return Ok(WsCaller::Operator);
    }
    if ctx.is_web_token(token) {
        return Ok(WsCaller::Operator);
    }
    // Otherwise a scoped agent token for exactly this session. Error texts never echo it.
    let claims = ctx
        .tokens
        .verify(token, now_ms())
        .map_err(|e| (close_code::POLICY, e.to_string()))?;
    if claims.cluster_id != ctx.cluster.cluster_id || claims.session_id != query.session_id {
        return Err((
            close_code::POLICY,
            "the token does not cover this session".to_owned(),
        ));
    }
    Ok(WsCaller::Agent)
}

/// Validates the handshake, enforces operator-only gating on `PTY_KIND_TERMINAL`, and dispatches
/// to either the live `SessionActor` PTY channel or `OperatorTerminalActor` (ADR 0010 §5.3).
async fn authorize(
    ctx: &SharedCtx,
    transport: TransportKind,
    peer_caller: bool,
    query: &PtyQuery,
    handshake: &AuthHandshake,
) -> Result<ActorRef<PtyIoMsg>, (u16, String)> {
    // Authenticate before revealing anything about clusters or sessions.
    let caller = authenticate_ws_caller(ctx, transport, peer_caller, query, handshake)?;
    if !ctx.is_local_cluster(&query.cluster_id) {
        return Err((
            close_code::POLICY,
            format!("cluster `{}` is not served here", query.cluster_id),
        ));
    }

    // Reject unknown PtyKind enum values and short-circuit explicit PTY_KIND_TERMINAL for agent
    // tokens before looking up the session (ADR 0010 §5.3.1–§5.3.2).
    let requested_kind = handshake.kind.as_known().ok_or_else(|| {
        (
            close_code::POLICY,
            format!("unknown PtyKind value `{}`", handshake.kind.to_i32()),
        )
    })?;
    if requested_kind == PtyKind::PTY_KIND_TERMINAL && caller != WsCaller::Operator {
        return Err((
            close_code::POLICY,
            "PTY_KIND_TERMINAL requires operator authentication; agent tokens are rejected"
                .to_owned(),
        ));
    }

    if query.session_id.is_empty() {
        return Err((close_code::POLICY, "session_id is required".to_owned()));
    }
    let stored = ctx
        .sqlite
        .get_session(&query.session_id)
        .await
        .map_err(|e| (CLOSE_INTERNAL, e.to_string()))?
        .ok_or_else(|| {
            (
                close_code::POLICY,
                format!("session `{}` not found", query.session_id),
            )
        })?;
    let session_transport = stored
        .transport
        .as_known()
        .unwrap_or(AgentTransport::AGENT_TRANSPORT_UNSPECIFIED);

    // Resolve PTY_KIND_UNSPECIFIED from the stored session transport and re-check the
    // operator-only gate on the resolved kind.
    let resolved_kind = resolve_pty_kind(requested_kind, session_transport, caller)?;

    dispatch_pty_channel(ctx, &query.session_id, resolved_kind, session_transport).await
}

async fn dispatch_pty_channel(
    ctx: &SharedCtx,
    session_id: &str,
    resolved_kind: PtyKind,
    session_transport: AgentTransport,
) -> Result<ActorRef<PtyIoMsg>, (u16, String)> {
    match (resolved_kind, session_transport) {
        (PtyKind::PTY_KIND_AGENT, AgentTransport::AGENT_TRANSPORT_PTY) => {
            let session = live_session(ctx, session_id)
                .await
                .map_err(map_session_lookup_error)?;
            let io = call_infallible(&session, |r| SessionMsg::PtyChannel { reply: r }, None)
                .await
                .map_err(|e| (CLOSE_INTERNAL, e.to_string()))?;
            io.ok_or_else(|| {
                (
                    close_code::POLICY,
                    "not a PTY session; ACP sessions stream through WatchEvents".to_owned(),
                )
            })
        }
        (PtyKind::PTY_KIND_TERMINAL, AgentTransport::AGENT_TRANSPORT_TERMINAL) => {
            // Standalone Terminal session: attach directly to its own live Channel::Pty.
            let session = live_session(ctx, session_id).await.map_err(|e| match e {
                DaemonError::FailedPrecondition(_) => (
                    close_code::POLICY,
                    "standalone terminal session is stopped; open a new Terminal session"
                        .to_owned(),
                ),
                other => map_session_lookup_error(other),
            })?;
            let io = call_infallible(&session, |r| SessionMsg::PtyChannel { reply: r }, None)
                .await
                .map_err(|e| (CLOSE_INTERNAL, e.to_string()))?;
            io.ok_or_else(|| {
                (
                    close_code::POLICY,
                    "standalone terminal session has no active PTY".to_owned(),
                )
            })
        }
        (PtyKind::PTY_KIND_TERMINAL, _) => {
            // ACP or PTY session: on-demand OperatorTerminalActor owned by SessionSupervisor.
            let supervisor = ctx
                .sessions()
                .map_err(|e| (CLOSE_INTERNAL, e.to_string()))?;
            call(
                &supervisor,
                |r| SessionSupervisorMsg::OpenOperatorTerminal {
                    session_id: session_id.to_owned(),
                    reply: r,
                },
                None,
            )
            .await
            .map_err(|e| match e {
                DaemonError::NotFound(m)
                | DaemonError::InvalidArgument(m)
                | DaemonError::FailedPrecondition(m) => (close_code::POLICY, m),
                other => (CLOSE_INTERNAL, other.to_string()),
            })
        }
        _ => Err((
            close_code::POLICY,
            "invalid PTY kind and session transport combination".to_owned(),
        )),
    }
}

fn map_session_lookup_error(error: DaemonError) -> (u16, String) {
    match error {
        DaemonError::NotFound(m) | DaemonError::InvalidArgument(m) => (close_code::POLICY, m),
        other => (CLOSE_INTERNAL, other.to_string()),
    }
}

/// Applies one client frame. Returns `false` when the socket must close.
async fn on_client_frame(
    socket: &mut WebSocket,
    io: &ActorRef<PtyIoMsg>,
    subscriber_id: u64,
    bytes: &[u8],
) -> bool {
    let Ok(frame) = WsClientFrame::decode_from_slice(bytes) else {
        close(socket, close_code::POLICY, "malformed WsClientFrame").await;
        return false;
    };
    match frame.payload {
        Some(ClientPayload::StdinData(data)) => {
            let result = call(
                io,
                |r| PtyIoMsg::Input {
                    subscriber_id,
                    bytes: data,
                    reply: r,
                },
                None,
            )
            .await;
            if let Err(error) = result
                && socket
                    .send(server_frame(ServerPayload::Error(error.to_string())))
                    .await
                    .is_err()
            {
                return false;
            }
        }
        Some(ClientPayload::Resize(size)) => {
            let resized = call(
                io,
                |r| PtyIoMsg::Resize {
                    subscriber_id,
                    cols: size.cols,
                    rows: size.rows,
                    reply: r,
                },
                None,
            )
            .await;
            if let Err(error) = resized
                && socket
                    .send(server_frame(ServerPayload::Error(error.to_string())))
                    .await
                    .is_err()
            {
                return false;
            }
        }
        Some(ClientPayload::ClaimControl(claim)) => {
            if let Err(error) = call(
                io,
                |r| PtyIoMsg::ClaimControl {
                    subscriber_id,
                    claim,
                    reply: r,
                },
                None,
            )
            .await
                && socket
                    .send(server_frame(ServerPayload::Error(error.to_string())))
                    .await
                    .is_err()
            {
                return false;
            }
        }
        Some(ClientPayload::PingNonce(nonce)) => {
            if socket
                .send(server_frame(ServerPayload::PongNonce(nonce)))
                .await
                .is_err()
            {
                return false;
            }
        }
        Some(ClientPayload::Auth(_)) | None => {}
    }
    true
}

/// Authorizes the handshake and attaches the socket to the PTY, answering with `auth_ack`.
/// Returns the PTY actor, its outbound frame stream and the subscriber id, or `None` after
/// closing the socket.
async fn attach_pty_socket(
    ctx: &SharedCtx,
    transport: TransportKind,
    peer_caller: bool,
    query: &PtyQuery,
    handshake: &AuthHandshake,
    resolved_role: PtyAttachRole,
    socket: &mut WebSocket,
) -> Option<(
    ActorRef<PtyIoMsg>,
    mpsc::Receiver<WsServerFrame>,
    Arc<AtomicBool>,
    u64,
)> {
    let io = match authorize(ctx, transport, peer_caller, query, handshake).await {
        Ok(io) => io,
        Err((code, reason)) => {
            if ack(socket, false, &reason, resolved_role, "").await {
                close(socket, code, &reason).await;
            }
            return None;
        }
    };
    let (sink, frames) = mpsc::channel(FRAME_QUEUE);
    let lagged = Arc::new(AtomicBool::new(false));
    let attach = call_infallible(
        &io,
        |r| PtyIoMsg::Attach {
            replay_scrollback: handshake.replay_scrollback,
            role: resolved_role,
            client_id: handshake.client_id.clone(),
            take_control: handshake.take_control,
            legacy_default: handshake.role.as_known()
                == Some(PtyAttachRole::PTY_ATTACH_ROLE_UNSPECIFIED),
            sink,
            lagged: Arc::clone(&lagged),
            reply: r,
        },
        None,
    )
    .await;
    let Ok(ack_info) = attach else {
        close(socket, CLOSE_INTERNAL, "PTY is gone").await;
        return None;
    };
    let PtyAttachAck {
        subscriber_id,
        granted_role,
        controller_client_id,
        ..
    } = ack_info;
    if !ack(socket, true, "", granted_role, &controller_client_id).await {
        let _ = io.send_message(PtyIoMsg::Detach(subscriber_id));
        return None;
    }
    Some((io, frames, lagged, subscriber_id))
}

async fn serve(
    ctx: SharedCtx,
    transport: TransportKind,
    peer_caller: bool,
    query: PtyQuery,
    mut socket: WebSocket,
) {
    let (handshake, auth_bytes) = match read_auth(&mut socket).await {
        Ok(read) => read,
        Err((code, reason)) => {
            close(&mut socket, code, reason).await;
            return;
        }
    };
    let resolved_role = match resolve_requested_role(handshake.role) {
        Ok(role) => role,
        Err(reason) => {
            close(&mut socket, close_code::POLICY, &reason).await;
            return;
        }
    };
    if !ctx.is_local_cluster(&query.cluster_id) && transport != TransportKind::PeerFederation {
        relay_remote(&ctx, transport, &query, &handshake, auth_bytes, socket).await;
        return;
    }
    let Some((io, mut frames, lagged, subscriber_id)) = attach_pty_socket(
        &ctx,
        transport,
        peer_caller,
        &query,
        &handshake,
        resolved_role,
        &mut socket,
    )
    .await
    else {
        return;
    };

    let mut idle = Box::pin(tokio::time::sleep(IDLE_TIMEOUT));
    loop {
        tokio::select! {
            () = ctx.shutdown.cancelled() => {
                close(&mut socket, close_code::AWAY, "daemon is shutting down").await;
                break;
            }
            () = &mut idle => {
                close(&mut socket, close_code::AWAY, "heartbeat timeout").await;
                break;
            }
            frame = frames.recv() => {
                let Some(frame) = frame else {
                    if lagged.load(Ordering::Acquire) {
                        close(&mut socket, close_code::AGAIN, "client too slow; reconnect with replay").await;
                    } else {
                        close(&mut socket, CLOSE_INTERNAL, "PTY channel closed").await;
                    }
                    break;
                };
                let exited = matches!(frame.payload, Some(ServerPayload::Exited(_)));
                if socket.send(Message::Binary(frame.encode_to_vec().into())).await.is_err() {
                    break;
                }
                if exited {
                    close(&mut socket, close_code::NORMAL, "process exited").await;
                    break;
                }
            }
            message = socket.recv() => {
                idle.as_mut().reset(tokio::time::Instant::now() + IDLE_TIMEOUT);
                match message {
                    Some(Ok(Message::Binary(bytes))) => {
                        if !on_client_frame(&mut socket, &io, subscriber_id, &bytes).await {
                            break;
                        }
                    }
                    Some(Ok(Message::Text(_))) => {
                        close(&mut socket, close_code::UNSUPPORTED, "binary frames only").await;
                        break;
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                }
            }
        }
    }
    let _ = io.send_message(PtyIoMsg::Detach(subscriber_id));
}

/// Rejects a remote attach before any upstream exists: `auth_ack{ok=false}` then `code`.
async fn refuse(socket: &mut WebSocket, code: u16, reason: &str) {
    if ack(
        socket,
        false,
        reason,
        PtyAttachRole::PTY_ATTACH_ROLE_UNSPECIFIED,
        "",
    )
    .await
    {
        close(socket, code, reason).await;
    }
}

/// Re-encodes a `--web` operator `AuthHandshake` with an empty bearer token for a paired peer,
/// preserving `replay_scrollback` and `kind` (ADR 0010 §5.3.1).
fn rewrite_web_operator_auth(handshake: &AuthHandshake) -> Bytes {
    let frame = WsClientFrame {
        payload: Some(ClientPayload::Auth(Box::new(AuthHandshake {
            bearer_token: String::new(),
            replay_scrollback: handshake.replay_scrollback,
            kind: handshake.kind,
            role: handshake.role,
            client_id: handshake.client_id.clone(),
            take_control: handshake.take_control,
            ..Default::default()
        }))),
        ..Default::default()
    };
    frame.encode_to_vec().into()
}

/// Decides which `auth` frame goes upstream for a remote attach (see the module docs).
fn upstream_auth(
    ctx: &SharedCtx,
    transport: TransportKind,
    handshake: &AuthHandshake,
    original: Bytes,
) -> Result<Bytes, String> {
    let token = handshake.bearer_token.as_str();
    if token.is_empty() {
        return if transport == TransportKind::LocalIpc
            || (transport == TransportKind::WebLoopback && ctx.web_no_auth)
        {
            Ok(original)
        } else {
            Err("the web bridge requires AuthHandshake.bearer_token".to_owned())
        };
    }
    if ctx.is_web_token(token) {
        // The operator on the web bridge: this daemon's token must never reach a peer.
        return Ok(rewrite_web_operator_auth(handshake));
    }
    if ctx.tokens.verify(token, now_ms()).is_ok() {
        return Err("this daemon's session tokens do not cover sessions on other clusters".into());
    }
    // End to end: a token minted by the owning peer is validated there, not here.
    Ok(original)
}

fn to_peer_close(code: u16, reason: &str) -> PeerMessage {
    PeerMessage::Close(Some(PeerCloseFrame {
        code: PeerCloseCode::from(code),
        reason: reason.to_owned().into(),
    }))
}

async fn close_upstream(upstream: &mut PeerWebSocket, code: u16, reason: &str) {
    if let Err(error) = upstream.send(to_peer_close(code, reason)).await {
        tracing::debug!(%error, "failed to close the upstream /ws/pty");
    }
}

/// Sends a terminal `error` frame and closes the client with `1011`.
async fn fail_client(socket: &mut WebSocket, reason: &str) {
    if socket
        .send(server_frame(ServerPayload::Error(reason.to_owned())))
        .await
        .is_ok()
    {
        close(socket, CLOSE_INTERNAL, reason).await;
    }
}

/// Transparent `/ws/pty` gateway to the peer owning `query.cluster_id`.
async fn relay_remote(
    ctx: &SharedCtx,
    transport: TransportKind,
    query: &PtyQuery,
    handshake: &AuthHandshake,
    auth_bytes: Bytes,
    mut socket: WebSocket,
) {
    let auth = match upstream_auth(ctx, transport, handshake, auth_bytes) {
        Ok(auth) => auth,
        Err(reason) => return refuse(&mut socket, close_code::POLICY, &reason).await,
    };
    if SessionId::parse(&query.session_id).is_err() {
        return refuse(
            &mut socket,
            close_code::POLICY,
            "session_id must be a UUIDv7",
        )
        .await;
    }
    let peer = match resolve_peer(ctx, &query.cluster_id).await {
        Ok(peer) => peer,
        Err(error) => {
            let code = if error.code == connectrpc::ErrorCode::NotFound {
                close_code::POLICY
            } else {
                CLOSE_INTERNAL
            };
            let reason = error
                .message
                .unwrap_or_else(|| "peer unavailable".to_owned());
            return refuse(&mut socket, code, &reason).await;
        }
    };
    let path = format!(
        "/ws/pty?session_id={}&cluster_id={}",
        query.session_id, peer.cluster_id
    );
    let mut upstream = match peer.client.connect_websocket(&path, &peer.cluster_id).await {
        Ok(upstream) => upstream,
        Err(error) => {
            note_transport_failure(ctx, &peer.cluster_id, &error);
            tracing::debug!(cluster_id = %peer.cluster_id, endpoint = %peer.endpoint_url, %error, "cannot open the upstream /ws/pty");
            let reason = format!("peer `{}` is unavailable", peer.cluster_id);
            return refuse(&mut socket, CLOSE_INTERNAL, &reason).await;
        }
    };
    if upstream.send(PeerMessage::Binary(auth)).await.is_err() {
        return fail_client(&mut socket, "peer connection lost").await;
    }
    pump(ctx, &peer.cluster_id, socket, upstream).await;
}

/// Relays binary frames verbatim in both directions until either side closes.
async fn pump(
    ctx: &SharedCtx,
    cluster_id: &str,
    mut socket: WebSocket,
    mut upstream: PeerWebSocket,
) {
    loop {
        tokio::select! {
            () = ctx.shutdown.cancelled() => {
                close_upstream(&mut upstream, close_code::AWAY, "gateway shutting down").await;
                close(&mut socket, close_code::AWAY, "daemon is shutting down").await;
                break;
            }
            message = socket.recv() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    if upstream.send(PeerMessage::Binary(bytes)).await.is_err() {
                        fail_client(&mut socket, "peer connection lost").await;
                        break;
                    }
                }
                Some(Ok(Message::Text(_))) => {
                    close_upstream(&mut upstream, close_code::NORMAL, "client violated framing").await;
                    close(&mut socket, close_code::UNSUPPORTED, "binary frames only").await;
                    break;
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(frame))) => {
                    let (code, reason) = frame.map_or((close_code::NORMAL, String::new()), |f| (f.code, f.reason.to_string()));
                    close_upstream(&mut upstream, code, &reason).await;
                    break;
                }
                Some(Err(_)) | None => {
                    close_upstream(&mut upstream, close_code::AWAY, "client went away").await;
                    break;
                }
            },
            message = upstream.next() => match message {
                Some(Ok(PeerMessage::Binary(bytes))) => {
                    if socket.send(Message::Binary(bytes)).await.is_err() {
                        close_upstream(&mut upstream, close_code::AWAY, "client went away").await;
                        break;
                    }
                }
                Some(Ok(PeerMessage::Close(frame))) => {
                    let (code, reason) = frame.map_or((close_code::NORMAL, String::new()), |f| (u16::from(f.code), f.reason.to_string()));
                    close(&mut socket, code, &reason).await;
                    break;
                }
                Some(Ok(PeerMessage::Text(_))) => {
                    close_upstream(&mut upstream, close_code::UNSUPPORTED, "binary frames only").await;
                    fail_client(&mut socket, "peer violated /ws/pty framing").await;
                    break;
                }
                Some(Ok(_)) => {}
                Some(Err(error)) => {
                    tracing::debug!(%cluster_id, %error, "upstream /ws/pty failed");
                    fail_client(&mut socket, "peer connection lost").await;
                    break;
                }
                None => {
                    fail_client(&mut socket, "peer connection lost").await;
                    break;
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_pty_kind_enforces_transport_and_operator_matrix() {
        use AgentTransport as T;
        use PtyKind as K;

        // UNSPECIFIED resolves by session transport.
        assert_eq!(
            resolve_pty_kind(
                K::PTY_KIND_UNSPECIFIED,
                T::AGENT_TRANSPORT_PTY,
                WsCaller::Operator
            )
            .unwrap(),
            K::PTY_KIND_AGENT
        );
        assert_eq!(
            resolve_pty_kind(
                K::PTY_KIND_UNSPECIFIED,
                T::AGENT_TRANSPORT_PTY,
                WsCaller::Agent
            )
            .unwrap(),
            K::PTY_KIND_AGENT
        );
        assert_eq!(
            resolve_pty_kind(
                K::PTY_KIND_UNSPECIFIED,
                T::AGENT_TRANSPORT_TERMINAL,
                WsCaller::Operator
            )
            .unwrap(),
            K::PTY_KIND_TERMINAL
        );
        // Agent sending UNSPECIFIED to TERMINAL session resolves to TERMINAL and is rejected.
        let (code, _) = resolve_pty_kind(
            K::PTY_KIND_UNSPECIFIED,
            T::AGENT_TRANSPORT_TERMINAL,
            WsCaller::Agent,
        )
        .unwrap_err();
        assert_eq!(code, close_code::POLICY);
        // UNSPECIFIED on ACP session is rejected for both callers.
        for caller in [WsCaller::Operator, WsCaller::Agent] {
            let (code, msg) =
                resolve_pty_kind(K::PTY_KIND_UNSPECIFIED, T::AGENT_TRANSPORT_ACP, caller)
                    .unwrap_err();
            assert_eq!(code, close_code::POLICY);
            assert!(msg.contains("PTY_KIND_TERMINAL"), "{msg}");
        }

        // PTY_KIND_AGENT is valid ONLY on AGENT_TRANSPORT_PTY sessions.
        assert_eq!(
            resolve_pty_kind(K::PTY_KIND_AGENT, T::AGENT_TRANSPORT_PTY, WsCaller::Agent).unwrap(),
            K::PTY_KIND_AGENT
        );
        for transport in [T::AGENT_TRANSPORT_ACP, T::AGENT_TRANSPORT_TERMINAL] {
            for caller in [WsCaller::Operator, WsCaller::Agent] {
                let (code, _) = resolve_pty_kind(K::PTY_KIND_AGENT, transport, caller).unwrap_err();
                assert_eq!(code, close_code::POLICY);
            }
        }

        // PTY_KIND_TERMINAL is operator-only across all transports.
        for transport in [
            T::AGENT_TRANSPORT_ACP,
            T::AGENT_TRANSPORT_PTY,
            T::AGENT_TRANSPORT_TERMINAL,
        ] {
            assert_eq!(
                resolve_pty_kind(K::PTY_KIND_TERMINAL, transport, WsCaller::Operator).unwrap(),
                K::PTY_KIND_TERMINAL
            );
            let (code, _) =
                resolve_pty_kind(K::PTY_KIND_TERMINAL, transport, WsCaller::Agent).unwrap_err();
            assert_eq!(code, close_code::POLICY);
        }
    }

    #[test]
    fn rewrite_web_operator_auth_strips_token_and_preserves_kind_and_replay() {
        let handshake = AuthHandshake {
            bearer_token: "secret-web-token".to_owned(),
            replay_scrollback: true,
            kind: PtyKind::PTY_KIND_TERMINAL.into(),
            role: PtyAttachRole::PTY_ATTACH_ROLE_OBSERVER.into(),
            client_id: "observer-window".to_owned(),
            take_control: true,
            ..Default::default()
        };
        let encoded = rewrite_web_operator_auth(&handshake);
        let decoded = WsClientFrame::decode_from_slice(&encoded).unwrap();
        let Some(ClientPayload::Auth(relayed)) = decoded.payload else {
            panic!("expected auth frame");
        };
        assert_eq!(relayed.bearer_token, "");
        assert!(relayed.replay_scrollback);
        assert_eq!(relayed.kind.as_known(), Some(PtyKind::PTY_KIND_TERMINAL));
        assert_eq!(
            relayed.role.as_known(),
            Some(PtyAttachRole::PTY_ATTACH_ROLE_OBSERVER)
        );
        assert_eq!(relayed.client_id, "observer-window");
        assert!(relayed.take_control);
    }
}
