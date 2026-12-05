//! `PtyIoActor`: the PTY fallback channel of one session
//! (docs/architecture/actor-supervision.md, docs/protocols/connectrpc-and-pty.md#wspty-binary-framing).
//!
//! A dedicated I/O task owns the [`PtyHandle`] (reads and writes both need `&mut`); the actor
//! owns the 256 KiB scrollback ring, persists it to redb, and fans ordered `WsServerFrame`s out
//! to attached `/ws/pty` sockets. Slow sockets are dropped (their handler closes `1013`).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::proto::__buffa::oneof::ws_server_frame::Payload as ServerPayload;
use soramux_core::proto::{PtyAttachRole, PtyControlChanged, PtyExit, PtyKind, WsServerFrame};
use soramux_core::runtime::PtySize;
use soramux_core::storage::ScrollbackStore as _;
use soramux_runtime::RuntimeError;
use soramux_runtime::pty::PtyHandle;
use soramux_storage::SCROLLBACK_MAX_BYTES;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::actors::operator_terminal::OperatorTerminalMsg;
use crate::actors::session::SessionMsg;
use crate::context::{SharedCtx, reply};
use crate::error::{DaemonError, DaemonResult};

/// Largest `stdout_data` frame sent during scrollback replay.
const REPLAY_CHUNK: usize = 32 * 1024;
/// How often a dirty scrollback ring is persisted.
const FLUSH_INTERVAL: Duration = Duration::from_secs(5);
/// How long [`PtyIoMsg::Kill`] waits for the child to be reaped.
const KILL_TIMEOUT: Duration = Duration::from_secs(5);

/// Commands for the PTY I/O task.
#[derive(Debug)]
enum IoCmd {
    Write(Vec<u8>),
    Resize(PtySize, oneshot::Sender<Result<(), RuntimeError>>),
    Kill(oneshot::Sender<()>),
}

/// Messages accepted by [`PtyIoActor`].
#[derive(Debug)]
pub enum PtyIoMsg {
    /// Terminal output from the I/O task.
    Output(Vec<u8>),
    /// The PTY child exited.
    Exited(i32),
    /// Attach a `/ws/pty` socket.
    Attach {
        /// Replay up to 256 KiB of scrollback first.
        replay_scrollback: bool,
        /// Controller or observer.
        role: PtyAttachRole,
        /// Stable per-window/panel client id (daemon-assigned when empty).
        client_id: String,
        /// Claim resize control immediately when `role` is CONTROLLER.
        take_control: bool,
        /// Set for a legacy `UNSPECIFIED` handshake (always takes control).
        legacy_default: bool,
        /// Bounded frame sink.
        sink: mpsc::Sender<WsServerFrame>,
        /// Set when the socket is dropped for falling behind.
        lagged: Arc<AtomicBool>,
        /// Successful attach details.
        reply: RpcReplyPort<PtyAttachAck>,
    },
    /// Detach a socket.
    Detach(u64),
    /// Direct daemon-side input (e.g. `SendPrompt` on a PTY session); not tied to a socket.
    DaemonInput(Vec<u8>),
    /// Bytes for the PTY master from a specific subscriber.
    Input {
        /// Attached subscriber.
        subscriber_id: u64,
        /// Input bytes.
        bytes: Vec<u8>,
        /// Reply with an error when the subscriber is an observer.
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// Resize the PTY from a specific subscriber (`cols`/`rows` must be non-zero).
    Resize {
        /// Attached subscriber.
        subscriber_id: u64,
        /// Columns.
        cols: u32,
        /// Rows.
        rows: u32,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// A controller requests or releases resize control.
    ClaimControl {
        /// Attached subscriber.
        subscriber_id: u64,
        /// `true` claims control, `false` releases it.
        claim: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// Persist the scrollback ring if it changed.
    Flush,
    /// Kill the child and wait (bounded) for it to be reaped.
    Kill {
        /// Reply port.
        reply: RpcReplyPort<()>,
    },
}

/// Who owns a [`PtyIoActor`] and receives its lifecycle notifications (ADR 0010 §5.3.3).
#[derive(Debug, Clone)]
pub enum PtyOwner {
    /// A [`SessionActor`](crate::actors::session::SessionActor) owning the session's primary
    /// PTY channel (`AGENT_TRANSPORT_PTY` or standalone `AGENT_TRANSPORT_TERMINAL`).
    Session(ActorRef<SessionMsg>),
    /// An on-demand operator terminal actor attached to an ACP or PTY session.
    Terminal(ActorRef<OperatorTerminalMsg>),
}

/// Start-up arguments.
#[derive(Debug)]
pub struct PtyIoArgs {
    /// Daemon context.
    pub ctx: SharedCtx,
    /// Owning session id.
    pub session_id: String,
    /// PTY kind (`PTY_KIND_TERMINAL` skips redb scrollback persistence, keeping only the
    /// in-memory ring).
    pub kind: PtyKind,
    /// The spawned PTY.
    pub pty: PtyHandle,
    /// Owning actor (receives exit and, for operator terminals, client-count notifications).
    pub owner: PtyOwner,
}

/// The PTY I/O actor.
#[derive(Debug)]
pub struct PtyIoActor;

struct Subscriber {
    sink: mpsc::Sender<WsServerFrame>,
    lagged: Arc<AtomicBool>,
    role: PtyAttachRole,
    client_id: String,
}

/// Successful attach response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyAttachAck {
    /// Daemon subscriber id used for detach/input/resize/claim.
    pub subscriber_id: u64,
    /// Resolved role (UNSPECIFIED never escapes the actor).
    pub granted_role: PtyAttachRole,
    /// Client id currently holding resize control, empty when none.
    pub controller_client_id: String,
    /// Authoritative PTY size when known.
    pub size: Option<(u32, u32)>,
}

struct AttachOptions {
    id: u64,
    role: PtyAttachRole,
    client_id: String,
    take_control: bool,
    legacy_default: bool,
    sink: mpsc::Sender<WsServerFrame>,
    lagged: Arc<AtomicBool>,
}

/// Actor state.
pub struct PtyIoState {
    ctx: SharedCtx,
    session_id: String,
    kind: PtyKind,
    owner: PtyOwner,
    io: mpsc::UnboundedSender<IoCmd>,
    io_task: JoinHandle<()>,
    flush_timer: Option<JoinHandle<()>>,
    ring: VecDeque<u8>,
    dirty: bool,
    exited: Option<i32>,
    subscribers: HashMap<u64, Subscriber>,
    next_subscriber: u64,
    /// Subscriber currently holding resize control.
    controller_subscriber_id: Option<u64>,
    /// Client id currently holding resize control.
    controller_client_id: Option<String>,
    /// Last size accepted from the active controller.
    last_size: Option<(u32, u32)>,
}

impl std::fmt::Debug for PtyIoState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyIoState")
            .field("session_id", &self.session_id)
            .field("kind", &self.kind)
            .field("exited", &self.exited)
            .field("subscribers", &self.subscribers.len())
            .field("controller_client_id", &self.controller_client_id)
            .field("last_size", &self.last_size)
            .finish_non_exhaustive()
    }
}

fn frame(payload: ServerPayload) -> WsServerFrame {
    WsServerFrame {
        payload: Some(payload),
        ..Default::default()
    }
}

fn exited_frame(code: i32) -> WsServerFrame {
    frame(ServerPayload::Exited(Box::new(PtyExit {
        exit_code: code,
        ..Default::default()
    })))
}

/// Resolves the wire role: UNSPECIFIED is the backward-compatible controller default.
#[must_use]
pub fn resolve_attach_role(role: PtyAttachRole) -> PtyAttachRole {
    match role {
        PtyAttachRole::PTY_ATTACH_ROLE_UNSPECIFIED => PtyAttachRole::PTY_ATTACH_ROLE_CONTROLLER,
        PtyAttachRole::PTY_ATTACH_ROLE_CONTROLLER | PtyAttachRole::PTY_ATTACH_ROLE_OBSERVER => role,
    }
}

/// Generates the server-side client id for a handshake that did not provide one.
#[must_use]
pub fn assign_client_id(subscriber_id: u64) -> String {
    format!("sub-{subscriber_id}")
}

/// Owns the PTY: pumps output to the actor and applies input/resize/kill commands.
async fn pty_io(
    mut pty: PtyHandle,
    mut cmds: mpsc::UnboundedReceiver<IoCmd>,
    actor: ActorRef<PtyIoMsg>,
) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(IoCmd::Write(bytes)) => {
                    if let Err(error) = pty.write(&bytes).await {
                        tracing::warn!(%error, "PTY write failed");
                    }
                }
                Some(IoCmd::Resize(size, done)) => {
                    let _ = done.send(pty.resize(size));
                }
                Some(IoCmd::Kill(done)) => {
                    if let Err(error) = pty.kill().await {
                        tracing::warn!(%error, "PTY kill failed");
                    }
                    let _ = done.send(());
                }
                None => {
                    // The actor is gone: never leave an orphaned agent behind.
                    if let Err(error) = pty.kill().await {
                        tracing::warn!(%error, "PTY kill on detach failed");
                    }
                    return;
                }
            },
            read = pty.read(&mut buf) => match read {
                Ok(0) | Err(_) => {
                    let code = pty.wait().await.unwrap_or(-1);
                    let _ = actor.send_message(PtyIoMsg::Exited(code));
                    return;
                }
                Ok(n) => {
                    if actor.send_message(PtyIoMsg::Output(buf[..n].to_vec())).is_err() {
                        let _ = pty.kill().await;
                        return;
                    }
                }
            },
        }
    }
}

impl PtyIoState {
    fn notify_clients(&self) {
        if let PtyOwner::Terminal(terminal) = &self.owner {
            let _ = terminal.send_message(OperatorTerminalMsg::ClientsChanged {
                count: self.subscribers.len(),
            });
        }
    }

    fn fan_out(&mut self, frame: &WsServerFrame) {
        let before = self.subscribers.len();
        self.subscribers
            .retain(|id, sub| match sub.sink.try_send(frame.clone()) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(subscriber = id, "/ws/pty client lagged; dropping it");
                    sub.lagged.store(true, Ordering::Release);
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            });
        let controller_dropped = self
            .controller_subscriber_id
            .is_some_and(|id| !self.subscribers.contains_key(&id));
        if controller_dropped {
            self.promote_remaining_controller();
            self.fan_out_control_changed();
        }
        if self.subscribers.len() != before {
            self.notify_clients();
        }
    }

    fn control_changed_frame(&self) -> WsServerFrame {
        let (cols, rows) = self.last_size.unwrap_or((0, 0));
        frame(ServerPayload::ControlChanged(Box::new(PtyControlChanged {
            controller_client_id: self.controller_client_id.clone().unwrap_or_default(),
            cols,
            rows,
            ..Default::default()
        })))
    }

    fn fan_out_control_changed(&mut self) {
        let control = self.control_changed_frame();
        self.fan_out(&control);
    }

    /// Whether `subscriber_id` holds active resize control.
    fn is_controller(&self, subscriber_id: u64) -> bool {
        self.controller_subscriber_id == Some(subscriber_id)
    }

    fn set_controller(&mut self, subscriber_id: Option<u64>) {
        self.controller_subscriber_id = subscriber_id;
        self.controller_client_id = subscriber_id
            .and_then(|id| self.subscribers.get(&id))
            .map(|subscriber| subscriber.client_id.clone());
    }

    /// Promotes the most recently attached remaining controller after a detach.
    fn promote_remaining_controller(&mut self) {
        let next = self
            .subscribers
            .iter()
            .filter(|(_, subscriber)| subscriber.role == PtyAttachRole::PTY_ATTACH_ROLE_CONTROLLER)
            .max_by_key(|(id, _)| *id)
            .map(|(id, _)| *id);
        self.set_controller(next);
    }

    fn detach(&mut self, id: u64) {
        if self.subscribers.remove(&id).is_some() {
            if self.controller_subscriber_id == Some(id) {
                self.promote_remaining_controller();
                self.fan_out_control_changed();
            }
            self.notify_clients();
        }
    }

    /// Records a successfully attached socket and returns its `(granted_role, client_id)`.
    fn register_attach(&mut self, attach: AttachOptions) -> (PtyAttachRole, String) {
        let id = attach.id;
        let role = resolve_attach_role(attach.role);
        let client_id = attach.client_id;
        let client_id = if client_id.is_empty() {
            assign_client_id(id)
        } else {
            client_id
        };
        let became_controller = role == PtyAttachRole::PTY_ATTACH_ROLE_CONTROLLER
            && (attach.legacy_default
                || attach.take_control
                || self.controller_subscriber_id.is_none());
        self.subscribers.insert(
            id,
            Subscriber {
                sink: attach.sink,
                lagged: attach.lagged,
                role,
                client_id: client_id.clone(),
            },
        );
        self.notify_clients();
        if became_controller {
            self.set_controller(Some(id));
            self.fan_out_control_changed();
        }
        (role, client_id)
    }

    fn attach_ack(&self, id: u64, role: PtyAttachRole) -> PtyAttachAck {
        PtyAttachAck {
            subscriber_id: id,
            granted_role: role,
            controller_client_id: self.controller_client_id.clone().unwrap_or_default(),
            size: self.last_size,
        }
    }

    fn attach_socket(&mut self, attach: AttachOptions, replay_scrollback: bool) -> PtyAttachAck {
        let id = attach.id;
        let sink = attach.sink.clone();
        let role = attach.role;
        let mut ok = true;
        if replay_scrollback {
            let bytes: Vec<u8> = self.ring.iter().copied().collect();
            for chunk in bytes.chunks(REPLAY_CHUNK) {
                ok &= sink
                    .try_send(frame(ServerPayload::StdoutData(chunk.to_vec())))
                    .is_ok();
            }
        }
        if let Some(code) = self.exited {
            let _ = sink.try_send(exited_frame(code));
            return self.attach_ack(id, resolve_attach_role(role));
        }
        if !ok {
            attach.lagged.store(true, Ordering::Release);
            return self.attach_ack(id, resolve_attach_role(role));
        }
        let (granted_role, _) = self.register_attach(attach);
        self.attach_ack(id, granted_role)
    }

    /// Validates that `subscriber_id` may send socket input.
    fn writable_role(&self, subscriber_id: u64) -> DaemonResult<PtyAttachRole> {
        let Some(role) = self.subscribers.get(&subscriber_id).map(|s| s.role) else {
            return Err(DaemonError::invalid("socket is not attached to this PTY"));
        };
        if role == PtyAttachRole::PTY_ATTACH_ROLE_OBSERVER {
            return Err(DaemonError::precondition(
                "observer cannot write or resize PTY",
            ));
        }
        Ok(role)
    }

    /// Applies a controller resize and broadcasts the authoritative size.
    async fn resize_from(&mut self, subscriber_id: u64, cols: u32, rows: u32) -> DaemonResult<()> {
        self.writable_role(subscriber_id)?;
        // Non-controlling controllers never fight over PTY dimensions.
        if !self.is_controller(subscriber_id) {
            return Ok(());
        }
        self.resize(cols, rows).await?;
        self.last_size = Some((cols, rows));
        self.fan_out_control_changed();
        Ok(())
    }

    /// Promotes or releases a controller in response to a `claim_control` frame.
    fn claim_control(&mut self, subscriber_id: u64, claim: bool) -> DaemonResult<()> {
        let role = self
            .subscribers
            .get(&subscriber_id)
            .map_or(PtyAttachRole::PTY_ATTACH_ROLE_UNSPECIFIED, |s| s.role);
        if role != PtyAttachRole::PTY_ATTACH_ROLE_CONTROLLER {
            return Err(DaemonError::precondition(
                "observer cannot claim PTY control",
            ));
        }
        if claim {
            self.set_controller(Some(subscriber_id));
            self.fan_out_control_changed();
        } else if self.is_controller(subscriber_id) {
            self.promote_remaining_controller();
            self.fan_out_control_changed();
        }
        Ok(())
    }

    fn send_input(&self, bytes: Vec<u8>) {
        if self.exited.is_none() && self.io.send(IoCmd::Write(bytes)).is_err() {
            tracing::debug!(session_id = %self.session_id, "PTY input after I/O task ended");
        }
    }

    fn on_output(&mut self, bytes: Vec<u8>) {
        self.ring.extend(bytes.iter().copied());
        let overflow = self.ring.len().saturating_sub(SCROLLBACK_MAX_BYTES);
        self.ring.drain(..overflow);
        if self.kind != PtyKind::PTY_KIND_TERMINAL {
            self.dirty = true;
        }
        self.fan_out(&frame(ServerPayload::StdoutData(bytes)));
    }

    async fn on_exited(&mut self, code: i32) {
        self.exited = Some(code);
        self.fan_out(&exited_frame(code));
        // Dropping the sinks lets every socket close with 1000 after `exited`.
        self.subscribers.clear();
        self.flush().await;
        match &self.owner {
            PtyOwner::Session(session) => {
                let _ = session.send_message(SessionMsg::PtyExited { exit_code: code });
            }
            PtyOwner::Terminal(terminal) => {
                let _ = terminal.send_message(OperatorTerminalMsg::ShellExited { exit_code: code });
            }
        }
    }

    fn next_attach(&mut self, options: AttachOptions, replay_scrollback: bool) -> PtyAttachAck {
        let id = self.next_subscriber;
        self.next_subscriber += 1;
        let options = AttachOptions { id, ..options };
        self.attach_socket(options, replay_scrollback)
    }

    async fn flush(&mut self) {
        // ADR 0010 §5.3.4: never persist interactive terminal scrollback to redb.
        if self.kind == PtyKind::PTY_KIND_TERMINAL || !self.dirty {
            return;
        }
        let bytes: Vec<u8> = self.ring.iter().copied().collect();
        match self
            .ctx
            .hot
            .write_scrollback(&self.session_id, &bytes)
            .await
        {
            Ok(()) => self.dirty = false,
            Err(error) => {
                tracing::warn!(session_id = %self.session_id, %error, "failed to persist scrollback");
            }
        }
    }

    async fn resize(&self, cols: u32, rows: u32) -> DaemonResult<()> {
        let (Ok(cols), Ok(rows)) = (u16::try_from(cols), u16::try_from(rows)) else {
            return Err(DaemonError::invalid("cols/rows must fit in u16"));
        };
        if cols == 0 || rows == 0 {
            return Err(DaemonError::invalid(
                "resize requires non-zero cols and rows",
            ));
        }
        let (done, wait) = oneshot::channel();
        self.io
            .send(IoCmd::Resize(PtySize { cols, rows }, done))
            .map_err(|_| DaemonError::unavailable("PTY has exited"))?;
        wait.await
            .map_err(|_| DaemonError::unavailable("PTY has exited"))?
            .map_err(DaemonError::from)
    }
}

impl Actor for PtyIoActor {
    type Msg = PtyIoMsg;
    type State = PtyIoState;
    type Arguments = PtyIoArgs;

    fn pre_start(
        &self,
        myself: ActorRef<Self::Msg>,
        args: PtyIoArgs,
    ) -> impl Future<Output = Result<Self::State, ActorProcessingErr>> + Send {
        let (io, cmds) = mpsc::unbounded_channel();
        let io_task = tokio::spawn(pty_io(args.pty, cmds, myself.clone()));
        let flush_timer = (args.kind != PtyKind::PTY_KIND_TERMINAL)
            .then(|| myself.send_interval(FLUSH_INTERVAL, || PtyIoMsg::Flush));
        std::future::ready(Ok(PtyIoState {
            ctx: args.ctx,
            session_id: args.session_id,
            kind: args.kind,
            owner: args.owner,
            io,
            io_task,
            flush_timer,
            ring: VecDeque::new(),
            dirty: false,
            exited: None,
            subscribers: HashMap::new(),
            next_subscriber: 1,
            controller_subscriber_id: None,
            controller_client_id: None,
            last_size: None,
        }))
    }

    async fn post_stop(
        &self,
        _myself: ActorRef<Self::Msg>,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        if let Some(timer) = &state.flush_timer {
            timer.abort();
        }
        state.flush().await;
        if state.exited.is_none() {
            let (done, wait) = oneshot::channel();
            if state.io.send(IoCmd::Kill(done)).is_ok() {
                let _ = tokio::time::timeout(KILL_TIMEOUT, wait).await;
            }
        }
        state.io_task.abort();
        Ok(())
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            PtyIoMsg::Output(bytes) => {
                state.on_output(bytes);
            }
            PtyIoMsg::Exited(code) => {
                state.on_exited(code).await;
            }
            PtyIoMsg::Attach {
                replay_scrollback,
                role,
                client_id,
                take_control,
                legacy_default,
                sink,
                lagged,
                reply: port,
            } => {
                let ack = state.next_attach(
                    AttachOptions {
                        role,
                        client_id,
                        take_control,
                        legacy_default,
                        sink,
                        lagged,
                        id: 0,
                    },
                    replay_scrollback,
                );
                reply(port, ack);
            }
            PtyIoMsg::Detach(id) => {
                state.detach(id);
            }
            PtyIoMsg::DaemonInput(bytes) => {
                state.send_input(bytes);
            }
            PtyIoMsg::Input {
                subscriber_id,
                bytes,
                reply: port,
            } => {
                let result = state
                    .writable_role(subscriber_id)
                    .map(|_| state.send_input(bytes));
                reply(port, result);
            }
            PtyIoMsg::Resize {
                subscriber_id,
                cols,
                rows,
                reply: port,
            } => {
                reply(port, state.resize_from(subscriber_id, cols, rows).await);
            }
            PtyIoMsg::ClaimControl {
                subscriber_id,
                claim,
                reply: port,
            } => {
                reply(port, state.claim_control(subscriber_id, claim));
            }
            PtyIoMsg::Flush => state.flush().await,
            PtyIoMsg::Kill { reply: port } => {
                if state.exited.is_none() {
                    let (done, wait) = oneshot::channel();
                    if state.io.send(IoCmd::Kill(done)).is_ok() {
                        let _ = tokio::time::timeout(KILL_TIMEOUT, wait).await;
                    }
                }
                reply(port, ());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use buffa::Message as _;

    use soramux_core::proto::__buffa::oneof::ws_server_frame::Payload as ServerPayload;

    use super::*;

    #[test]
    fn unspecified_role_is_backward_compatible_controller() {
        assert_eq!(
            resolve_attach_role(PtyAttachRole::PTY_ATTACH_ROLE_UNSPECIFIED),
            PtyAttachRole::PTY_ATTACH_ROLE_CONTROLLER
        );
        assert_eq!(
            resolve_attach_role(PtyAttachRole::PTY_ATTACH_ROLE_OBSERVER),
            PtyAttachRole::PTY_ATTACH_ROLE_OBSERVER
        );
        assert_eq!(assign_client_id(7), "sub-7");
    }

    #[test]
    fn control_changed_carries_controller_and_last_size() {
        let frame = WsServerFrame {
            payload: Some(ServerPayload::ControlChanged(Box::new(PtyControlChanged {
                controller_client_id: "window-a".to_owned(),
                cols: 132,
                rows: 43,
                ..Default::default()
            }))),
            ..Default::default()
        };
        let encoded = frame.encode_to_vec();
        let decoded = WsServerFrame::decode_from_slice(&encoded).unwrap();
        let Some(ServerPayload::ControlChanged(control)) = decoded.payload else {
            panic!("expected control_changed");
        };
        assert_eq!(control.controller_client_id, "window-a");
        assert_eq!(control.cols, 132);
        assert_eq!(control.rows, 43);
    }
}
