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

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Extension;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{Query, State};
use axum::response::Response;
use buffa::Message as _;
use ractor::ActorRef;
use serde::Deserialize;
use soramux_core::proto::__buffa::oneof::ws_client_frame::Payload as ClientPayload;
use soramux_core::proto::__buffa::oneof::ws_server_frame::Payload as ServerPayload;
use soramux_core::proto::{AuthAck, AuthHandshake, WsClientFrame, WsServerFrame};
use soramux_transport::TransportKind;
use tokio::sync::mpsc;

use crate::actors::pty_io::PtyIoMsg;
use crate::actors::session::SessionMsg;
use crate::context::{SharedCtx, call, call_infallible, now_ms};
use crate::error::DaemonError;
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
    Query(query): Query<PtyQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| serve(ctx, transport, query, socket))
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

async fn ack(socket: &mut WebSocket, ok: bool, message: &str) -> bool {
    socket
        .send(server_frame(ServerPayload::AuthAck(Box::new(AuthAck {
            ok,
            message: message.to_owned(),
            ..Default::default()
        }))))
        .await
        .is_ok()
}

/// Reads the `auth` frame, enforcing the 5 s deadline and binary framing.
async fn read_auth(socket: &mut WebSocket) -> Result<AuthHandshake, (u16, &'static str)> {
    let first = tokio::time::timeout(AUTH_TIMEOUT, socket.recv())
        .await
        .map_err(|_| (close_code::POLICY, "auth frame not received within 5 s"))?;
    match first {
        Some(Ok(Message::Binary(bytes))) => match WsClientFrame::decode_from_slice(&bytes) {
            Ok(WsClientFrame {
                payload: Some(ClientPayload::Auth(handshake)),
                ..
            }) => Ok(*handshake),
            _ => Err((close_code::POLICY, "first frame must be auth")),
        },
        Some(Ok(Message::Text(_))) => Err((close_code::UNSUPPORTED, "binary frames only")),
        _ => Err((close_code::POLICY, "first frame must be auth")),
    }
}

/// Validates the handshake and resolves the session's `PtyIoActor`.
async fn authorize(
    ctx: &SharedCtx,
    transport: TransportKind,
    query: &PtyQuery,
    handshake: &AuthHandshake,
) -> Result<ActorRef<PtyIoMsg>, (u16, String)> {
    // Authenticate before revealing anything about clusters or sessions.
    let token = handshake.bearer_token.as_str();
    if token.is_empty() {
        // Empty token: only the OS-authenticated local IPC operator.
        if transport != TransportKind::LocalIpc {
            return Err((
                close_code::POLICY,
                "the web bridge requires AuthHandshake.bearer_token".to_owned(),
            ));
        }
    } else if !ctx.is_web_token(token) {
        // Otherwise the loopback web token (operator) or a scoped agent token for exactly
        // this session. Error texts never echo the token.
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
    }
    if !ctx.is_local_cluster(&query.cluster_id) {
        return Err((
            close_code::POLICY,
            format!("cluster `{}` is not served here", query.cluster_id),
        ));
    }
    let session = live_session(ctx, &query.session_id)
        .await
        .map_err(|e| match e {
            DaemonError::NotFound(m) | DaemonError::InvalidArgument(m) => (close_code::POLICY, m),
            other => (CLOSE_INTERNAL, other.to_string()),
        })?;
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

/// Applies one client frame. Returns `false` when the socket must close.
async fn on_client_frame(socket: &mut WebSocket, io: &ActorRef<PtyIoMsg>, bytes: &[u8]) -> bool {
    let Ok(frame) = WsClientFrame::decode_from_slice(bytes) else {
        close(socket, close_code::POLICY, "malformed WsClientFrame").await;
        return false;
    };
    match frame.payload {
        Some(ClientPayload::StdinData(data)) => {
            if io.send_message(PtyIoMsg::Input(data)).is_err() {
                close(socket, CLOSE_INTERNAL, "PTY is gone").await;
                return false;
            }
        }
        Some(ClientPayload::Resize(size)) => {
            let resized = call(
                io,
                |r| PtyIoMsg::Resize {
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

async fn serve(ctx: SharedCtx, transport: TransportKind, query: PtyQuery, mut socket: WebSocket) {
    let handshake = match read_auth(&mut socket).await {
        Ok(handshake) => handshake,
        Err((code, reason)) => {
            close(&mut socket, code, reason).await;
            return;
        }
    };
    let io = match authorize(&ctx, transport, &query, &handshake).await {
        Ok(io) => io,
        Err((code, reason)) => {
            if ack(&mut socket, false, &reason).await {
                close(&mut socket, code, &reason).await;
            }
            return;
        }
    };
    if !ack(&mut socket, true, "").await {
        return;
    }

    let (sink, mut frames) = mpsc::channel(FRAME_QUEUE);
    let lagged = Arc::new(AtomicBool::new(false));
    let Ok(subscriber) = call_infallible(
        &io,
        |r| PtyIoMsg::Attach {
            replay_scrollback: handshake.replay_scrollback,
            sink,
            lagged: Arc::clone(&lagged),
            reply: r,
        },
        None,
    )
    .await
    else {
        close(&mut socket, CLOSE_INTERNAL, "PTY is gone").await;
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
                        if !on_client_frame(&mut socket, &io, &bytes).await {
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
    let _ = io.send_message(PtyIoMsg::Detach(subscriber));
}
