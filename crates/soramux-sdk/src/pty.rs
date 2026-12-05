//! Binary WebSocket client for the daemon's local `/ws/pty` endpoint.

use buffa::Message as _;
use futures::{SinkExt, StreamExt};
use soramux_proto::v1::{
    AgentTransport, AuthHandshake, PtyAttachRole, PtyKind, PtyResize, Session, WsClientFrame,
    WsServerFrame,
};
use soramux_transport::{LocalStream, connect_local_stream};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

use crate::{SdkError, SoramuxClient};

/// An authenticated local PTY WebSocket.
#[derive(Debug)]
pub struct PtyConnection {
    socket: WebSocketStream<LocalStream>,
    granted_role: PtyAttachRole,
    controller_client_id: String,
}

/// Optional multi-view handshake parameters for [`PtyConnection::connect_with_options`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyAttachOptions {
    /// Replay up to 256 KiB of retained scrollback after authentication.
    pub replay_scrollback: bool,
    /// PTY kind; `PTY_KIND_UNSPECIFIED` resolves from the session transport.
    pub kind: PtyKind,
    /// Controller (`/ws/pty` write+resize) or read-only observer.
    pub role: PtyAttachRole,
    /// Stable per-window/panel client id; empty lets the daemon assign `sub-<id>`.
    pub client_id: String,
    /// Claim resize control immediately when `role` is `CONTROLLER`.
    pub take_control: bool,
}

/// The `PtyKind` to request for a session's Terminal view.
///
/// Every session exposes an operator shell on `PTY_KIND_TERMINAL`; only a legacy
/// `AGENT_TRANSPORT_PTY` session additionally owns an agent-TUI PTY on `PTY_KIND_AGENT`
/// (ADR 0010 §5.3). `AGENT_TRANSPORT_TERMINAL` sessions serve `PTY_KIND_TERMINAL` from their own
/// shell.
#[must_use]
pub fn terminal_pty_kind(session: &Session) -> PtyKind {
    match session.transport.as_known() {
        Some(AgentTransport::AGENT_TRANSPORT_PTY) => PtyKind::PTY_KIND_AGENT,
        _ => PtyKind::PTY_KIND_TERMINAL,
    }
}

impl PtyConnection {
    /// Connects and completes the daemon's initial authorization handshake with
    /// [`PtyKind::PTY_KIND_UNSPECIFIED`] (resolved server-side from the session's transport).
    ///
    /// # Errors
    /// Returns a typed error for IPC, WebSocket, authorization, or framing failures.
    pub async fn connect(
        client: &SoramuxClient,
        session_id: &str,
        replay_scrollback: bool,
    ) -> Result<Self, SdkError> {
        Self::connect_with_kind(
            client,
            session_id,
            replay_scrollback,
            PtyKind::PTY_KIND_UNSPECIFIED,
        )
        .await
    }

    /// Connects and completes the daemon's initial authorization handshake with an explicit
    /// [`PtyKind`] (e.g. [`PtyKind::PTY_KIND_TERMINAL`] for an operator shell on any session, or
    /// [`PtyKind::PTY_KIND_AGENT`] for a legacy `AGENT_TRANSPORT_PTY` session).
    ///
    /// # Errors
    /// Returns a typed error for IPC, WebSocket, authorization, or framing failures.
    pub async fn connect_with_kind(
        client: &SoramuxClient,
        session_id: &str,
        replay_scrollback: bool,
        kind: PtyKind,
    ) -> Result<Self, SdkError> {
        Self::connect_with_options(
            client,
            session_id,
            PtyAttachOptions {
                replay_scrollback,
                kind,
                role: PtyAttachRole::PTY_ATTACH_ROLE_UNSPECIFIED,
                client_id: String::new(),
                take_control: false,
            },
        )
        .await
    }

    /// Connects with explicit multi-view role/client id control.
    ///
    /// # Errors
    /// Returns a typed error for IPC, WebSocket, authorization, or framing failures.
    pub async fn connect_with_options(
        client: &SoramuxClient,
        session_id: &str,
        options: PtyAttachOptions,
    ) -> Result<Self, SdkError> {
        let path = format!(
            "ws://localhost/ws/pty?session_id={}&cluster_id={}",
            percent_encode(session_id),
            percent_encode(client.cluster_id().as_str())
        );
        let request = http::Request::builder()
            .uri(path)
            .header(http::header::HOST, "localhost")
            .body(())
            .map_err(|error| SdkError::InvalidArgument(error.to_string()))?;
        let stream = connect_local_stream(client.endpoint())
            .await
            .map_err(|error| SdkError::Unreachable(error.to_string()))?;
        let (mut socket, _) = tokio_tungstenite::client_async(request, stream)
            .await
            .map_err(|error| ws_error(&error))?;
        send_frame(
            &mut socket,
            WsClientFrame {
                payload: Some(
                    soramux_proto::v1::__buffa::oneof::ws_client_frame::Payload::Auth(Box::new(
                        AuthHandshake {
                            bearer_token: client
                                .config()
                                .session_token()
                                .unwrap_or_default()
                                .to_owned(),
                            replay_scrollback: options.replay_scrollback,
                            kind: options.kind.into(),
                            role: options.role.into(),
                            client_id: options.client_id,
                            take_control: options.take_control,
                            ..Default::default()
                        },
                    )),
                ),
                ..Default::default()
            },
        )
        .await?;
        let mut connection = Self {
            socket,
            granted_role: PtyAttachRole::PTY_ATTACH_ROLE_UNSPECIFIED,
            controller_client_id: String::new(),
        };
        match connection.recv().await {
            Some(Ok(frame)) => match frame.payload {
                Some(soramux_proto::v1::__buffa::oneof::ws_server_frame::Payload::AuthAck(ack))
                    if ack.ok =>
                {
                    connection.granted_role = ack
                        .granted_role
                        .as_known()
                        .unwrap_or(PtyAttachRole::PTY_ATTACH_ROLE_UNSPECIFIED);
                    connection
                        .controller_client_id
                        .clone_from(&ack.controller_client_id);
                    Ok(connection)
                }
                Some(soramux_proto::v1::__buffa::oneof::ws_server_frame::Payload::AuthAck(ack)) => {
                    Err(SdkError::Unauthenticated(ack.message.clone()))
                }
                Some(soramux_proto::v1::__buffa::oneof::ws_server_frame::Payload::Error(
                    reason,
                )) => Err(SdkError::PermissionDenied(reason.clone())),
                _ => Err(SdkError::Rpc {
                    code: "protocol".to_owned(),
                    message: "expected PTY authentication acknowledgement".to_owned(),
                }),
            },
            Some(Err(error)) => Err(error),
            None => Err(SdkError::Unavailable(
                "PTY socket closed during authentication".to_owned(),
            )),
        }
    }

    /// Role granted by the daemon (never `UNSPECIFIED` after a successful attach).
    #[must_use]
    pub fn granted_role(&self) -> PtyAttachRole {
        self.granted_role
    }

    /// Client id currently holding resize control, empty when none.
    #[must_use]
    pub fn controller_client_id(&self) -> &str {
        &self.controller_client_id
    }

    /// Claims or releases PTY resize control without reconnecting.
    ///
    /// # Errors
    /// Returns an error if the WebSocket send fails.
    pub async fn claim_control(&mut self, claim: bool) -> Result<(), SdkError> {
        send_frame(
            &mut self.socket,
            WsClientFrame {
                payload: Some(
                    soramux_proto::v1::__buffa::oneof::ws_client_frame::Payload::ClaimControl(
                        claim,
                    ),
                ),
                ..Default::default()
            },
        )
        .await
    }

    /// Sends input bytes to the session PTY.
    ///
    /// # Errors
    /// Returns an error if the WebSocket send fails.
    pub async fn send_input(&mut self, input: &[u8]) -> Result<(), SdkError> {
        send_frame(
            &mut self.socket,
            WsClientFrame {
                payload: Some(
                    soramux_proto::v1::__buffa::oneof::ws_client_frame::Payload::StdinData(
                        input.to_vec(),
                    ),
                ),
                ..Default::default()
            },
        )
        .await
    }

    /// Resizes the session PTY.
    ///
    /// # Errors
    /// Returns an error if the WebSocket send fails.
    pub async fn resize(&mut self, cols: u16, rows: u16) -> Result<(), SdkError> {
        send_frame(
            &mut self.socket,
            WsClientFrame {
                payload: Some(
                    soramux_proto::v1::__buffa::oneof::ws_client_frame::Payload::Resize(Box::new(
                        PtyResize {
                            cols: u32::from(cols),
                            rows: u32::from(rows),
                            ..Default::default()
                        },
                    )),
                ),
                ..Default::default()
            },
        )
        .await
    }

    /// Receives the next decoded server frame, or `None` after close.
    pub async fn recv(&mut self) -> Option<Result<WsServerFrame, SdkError>> {
        loop {
            match self.socket.next().await? {
                Ok(Message::Binary(bytes)) => {
                    let mut input = bytes.as_ref();
                    return Some(WsServerFrame::decode(&mut input).map_err(|error| {
                        SdkError::Rpc {
                            code: "decode".to_owned(),
                            message: error.to_string(),
                        }
                    }));
                }
                Ok(Message::Close(_)) => return None,
                Ok(Message::Ping(bytes)) => {
                    if let Err(error) = self.socket.send(Message::Pong(bytes)).await {
                        return Some(Err(ws_error(&error)));
                    }
                }
                Ok(Message::Pong(_) | Message::Frame(_)) => {}
                Ok(Message::Text(_)) => {
                    return Some(Err(SdkError::Rpc {
                        code: "protocol".to_owned(),
                        message: "expected binary PTY frame".to_owned(),
                    }));
                }
                Err(error) => return Some(Err(ws_error(&error))),
            }
        }
    }

    /// Closes the WebSocket cleanly.
    ///
    /// # Errors
    /// Returns an error if the WebSocket close handshake fails.
    pub async fn close(mut self) -> Result<(), SdkError> {
        self.socket
            .close(None)
            .await
            .map_err(|error| ws_error(&error))
    }
}

async fn send_frame(
    socket: &mut WebSocketStream<LocalStream>,
    frame: WsClientFrame,
) -> Result<(), SdkError> {
    socket
        .send(Message::Binary(frame.encode_to_vec().into()))
        .await
        .map_err(|error| ws_error(&error))
}

fn ws_error(error: &tokio_tungstenite::tungstenite::Error) -> SdkError {
    SdkError::Rpc {
        code: "websocket".to_owned(),
        message: error.to_string(),
    }
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use soramux_proto::v1::__buffa::oneof::ws_client_frame::Payload;

    #[test]
    fn client_frame_round_trips_with_buffa_wire_encoding() {
        let original = WsClientFrame {
            payload: Some(Payload::Auth(Box::new(AuthHandshake {
                bearer_token: "local-token".to_owned(),
                replay_scrollback: true,
                kind: PtyKind::PTY_KIND_TERMINAL.into(),
                ..Default::default()
            }))),
            ..Default::default()
        };
        let encoded = original.encode_to_vec();
        let mut bytes = encoded.as_slice();
        let decoded = WsClientFrame::decode(&mut bytes).expect("valid frame");
        assert_eq!(decoded, original);
    }

    #[test]
    fn attach_options_preserve_role_and_client_id() {
        let options = PtyAttachOptions {
            replay_scrollback: true,
            kind: PtyKind::PTY_KIND_TERMINAL,
            role: PtyAttachRole::PTY_ATTACH_ROLE_OBSERVER,
            client_id: "window-a".to_owned(),
            take_control: false,
        };
        assert_eq!(options.role, PtyAttachRole::PTY_ATTACH_ROLE_OBSERVER);
        assert_eq!(options.client_id, "window-a");
    }

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(
            percent_encode("session/with space"),
            "session%2Fwith%20space"
        );
    }

    #[test]
    fn terminal_view_uses_agent_kind_only_for_legacy_pty_sessions() {
        let legacy = Session {
            transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
            ..Default::default()
        };
        assert_eq!(terminal_pty_kind(&legacy), PtyKind::PTY_KIND_AGENT);

        for transport in [
            AgentTransport::AGENT_TRANSPORT_ACP,
            AgentTransport::AGENT_TRANSPORT_TERMINAL,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
        ] {
            let session = Session {
                transport: transport.into(),
                ..Default::default()
            };
            assert_eq!(terminal_pty_kind(&session), PtyKind::PTY_KIND_TERMINAL);
        }
    }
}
