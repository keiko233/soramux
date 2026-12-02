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
use soramux_core::proto::{PtyExit, PtyKind, WsServerFrame};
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
        /// Bounded frame sink.
        sink: mpsc::Sender<WsServerFrame>,
        /// Set when the socket is dropped for falling behind.
        lagged: Arc<AtomicBool>,
        /// Reply with the subscriber id.
        reply: RpcReplyPort<u64>,
    },
    /// Detach a socket.
    Detach(u64),
    /// Bytes for the PTY master.
    Input(Vec<u8>),
    /// Resize the PTY (`cols`/`rows` must be non-zero).
    Resize {
        /// Columns.
        cols: u32,
        /// Rows.
        rows: u32,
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
}

impl std::fmt::Debug for PtyIoState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyIoState")
            .field("session_id", &self.session_id)
            .field("kind", &self.kind)
            .field("exited", &self.exited)
            .field("subscribers", &self.subscribers.len())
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
        if self.subscribers.len() != before {
            self.notify_clients();
        }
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
                state.ring.extend(bytes.iter().copied());
                let overflow = state.ring.len().saturating_sub(SCROLLBACK_MAX_BYTES);
                state.ring.drain(..overflow);
                if state.kind != PtyKind::PTY_KIND_TERMINAL {
                    state.dirty = true;
                }
                state.fan_out(&frame(ServerPayload::StdoutData(bytes)));
            }
            PtyIoMsg::Exited(code) => {
                state.exited = Some(code);
                state.fan_out(&exited_frame(code));
                // Dropping the sinks lets every socket close with 1000 after `exited`.
                state.subscribers.clear();
                state.flush().await;
                match &state.owner {
                    PtyOwner::Session(session) => {
                        let _ = session.send_message(SessionMsg::PtyExited { exit_code: code });
                    }
                    PtyOwner::Terminal(terminal) => {
                        let _ = terminal
                            .send_message(OperatorTerminalMsg::ShellExited { exit_code: code });
                    }
                }
            }
            PtyIoMsg::Attach {
                replay_scrollback,
                sink,
                lagged,
                reply: port,
            } => {
                let id = state.next_subscriber;
                state.next_subscriber += 1;
                let mut ok = true;
                if replay_scrollback {
                    let bytes: Vec<u8> = state.ring.iter().copied().collect();
                    for chunk in bytes.chunks(REPLAY_CHUNK) {
                        ok &= sink
                            .try_send(frame(ServerPayload::StdoutData(chunk.to_vec())))
                            .is_ok();
                    }
                }
                if let Some(code) = state.exited {
                    let _ = sink.try_send(exited_frame(code));
                } else if ok {
                    state.subscribers.insert(id, Subscriber { sink, lagged });
                    state.notify_clients();
                } else {
                    lagged.store(true, Ordering::Release);
                }
                reply(port, id);
            }
            PtyIoMsg::Detach(id) => {
                if state.subscribers.remove(&id).is_some() {
                    state.notify_clients();
                }
            }
            PtyIoMsg::Input(bytes) => {
                if state.exited.is_none() && state.io.send(IoCmd::Write(bytes)).is_err() {
                    tracing::debug!(session_id = %state.session_id, "PTY input after I/O task ended");
                }
            }
            PtyIoMsg::Resize {
                cols,
                rows,
                reply: port,
            } => {
                let result = state.resize(cols, rows).await;
                reply(port, result);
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
