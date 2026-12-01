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
use soramux_core::proto::{AuthAck, AuthHandshake, WsClientFrame, WsServerFrame};
use soramux_transport::TransportKind;
use soramux_transport::peer::PeerWebSocket;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as PeerMessage;
use tokio_tungstenite::tungstenite::protocol::CloseFrame as PeerCloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode as PeerCloseCode;

use crate::actors::pty_io::PtyIoMsg;
use crate::actors::session::SessionMsg;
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

/// Validates the handshake and resolves the session's `PtyIoActor`.
async fn authorize(
    ctx: &SharedCtx,
    transport: TransportKind,
    peer_caller: bool,
    query: &PtyQuery,
    handshake: &AuthHandshake,
) -> Result<ActorRef<PtyIoMsg>, (u16, String)> {
    // Authenticate before revealing anything about clusters or sessions.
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
    if !ctx.is_local_cluster(&query.cluster_id) && transport != TransportKind::PeerFederation {
        relay_remote(&ctx, transport, &query, &handshake, auth_bytes, socket).await;
        return;
    }
    let io = match authorize(&ctx, transport, peer_caller, &query, &handshake).await {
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

/// Rejects a remote attach before any upstream exists: `auth_ack{ok=false}` then `code`.
async fn refuse(socket: &mut WebSocket, code: u16, reason: &str) {
    if ack(socket, false, reason).await {
        close(socket, code, reason).await;
    }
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
        let frame = WsClientFrame {
            payload: Some(ClientPayload::Auth(Box::new(AuthHandshake {
                bearer_token: String::new(),
                replay_scrollback: handshake.replay_scrollback,
                ..Default::default()
            }))),
            ..Default::default()
        };
        return Ok(frame.encode_to_vec().into());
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
