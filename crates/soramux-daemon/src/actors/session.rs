//! `SessionActor`: one agent session's state machine and its **single** agent channel
//! (docs/architecture/actor-supervision.md, docs/protocols/acp-integration.md).
//!
//! - **ACP (primary):** the actor owns an [`AcpSessionHandle`] and a managed ACP pump task
//!   (the `AcpClientActor` role). The pump forwards `session/update`s and permission requests
//!   and runs `session/prompt` turns; after a turn returns it drains already-queued updates
//!   before reporting `turn_ended`, so `WatchEvents` subscribers always see a turn's last
//!   update before its end. Status is derived from protocol state only:
//!   `STARTING → IDLE ⇄ RUNNING ⇄ WAITING_ASK`, then `STOPPED` / `FAILED`.
//! - **PTY (fallback):** a linked [`PtyIoActor`] owns the PTY; status is
//!   `STARTING → RUNNING → STOPPED / FAILED` driven by its exit code.
//!
//! Every status change is persisted to SQLite and published as `session_upserted`; every ACP
//! update is persisted to `transcript_items` and published as `acp_update`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, EnvVariable, McpServer, McpServerStdio, MessageId, ResourceLink,
    SessionConfigOption, SessionUpdate, TextContent,
};
use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::agent::{AcpTransportFlavor, is_valid_option_value};
use soramux_core::attachment::AttachmentRecord;
use soramux_core::capability::CapabilityProbeOutcome;
use soramux_core::ids::AskId;
use soramux_core::integration::ResolvedIntegrationPlan;
use soramux_core::orchestration::{
    DEFAULT_HOST_RUNTIME_MODE, PermissionDecision, permission_decision, resolve_runtime_mode,
};
use soramux_core::prompt::{
    OrchestratorPromptContext, PromptRenderSpec, PromptTier, render_mode_aware_prompt,
};
use soramux_core::proto::{
    AccountProfile, AgentProvider, AgentTransport, AskKind, AskOption, AskRequest,
    CapabilitySource, McpSurface, PermissionOptionKind, Project, PromptStopReason, PromptTurnEnded,
    PtyKind, RuntimeKind, RuntimeMode, SendPromptRequest, Session, SessionStatus,
    ToolIntegrationMode, WorkspaceInvalidated, WorkspaceInvalidationKind,
};
use soramux_core::runtime::{
    AccountEnvSpec, InjectedSessionEnv, RuntimeDriver as _, SpawnSpec, build_sanitized_env,
};
use soramux_core::storage::{AttachmentStore as _, SessionStore as _, TranscriptStore as _};
use soramux_runtime::RuntimeError;
use soramux_runtime::acp::{
    AcpClientEvent, AcpInitInfo, AcpPermissionDecision, AcpPermissionPrompt, AcpSessionConfig,
    AcpSessionHandle, HelperExecTarget, ResolvedAttachment, config_options_to_probe_outcome,
    extract_model_and_effort, find_effort_config_option, find_model_config_option, forward_stderr,
};
use soramux_runtime::apple_container::{
    APPLE_CONTAINER_AGENT_SOCKET, APPLE_CONTAINER_HOME, APPLE_CONTAINER_WORKSPACE,
    AppleContainerDriver, AppleContainerProcess, AppleContainerSpec,
};
use soramux_runtime::host::HostProcess;
use soramux_runtime::oci::{
    CONTAINER_AGENT_SOCKET, CONTAINER_ENV_PASSTHROUGH, CONTAINER_HOME, CONTAINER_WORKSPACE,
    LABEL_SESSION_ID, OciCacheMounts, OciContainerSpec, OciDriver, OciEngine, OciMountSpec,
    OciProcess, build_container_mounts, cache_env, container_config_dir,
};
use soramux_runtime::pty::PtyHandle;
use soramux_runtime::wsl::{WslConfig, WslDriver, WslProcess};
use soramux_transport::LocalEndpoint;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::actors::account::AccountQuotaMsg;
use crate::actors::capability::CapabilityRegistryMsg;
use crate::actors::coordination::CoordinationMsg;
use crate::actors::pty_io::{PtyIoActor, PtyIoArgs, PtyIoMsg, PtyOwner};
use crate::actors::session_supervisor::SessionSupervisorMsg;
use crate::actors::usage::{AcpUsageSample, UsageScannerMsg};
use crate::actors::worktree::WorktreeMsg;
use crate::actors::{is_terminal_status, status_of};
use crate::attachment_store::attachments_root;
use crate::context::{SharedCtx, call, call_infallible, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::agent_proxy::AgentProxy;

/// Initial PTY size `(cols, rows)`.
const DEFAULT_PTY_SIZE: (u16, u16) = (120, 40);
/// Bounded wait for a PTY child to be killed during teardown.
const PTY_KILL_TIMEOUT: Duration = Duration::from_secs(10);

/// How a Podman/Docker session runs (prepared and validated by `SessionSupervisor`).
#[derive(Debug, Clone)]
pub struct ContainerLaunch {
    /// Connected engine.
    pub engine: OciEngine,
    /// Image (present locally).
    pub image: String,
    /// `<repo_root>/.git` for worktree sessions.
    pub common_git_dir: Option<PathBuf>,
    /// Shared build caches.
    pub caches: OciCacheMounts,
}

impl From<(OciEngine, String)> for ContainerLaunch {
    fn from((engine, image): (OciEngine, String)) -> Self {
        Self {
            engine,
            image,
            common_git_dir: None,
            caches: OciCacheMounts::default(),
        }
    }
}

/// Validation and launch data for a non-host runtime.
#[derive(Debug, Clone)]
pub enum PlatformLaunch {
    /// Podman/Docker container.
    Oci(Box<ContainerLaunch>),
    /// Apple Container microVM.
    AppleContainer(Box<AppleContainerLaunch>),
    /// WSL2.
    Wsl(WslLaunch),
}

/// Prepared Apple Container launch (mount data is finalized per session).
#[derive(Debug, Clone)]
pub struct AppleContainerLaunch {
    /// Image (present locally).
    pub image: String,
    /// `<repo_root>/.git` for worktree sessions.
    pub common_git_dir: Option<PathBuf>,
}

/// Prepared WSL launch.
#[derive(Debug, Clone)]
pub struct WslLaunch {
    /// Launcher and optional distribution.
    pub config: WslConfig,
}

/// The agent process behind an ACP channel.
#[derive(Debug)]
enum AgentProcess {
    Host(HostProcess),
    Oci(OciProcess),
    Apple(AppleContainerProcess),
    Wsl(WslProcess),
}

/// Container-side view of an ACP session.
struct ContainerAcp {
    agent_root: PathBuf,
    helper_exec: Option<HelperExecTarget>,
}

/// I/O and process of a freshly spawned ACP agent.
struct AcpStart<W, R, E> {
    stdin: W,
    stdout: R,
    stderr: Option<E>,
    process: AgentProcess,
    env: BTreeMap<String, String>,
    resume: Option<String>,
    container: Option<ContainerAcp>,
}

/// Messages accepted by [`SessionActor`].
#[derive(Debug)]
pub enum SessionMsg {
    /// Spawn the agent and open its channel; replies once the session is usable.
    Start {
        /// Reply with the session snapshot.
        reply: RpcReplyPort<DaemonResult<Session>>,
    },
    /// ACP: start a prompt turn. PTY: write `text` to the terminal.
    SendPrompt {
        /// The request.
        request: SendPromptRequest,
        /// Accepted (the turn's end arrives as `turn_ended`).
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// ACP `session/cancel`.
    CancelPrompt {
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// ACP `session/set_mode`.
    SetMode {
        /// Mode id.
        mode_id: String,
        /// Reply with the updated session.
        reply: RpcReplyPort<DaemonResult<Session>>,
    },
    /// Internal: the agent accepted a mode change.
    ModeApplied {
        /// Mode id.
        mode_id: String,
        /// Original `SetMode` reply port.
        reply: RpcReplyPort<DaemonResult<Session>>,
    },
    /// ACP `session/set_config_option` for `model` and/or `thought_level`.
    SetModel {
        /// Optional model id (empty leaves current model unchanged).
        model_id: String,
        /// Optional reasoning effort (empty leaves current effort unchanged).
        reasoning_effort: String,
        /// Reply with the updated session.
        reply: RpcReplyPort<DaemonResult<Session>>,
    },
    /// Internal: the agent accepted a model/effort config change.
    ModelApplied {
        /// Full refreshed ACP `configOptions` returned by the agent.
        config_options: Vec<SessionConfigOption>,
        /// Requested model id (if changed).
        requested_model: String,
        /// Requested reasoning effort (if changed).
        requested_effort: String,
        /// Original `SetModel` reply port.
        reply: RpcReplyPort<DaemonResult<Session>>,
    },
    /// Rebind the session to another account profile and restart its agent.
    SwitchAccount {
        /// The new profile.
        profile: Box<AccountProfile>,
        /// Resume the ACP session (`session/load`) when the agent supports it.
        auto_resume: bool,
        /// Reply with the updated session.
        reply: RpcReplyPort<DaemonResult<Session>>,
    },
    /// Renames a running session. The actor owns the in-memory snapshot it upserts on every
    /// status change, so a live rename must go through it or the old title would be written back.
    Rename {
        /// Validated, trimmed title.
        title: String,
        /// Reply with the updated session.
        reply: RpcReplyPort<DaemonResult<Session>>,
    },
    /// Stop the agent and the session.
    Stop {
        /// Kill without a graceful close.
        force_kill: bool,
        /// Remove the session's worktree when it is clean.
        cleanup_worktree: bool,
        /// Recorded as the stop reason.
        reason: Option<String>,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// Current snapshot.
    Snapshot {
        /// Reply port.
        reply: RpcReplyPort<Session>,
    },
    /// The session's `PtyIoActor`, if it is a PTY session.
    PtyChannel {
        /// Reply port.
        reply: RpcReplyPort<Option<ActorRef<PtyIoMsg>>>,
    },
    /// Answer a pending ACP permission request (routed by `CoordinationActor`).
    ResolvePermission {
        /// Ask id.
        ask_id: String,
        /// Decision.
        decision: AcpPermissionDecision,
    },
    /// Switch the live permission policy and persist it.
    SetRuntimeMode {
        /// Requested policy; `UNSPECIFIED` is rejected.
        runtime_mode: RuntimeMode,
        /// Reply with the updated session.
        reply: RpcReplyPort<DaemonResult<Session>>,
    },
    /// A delegated child changed state (sent by `CoordinationActor` through the supervisor).
    ChildTaskUpdate {
        /// Rendered wakeup prompt.
        text: String,
    },
    /// The human answered or cancelled a question the agent is no longer waiting on (
    /// non-blocking ask, client timeout, or MCP cancellation). Sent by `CoordinationActor`
    /// through the supervisor; ACP sessions receive it as a new turn (or a queued wakeup).
    AskResolvedWakeup {
        /// Rendered wakeup prompt.
        text: String,
    },
    /// Internal: one event from the ACP connection.
    Acp {
        /// Channel generation the event belongs to.
        generation: u64,
        /// The event.
        event: AcpClientEvent,
    },
    /// Internal: a prompt turn finished.
    TurnEnded {
        /// Channel generation the turn belongs to.
        generation: u64,
        /// Turn result.
        result: Result<PromptTurnEnded, RuntimeError>,
    },
    /// Interrupts an active ACP turn (if any) and dispatches a mid-turn steering prompt (ADR 0017).
    SteerPrompt {
        /// Steering prompt payload.
        request: SendPromptRequest,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// Quiesces an active ACP turn and resets transcript replay context for `RewindSession`.
    PrepareRewind {
        /// Truncated transcript index boundary.
        target_transcript_index: u64,
        /// Portable replay digest prepended to the next prompt turn.
        replay_primer: Option<String>,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// Hydrates `goal` / `fork` metadata from SQLite onto the live in-memory `Session`.
    SyncTurnMeta {
        /// Reply with the refreshed snapshot.
        reply: RpcReplyPort<Session>,
    },
    /// Drains the head of the server-side FIFO prompt queue when the session is idle.
    DrainPromptQueue,
    /// Attaches a portable handoff digest to be prepended on the first user turn of a forked session.
    SetForkPrimer {
        /// Synthesized handoff packet.
        primer: String,
    },
    /// Internal: the PTY child exited.
    PtyExited {
        /// Exit code (`-1` when killed by a signal).
        exit_code: i32,
    },
}

/// Pre-turn Git checkpoint metadata paired with the post-turn diff stat calculation (ADR 0017).
#[derive(Debug, Clone)]
struct ActiveTurnCheckpoint {
    turn_number: u32,
    tree_oid: String,
    commit_oid: String,
    prompt_excerpt: String,
}

/// Resolved environment layers carried from `SessionSupervisor` into [`SessionActor`] so child
/// processes receive the authoritative 6-layer environment (ADR 0010 §3.3.5, §3.4.2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchEnv {
    /// Resolver-owned runner vars (`NO_BROWSER`, `npm_config_*`, `UV_*`): layer 2.
    pub runner_env: BTreeMap<String, String>,
    /// Tier 1 override env (`agents.toml` / `custom_agents.env`): layer 4.
    pub override_env: BTreeMap<String, String>,
    /// Optional `[acp].node_bin_dir` prepended to child `PATH` on host launches: layer 1.
    pub node_bin_dir: Option<PathBuf>,
    /// `<data_dir>/bin` prepended to child `PATH` when the effective plan uses the CLI
    /// (ADR 0015 §5.3). `None` for container runtimes and `DISABLED` mode.
    pub soramux_bin_dir: Option<PathBuf>,
    /// Validated `provider_slug` for non-built-in agents (`registry-*` / `custom-*`): layer 3.
    pub provider_slug: Option<String>,
    /// Optional custom config-dir env var name for non-built-in agents: layer 3.
    pub config_dir_env: Option<String>,
}

/// Start-up arguments (prepared and validated by `SessionSupervisor`).
#[derive(Debug)]
pub struct SessionArgs {
    /// Daemon context.
    pub ctx: SharedCtx,
    /// Persisted `STARTING` snapshot.
    pub session: Session,
    /// Resolved agent argv.
    pub argv: Vec<String>,
    /// Argv before per-profile executable/launch-arg overrides (used when switching accounts).
    pub base_argv: Vec<String>,
    /// Whether a profile `executable_path` may replace `argv[0]` (see `apply_profile_launch`).
    pub profile_executable: crate::actors::account::ProfileExecutable,
    /// Wire protocol flavor (official ACP SDK vs built-in direct CLI bridge, ADR 0022).
    pub acp_flavor: AcpTransportFlavor,
    /// Resolved environment layers (ADR 0010 §3.3.5).
    pub launch_env: LaunchEnv,
    /// Account profile (`None` is permitted only for standalone `AGENT_TRANSPORT_TERMINAL`
    /// sessions, ADR 0010 §5.1).
    pub profile: Option<AccountProfile>,
    /// Project, if any.
    pub project: Option<Project>,
    /// First task text.
    pub initial_prompt: String,
    /// Inject the orchestrator prompt template.
    pub inject_orchestrator_prompt: bool,
    /// Initial ACP mode.
    pub mode_id: String,
    /// Optional requested model id (applied via ACP `session/set_config_option` on start).
    pub model_id: String,
    /// Optional requested reasoning effort (applied via ACP `session/set_config_option` on start).
    pub reasoning_effort: String,
    /// Uploaded attachment ids delivered with the first prompt.
    pub initial_attachment_ids: Vec<String>,
    /// Workspace-relative resource links delivered with the first prompt.
    pub initial_resource_paths: Vec<String>,
    /// Run in a Podman/Docker container instead of on the host.
    pub launch: Option<PlatformLaunch>,
    /// Resolved ADR 0015 tool-integration plan for this session.
    pub integration: ResolvedIntegrationPlan,
    /// Delegation depth (`0` top-level), rendered into the mode-aware prompt.
    pub caller_depth: u32,
    /// Whether this session's first prompt already carries the mode-aware primer (see the
    /// §6.3 truth table); recomputed on account switch and resume.
    pub primer: SessionPrimer,
}

/// How the mode-aware primer reaches the agent (ADR 0015 §6.3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionPrimer {
    /// Rendered prompt, when the plan uses a primer and it applies to this session.
    pub prompt: Option<String>,
}

/// The session actor.
#[derive(Debug)]
pub struct SessionActor;

#[expect(
    clippy::large_enum_variant,
    reason = "one Channel per session, replaced only on (re)start"
)]
enum Channel {
    None,
    Acp {
        handle: Arc<AcpSessionHandle>,
        prompts: mpsc::UnboundedSender<PromptDispatch>,
        process: Option<AgentProcess>,
        _pump: JoinHandle<()>,
    },
    Pty {
        io: ActorRef<PtyIoMsg>,
    },
}

/// One prompt turn after daemon-side attachment resolution.
#[derive(Debug)]
struct PromptDispatch {
    request: SendPromptRequest,
    attachments: Vec<ResolvedAttachment>,
}

/// Actor state.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent session lifecycle flags mirror the persisted Session/ACP state"
)]
pub struct SessionState {
    ctx: SharedCtx,
    session: Session,
    argv: Vec<String>,
    base_argv: Vec<String>,
    profile_executable: crate::actors::account::ProfileExecutable,
    acp_flavor: AcpTransportFlavor,
    pending_claude_session_id: Option<String>,
    launch_env: LaunchEnv,
    profile: Option<AccountProfile>,
    project: Option<Project>,
    initial_prompt: String,
    inject_orchestrator_prompt: bool,
    mode_id: String,
    model_id: String,
    reasoning_effort: String,
    initial_attachment_ids: Vec<String>,
    initial_resource_paths: Vec<String>,
    config_options: Vec<SessionConfigOption>,
    channel: Channel,
    /// Bumped whenever the channel is replaced; events from older channels are ignored.
    generation: u64,
    pending: HashMap<String, AcpPermissionPrompt>,
    turn_in_flight: bool,
    stopping: bool,
    failure_reason: Option<String>,
    /// Next ACP transcript index (indices start at 1; `GetTranscript(after_index = 0)` reads all).
    next_index: u64,
    /// Non-host runtime plan (`None`: host session).
    launch: Option<PlatformLaunch>,
    /// Driver of the current session container.
    oci: Option<OciDriver>,
    /// Driver of the current Apple Container microVM.
    apple: Option<AppleContainerDriver>,
    /// Driver of the current WSL session.
    wsl: Option<WslDriver>,
    /// Per-session restricted proxy socket of the current container.
    proxy: Option<AgentProxy>,
    /// Child-task notifications waiting for the current turn to end.
    pending_wakeups: Vec<String>,
    /// Resolved ADR 0015 integration plan for this session.
    integration: ResolvedIntegrationPlan,
    /// Delegation depth for the mode-aware prompt.
    caller_depth: u32,
    /// Rendered mode-aware prompt (native `SystemPrompt` / first-turn primer).
    primer_prompt: Option<String>,
    /// `true` when the primer is delivered by native ACP `SystemPrompt`.
    primer_native: bool,
    /// `true` when the primer has already reached the agent (`sessions.primer_delivered`).
    primer_delivered: bool,
    /// Pre-turn Git checkpoint captured before the active ACP turn dispatched.
    active_turn_checkpoint: Option<ActiveTurnCheckpoint>,
    /// Queued mid-turn operator steering request waiting for `session/cancel` to settle.
    pending_steer: Option<SendPromptRequest>,
    /// One-shot cross-provider fork / rewind replay digest prepended to the next user turn.
    fork_primer: Option<String>,
}

impl std::fmt::Debug for SessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionState")
            .field("session_id", &self.session.session_id)
            .field("status", &self.session.status)
            .finish_non_exhaustive()
    }
}

/// One in-flight `session/prompt` turn.
type Turn = std::pin::Pin<Box<dyn Future<Output = Result<PromptTurnEnded, RuntimeError>> + Send>>;

/// What woke the ACP pump.
enum Step {
    Event(Option<AcpClientEvent>),
    Prompt(Option<PromptDispatch>),
    TurnDone(Result<PromptTurnEnded, RuntimeError>),
}

/// Runs prompt turns and forwards ACP events to the session actor, in order.
async fn acp_pump(
    handle: Arc<AcpSessionHandle>,
    mut events: mpsc::UnboundedReceiver<AcpClientEvent>,
    mut prompts: mpsc::UnboundedReceiver<PromptDispatch>,
    session: ActorRef<SessionMsg>,
    generation: u64,
) {
    let forward = |event| {
        session
            .send_message(SessionMsg::Acp { generation, event })
            .is_ok()
    };
    let mut turn: Option<Turn> = None;
    let mut prompts_open = true;
    loop {
        let idle = turn.is_none();
        let step = {
            let turn_done = async {
                match turn.as_mut() {
                    Some(fut) => fut.await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                event = events.recv() => Step::Event(event),
                request = prompts.recv(), if prompts_open && idle => Step::Prompt(request),
                result = turn_done => Step::TurnDone(result),
            }
        };
        match step {
            Step::Event(Some(event)) => {
                if !forward(event) {
                    return;
                }
            }
            Step::Event(None) => return,
            Step::Prompt(Some(dispatch)) => {
                let handle = Arc::clone(&handle);
                turn = Some(Box::pin(async move {
                    handle
                        .prompt_with_attachments(&dispatch.request, &dispatch.attachments)
                        .await
                }));
            }
            Step::Prompt(None) => prompts_open = false,
            Step::TurnDone(result) => {
                turn = None;
                // Updates sent before the prompt response are already queued: deliver them first.
                while let Ok(event) = events.try_recv() {
                    if !forward(event) {
                        return;
                    }
                }
                if session
                    .send_message(SessionMsg::TurnEnded { generation, result })
                    .is_err()
                {
                    return;
                }
            }
        }
    }
}

fn permission_kind(kind: &str) -> PermissionOptionKind {
    match kind {
        "allow_once" => PermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ONCE,
        "allow_always" => PermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ALWAYS,
        "reject_once" => PermissionOptionKind::PERMISSION_OPTION_KIND_REJECT_ONCE,
        "reject_always" => PermissionOptionKind::PERMISSION_OPTION_KIND_REJECT_ALWAYS,
        _ => PermissionOptionKind::PERMISSION_OPTION_KIND_UNSPECIFIED,
    }
}

fn permission_question(tool_call_json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(tool_call_json)
        .ok()
        .and_then(|v| v.get("title").and_then(|t| t.as_str()).map(str::to_owned))
        .map_or_else(
            || "The agent requests permission to run a tool".to_owned(),
            |title| format!("Allow the agent to: {title}?"),
        )
}

/// Whether a relayed ACP `session/update` is a completed `tool_call` / `tool_call_update`.
#[must_use]
pub fn completed_tool_call(update_json: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(update_json) else {
        return false;
    };
    let kind = value
        .get("sessionUpdate")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    matches!(kind, "tool_call" | "tool_call_update")
        && value
            .get("status")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|status| status == "completed")
}

/// True when every path referenced by the ACP tool call resolves inside `working_dir`.
///
/// Reads `locations[].path` and common path-bearing keys under `rawInput`; a tool call with no
/// referenced paths counts as inside.
fn permission_inside_workdir(working_dir: &Path, tool_call_json: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(tool_call_json) else {
        return true;
    };
    let mut paths = Vec::new();
    if let Some(locations) = value.get("locations").and_then(serde_json::Value::as_array) {
        for location in locations {
            if let Some(path) = location.get("path").and_then(serde_json::Value::as_str) {
                paths.push(path.to_owned());
            }
        }
    }
    let collect_raw = |raw: &serde_json::Value, paths: &mut Vec<String>| {
        let Some(object) = raw.as_object() else {
            return;
        };
        for key in [
            "path",
            "file_path",
            "filePath",
            "cwd",
            "directory",
            "notebook_path",
        ] {
            if let Some(path) = object.get(key).and_then(serde_json::Value::as_str) {
                paths.push(path.to_owned());
            }
        }
        for key in ["paths", "files"] {
            if let Some(list) = object.get(key).and_then(serde_json::Value::as_array) {
                for item in list {
                    if let Some(path) = item.as_str() {
                        paths.push(path.to_owned());
                    }
                }
            }
        }
    };
    for key in ["rawInput", "raw_input"] {
        if let Some(raw) = value.get(key) {
            collect_raw(raw, &mut paths);
        }
    }
    paths
        .into_iter()
        .all(|path| permission_path_inside(working_dir, Path::new(&path)))
}

/// Lexically resolves `.`/`..` then checks containment, so `workdir/../etc` is rejected even
/// though the unnormalized path textually starts with `workdir`.
fn permission_path_inside(working_dir: &Path, requested: &Path) -> bool {
    let joined = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        working_dir.join(requested)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                if !normalized.pop() {
                    return false;
                }
            }
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(component);
            }
        }
    }
    normalized.starts_with(working_dir)
}

/// Selects `allow_always` when offered, else `allow_once`.
fn auto_approve_option(prompt: &AcpPermissionPrompt) -> Option<String> {
    auto_approve_choice(&prompt.options)
}

fn auto_approve_choice(options: &[soramux_runtime::acp::AcpPermissionOption]) -> Option<String> {
    options
        .iter()
        .find(|o| o.kind == "allow_always")
        .or_else(|| options.iter().find(|o| o.kind == "allow_once"))
        .map(|o| o.option_id.clone())
}

fn init_json(info: &AcpInitInfo) -> String {
    let parse = |raw: &str| serde_json::from_str::<serde_json::Value>(raw).unwrap_or_default();
    serde_json::json!({
        "protocolVersion": info.protocol_version,
        "agentInfo": {
            "name": info.agent_name,
            "version": info.agent_version,
        },
        "agentCapabilities": {
            "loadSession": info.load_session_supported,
            "sessionCapabilities": { "systemPrompt": info.system_prompt_supported },
        },
        "promptCapabilities": {
            "image": info.prompt_capabilities.image,
            "audio": info.prompt_capabilities.audio,
            "embeddedContext": info.prompt_capabilities.embedded_context,
        },
        "authMethods": parse(&info.auth_methods_json),
        "modes": info.modes_json.as_deref().map(parse),
        "configOptions": info.config_options_json.as_deref().map(parse),
        "resumed": info.resumed,
    })
    .to_string()
}

fn env_non_empty(vars: &mut Vec<EnvVariable>, key: &str, env: &BTreeMap<String, String>) {
    if let Some(value) = env.get(key).filter(|value| !value.is_empty()) {
        vars.push(EnvVariable::new(key, value.clone()));
    }
}

fn integration_tier_slug(tier: soramux_core::integration::IntegrationTier) -> &'static str {
    use soramux_core::integration::IntegrationTier;
    match tier {
        IntegrationTier::Full => "full",
        IntegrationTier::Worker => "worker",
    }
}

fn mcp_surface_slug(surface: McpSurface) -> &'static str {
    soramux_core::integration::mcp_surface_slug(surface)
}

fn update_init_json_config_options(init_json: &mut String, options: &[SessionConfigOption]) {
    let Ok(options_val) = serde_json::to_value(options) else {
        return;
    };
    let mut root = serde_json::from_str::<serde_json::Value>(init_json)
        .ok()
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(map) = root.as_object_mut() {
        map.insert("configOptions".to_owned(), options_val);
        *init_json = root.to_string();
    }
}

fn capabilities_from_config_options(
    options: &[SessionConfigOption],
    active_model_fallback: &str,
) -> Option<CapabilityProbeOutcome> {
    let mut outcome =
        config_options_to_probe_outcome(options, CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE)?;
    if outcome.active_model_id.is_none() && !active_model_fallback.is_empty() {
        outcome.active_model_id = Some(active_model_fallback.to_owned());
    }
    Some(outcome)
}

impl SessionState {
    fn transport(&self) -> AgentTransport {
        self.session
            .transport
            .as_known()
            .unwrap_or(AgentTransport::AGENT_TRANSPORT_UNSPECIFIED)
    }

    fn runtime_kind(&self) -> RuntimeKind {
        self.session
            .runtime_kind
            .as_known()
            .filter(|k| *k != RuntimeKind::RUNTIME_KIND_UNSPECIFIED)
            .unwrap_or(RuntimeKind::RUNTIME_KIND_HOST)
    }

    fn working_dir(&self) -> PathBuf {
        PathBuf::from(&self.session.working_dir)
    }

    /// Updates, persists and publishes the session status.
    async fn set_status(&mut self, status: SessionStatus) {
        let now = now_ms();
        self.session.status = status.into();
        self.session.updated_unix_ms = now;
        self.persist_and_publish(is_terminal_status(status).then_some(now))
            .await;
    }

    async fn persist_and_publish(&mut self, stopped_unix_ms: Option<i64>) {
        let _ = self
            .ctx
            .sqlite
            .hydrate_session_turn_meta(&mut self.session)
            .await;
        if let Err(error) = self
            .ctx
            .sqlite
            .upsert_session(
                &self.session,
                self.failure_reason.as_deref(),
                stopped_unix_ms,
            )
            .await
        {
            tracing::error!(session_id = %self.session.session_id, %error, "failed to persist session");
        }
        self.ctx.publish(self.session.clone().into());
    }

    fn is_terminal_transport(&self) -> bool {
        self.transport() == AgentTransport::AGENT_TRANSPORT_TERMINAL
    }

    fn profile_id_str(&self) -> &str {
        self.profile
            .as_ref()
            .map_or(self.session.profile_id.as_str(), |p| p.profile_id.as_str())
    }

    fn provider(&self) -> AgentProvider {
        self.profile
            .as_ref()
            .and_then(|p| p.provider.as_known())
            .or_else(|| self.session.provider.as_known())
            .unwrap_or(AgentProvider::AGENT_PROVIDER_CUSTOM)
    }

    fn extra_env(&self) -> BTreeMap<String, String> {
        self.profile.as_ref().map_or_default(|profile| {
            profile
                .extra_env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
    }

    fn injected_env(&self, socket_path: String) -> InjectedSessionEnv {
        InjectedSessionEnv {
            socket_path,
            session_token: self.ctx.mint_token(
                &self.session.session_id,
                Some(self.session.project_id.as_str()),
            ),
            session_id: self.session.session_id.clone(),
            cluster_id: self.ctx.cluster.cluster_id.clone(),
        }
    }

    /// `SORAMUX_MANAGED_AGENT=1` is set on every non-Terminal managed session, including
    /// `DISABLED` (ADR 0015 §2.1). It is never a secret and never accompanies a token-less
    /// `DISABLED` session with other `SORAMUX_*` vars.
    fn is_disabled_integration(&self) -> bool {
        self.integration.effective_mode == ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
    }

    /// Sets the marker and squashes non-token `SORAMUX_*` vars for `DISABLED` non-Terminal
    /// sessions; active plans keep the injected socket/token env.
    fn apply_integration_env(&self, env: &mut BTreeMap<String, String>, injected: bool) {
        if self.is_terminal_transport() {
            return;
        }
        env.insert("SORAMUX_MANAGED_AGENT".to_owned(), "1".to_owned());
        if self.is_disabled_integration() {
            // DISABLED: only the non-secret marker survives; no session token is ever minted.
            env.retain(|key, _| !key.starts_with("SORAMUX_") || key == "SORAMUX_MANAGED_AGENT");
        } else if injected {
            env.insert("SORAMUX_OUTPUT".to_owned(), "json".to_owned());
        }
    }

    fn agent_env(&self) -> BTreeMap<String, String> {
        let extra_env = self.extra_env();
        let is_terminal = self.is_terminal_transport();
        let disabled = self.is_disabled_integration();
        let injected =
            (!is_terminal && !disabled).then(|| self.injected_env(self.ctx.endpoint.display()));
        let mut env = build_sanitized_env(
            &AccountEnvSpec {
                provider: self.provider(),
                isolated_config_dir: self
                    .profile
                    .as_ref()
                    .map(|p| Path::new(p.isolated_config_dir.as_str())),
                runner_env: &self.launch_env.runner_env,
                override_env: &self.launch_env.override_env,
                extra_env: &extra_env,
                soramux_env: injected.as_ref(),
                node_bin_dir: self.launch_env.node_bin_dir.as_deref(),
                soramux_bin_dir: (!disabled)
                    .then_some(self.launch_env.soramux_bin_dir.as_deref())
                    .flatten(),
                provider_slug: self.launch_env.provider_slug.as_deref(),
                config_dir_env: self.launch_env.config_dir_env.as_deref(),
                is_macos: cfg!(target_os = "macos"),
            },
            |key| std::env::var(key).ok(),
        );
        if is_terminal {
            // Defense-in-depth (ADR 0010 §5.1, §5.3.4): never expose a session token in a shell.
            env.remove("SORAMUX_SESSION_TOKEN");
        }
        self.apply_integration_env(&mut env, injected.is_some());
        env
    }

    /// Container environment: provider config points at the mounted profile, the soramux
    /// socket is the per-session proxy, `PATH` comes from the image, and nothing else is
    /// inherited from the host besides terminal/locale variables.
    fn container_env(&self, launch: &ContainerLaunch) -> BTreeMap<String, String> {
        let provider = self.provider();
        let extra_env = self.extra_env();
        let is_terminal = self.is_terminal_transport();
        let disabled = self.is_disabled_integration();
        let injected = (!is_terminal && !disabled)
            .then(|| self.injected_env(CONTAINER_AGENT_SOCKET.to_owned()));
        let mut env = build_sanitized_env(
            &AccountEnvSpec {
                provider,
                isolated_config_dir: self
                    .profile
                    .as_ref()
                    .map(|_| Path::new(container_config_dir(provider))),
                runner_env: &self.launch_env.runner_env,
                override_env: &self.launch_env.override_env,
                extra_env: &extra_env,
                soramux_env: injected.as_ref(),
                node_bin_dir: None,
                soramux_bin_dir: None,
                provider_slug: self.launch_env.provider_slug.as_deref(),
                config_dir_env: self.launch_env.config_dir_env.as_deref(),
                is_macos: false,
            },
            |key| {
                CONTAINER_ENV_PASSTHROUGH
                    .contains(&key)
                    .then(|| std::env::var(key).ok())
                    .flatten()
            },
        );
        env.insert("HOME".to_owned(), CONTAINER_HOME.to_owned());
        env.extend(cache_env(&launch.caches));
        if is_terminal {
            env.remove("SORAMUX_SESSION_TOKEN");
        }
        self.apply_integration_env(&mut env, injected.is_some());
        self.prepend_container_soramux_bin_dir(&mut env);
        env
    }

    /// WSL environment: the provider config points at the translated Windows profile, which
    /// the Linux distribution reaches through `/mnt/<drive>`. Soramux IPC is deliberately
    /// absent: a Windows named-pipe proxy is not reachable from Linux without opening a TCP
    /// bridge, which the default zero-port mode forbids.
    fn wsl_env(&self, driver: &WslDriver) -> DaemonResult<BTreeMap<String, String>> {
        let provider = self.provider();
        let extra_env = self.extra_env();
        let is_terminal = self.is_terminal_transport();
        let profile_dir = self
            .profile
            .as_ref()
            .map(|p| driver.container_path(Path::new(&p.isolated_config_dir)))
            .transpose()
            .map_err(|error| DaemonError::precondition(error.to_string()))?;
        let mut env = build_sanitized_env(
            &AccountEnvSpec {
                provider,
                isolated_config_dir: profile_dir.as_deref().map(Path::new),
                runner_env: &self.launch_env.runner_env,
                override_env: &self.launch_env.override_env,
                extra_env: &extra_env,
                soramux_env: None,
                node_bin_dir: None,
                soramux_bin_dir: None,
                provider_slug: self.launch_env.provider_slug.as_deref(),
                config_dir_env: self.launch_env.config_dir_env.as_deref(),
                is_macos: false,
            },
            |key| {
                CONTAINER_ENV_PASSTHROUGH
                    .contains(&key)
                    .then(|| std::env::var(key).ok())
                    .flatten()
            },
        );
        if is_terminal {
            env.remove("SORAMUX_SESSION_TOKEN");
        }
        self.apply_integration_env(&mut env, false);
        Ok(env)
    }

    /// Environment for platform runtimes that mount the profile at the same standard paths.
    fn platform_env(
        &self,
        home: &str,
        socket_path: &str,
        caches: Option<&OciCacheMounts>,
        is_macos: bool,
    ) -> BTreeMap<String, String> {
        let provider = self.provider();
        let extra_env = self.extra_env();
        let is_terminal = self.is_terminal_transport();
        let disabled = self.is_disabled_integration();
        let injected =
            (!is_terminal && !disabled).then(|| self.injected_env(socket_path.to_owned()));
        let mut env = build_sanitized_env(
            &AccountEnvSpec {
                provider,
                isolated_config_dir: self
                    .profile
                    .as_ref()
                    .map(|_| Path::new(container_config_dir(provider))),
                runner_env: &self.launch_env.runner_env,
                override_env: &self.launch_env.override_env,
                extra_env: &extra_env,
                soramux_env: injected.as_ref(),
                node_bin_dir: None,
                soramux_bin_dir: None,
                provider_slug: self.launch_env.provider_slug.as_deref(),
                config_dir_env: self.launch_env.config_dir_env.as_deref(),
                is_macos,
            },
            |key| {
                CONTAINER_ENV_PASSTHROUGH
                    .contains(&key)
                    .then(|| std::env::var(key).ok())
                    .flatten()
            },
        );
        env.insert("HOME".to_owned(), home.to_owned());
        if let Some(caches) = caches {
            env.extend(cache_env(caches));
        }
        if is_terminal {
            env.remove("SORAMUX_SESSION_TOKEN");
        }
        self.apply_integration_env(&mut env, injected.is_some());
        self.prepend_container_soramux_bin_dir(&mut env);
        env
    }

    /// Prepends the parent directory of `SORAMUX_OCI_MCP_COMMAND` to the container `PATH` when
    /// the plan uses the CLI and the directory is not already present (ADR 0015 §5.3).
    fn prepend_container_soramux_bin_dir(&self, env: &mut BTreeMap<String, String>) {
        if !self.integration.uses_cli {
            return;
        }
        let Some(command) = self.ctx.oci.mcp_command.as_deref() else {
            return;
        };
        let Some(parent) = Path::new(command).parent() else {
            return;
        };
        let dir = parent.to_string_lossy().into_owned();
        let separator = if cfg!(windows) { ';' } else { ':' };
        match env.get_mut("PATH") {
            Some(path) => {
                let already = std::env::split_paths(path).any(|entry| entry == parent);
                if !already {
                    *path = format!("{dir}{separator}{path}");
                }
            }
            None => {
                env.insert("PATH".to_owned(), dir);
            }
        }
    }

    /// `soramux mcp` as an ACP stdio MCP server carrying the scoped session env.
    fn mcp_servers(&self, env: &BTreeMap<String, String>) -> Vec<McpServer> {
        if !self.integration.uses_mcp {
            return Vec::new();
        }
        let command = match &self.launch {
            None => self.ctx.tunables.mcp_command.clone(),
            // WSL has no reachable per-session socket without a TCP bridge; do not inject a
            // Windows `soramux.exe` path that the Linux distribution cannot execute.
            Some(PlatformLaunch::Wsl(_)) => None,
            Some(PlatformLaunch::Oci(_) | PlatformLaunch::AppleContainer(_)) => {
                self.ctx.oci.mcp_command.as_ref().map(PathBuf::from)
            }
        };
        let Some(command) = command else {
            return Vec::new();
        };
        let mut vars: Vec<EnvVariable> = [
            "SORAMUX_SOCKET",
            "SORAMUX_SESSION_TOKEN",
            "SORAMUX_SESSION_ID",
            "SORAMUX_CLUSTER_ID",
        ]
        .into_iter()
        .filter_map(|k| {
            env.get(k)
                .filter(|v| !v.is_empty())
                .map(|v| EnvVariable::new(k, v.clone()))
        })
        .collect();
        env_non_empty(&mut vars, "SORAMUX_MANAGED_AGENT", env);
        env_non_empty(&mut vars, "SORAMUX_OUTPUT", env);
        let tier = integration_tier_slug(self.integration.tier);
        vars.push(EnvVariable::new("SORAMUX_MCP_TIER", tier));
        vars.push(EnvVariable::new(
            "SORAMUX_MCP_SURFACE",
            mcp_surface_slug(self.integration.mcp_surface),
        ));
        vars.push(EnvVariable::new(
            "SORAMUX_CALLER_DEPTH",
            self.caller_depth.to_string(),
        ));
        if env
            .get("SORAMUX_MCP_BLOCK_TIMEOUT_SECS")
            .is_some_and(|value| !value.is_empty())
        {
            vars.push(EnvVariable::new(
                "SORAMUX_MCP_BLOCK_TIMEOUT_SECS",
                env.get("SORAMUX_MCP_BLOCK_TIMEOUT_SECS")
                    .cloned()
                    .unwrap_or_default(),
            ));
        }
        vec![McpServer::Stdio(
            McpServerStdio::new("soramux", command)
                .args(vec!["mcp".to_owned()])
                .env(vars),
        )]
    }

    /// Builds the spawn argv for the current channel start. For direct `ClaudeStreamJson`
    /// launches, appends `--input-format`/`--output-format`, `--mcp-config`, `--resume` /
    /// `--session-id`, `--permission-mode`, `--model`, `--effort`, and `--append-system-prompt`
    /// without mutating `self.argv` (so restarts and account switches rebuild cleanly).
    fn prepare_launch_argv(
        &mut self,
        env: &BTreeMap<String, String>,
        resume: Option<&str>,
    ) -> Vec<String> {
        if self.acp_flavor != AcpTransportFlavor::ClaudeStreamJson {
            self.pending_claude_session_id = None;
            return self.argv.clone();
        }
        let new_session_id = if resume.is_some_and(|s| !s.is_empty()) {
            None
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            self.pending_claude_session_id = Some(id.clone());
            Some(id)
        };
        let model = if !self.session.model_id.is_empty() {
            Some(self.session.model_id.clone())
        } else if !self.model_id.is_empty() {
            Some(self.model_id.clone())
        } else {
            None
        };
        let effort = if !self.session.reasoning_effort.is_empty() {
            Some(self.session.reasoning_effort.clone())
        } else if !self.reasoning_effort.is_empty() {
            Some(self.reasoning_effort.clone())
        } else {
            None
        };
        let mode_id = if self.mode_id.is_empty() {
            None
        } else {
            Some(self.mode_id.clone())
        };
        let append_system_prompt = self
            .integration
            .uses_primer
            .then(|| {
                self.primer_prompt
                    .clone()
                    .or_else(|| self.render_mode_prompt())
            })
            .flatten();
        let opts = soramux_runtime::direct::claude::ClaudeLaunchOptions {
            resume_session_id: resume.map(str::to_owned),
            new_session_id,
            model,
            effort,
            mode_id,
            append_system_prompt,
            mcp_servers: self.mcp_servers(env),
        };
        soramux_runtime::direct::claude::build_launch_args(&self.argv, &opts)
    }

    /// Spawns the agent and opens its channel. `resume` is a stored ACP session id.
    async fn start_channel(
        &mut self,
        myself: &ActorRef<SessionMsg>,
        resume: Option<String>,
    ) -> DaemonResult<()> {
        if let Some(profile) = &self.profile {
            crate::actors::account::ensure_profile_enabled(profile)?;
        }
        if let Some(launch) = self.launch.clone() {
            return match launch {
                PlatformLaunch::Oci(container) => {
                    self.start_container_channel(myself, &container, resume)
                        .await
                }
                PlatformLaunch::AppleContainer(apple) => {
                    self.start_apple_channel(myself, &apple, resume).await
                }
                PlatformLaunch::Wsl(wsl) => self.start_wsl_channel(myself, &wsl, resume).await,
            };
        }
        let env = self.agent_env();
        let argv = self.prepare_launch_argv(&env, resume.as_deref());
        let transport = self.transport();
        let spec = SpawnSpec {
            argv,
            cwd: self.working_dir(),
            env: env.clone(),
            transport,
            pty_size: DEFAULT_PTY_SIZE,
        };
        let process = self.ctx.driver.spawn_agent(spec).await?;
        self.generation += 1;
        match process {
            HostProcess::Acp(mut piped) => {
                let (Some(stdin), Some(stdout)) = (piped.stdin.take(), piped.stdout.take()) else {
                    self.teardown_process(AgentProcess::Host(HostProcess::Acp(piped)))
                        .await;
                    return Err(DaemonError::Internal("agent stdio is not piped".to_owned()));
                };
                let stderr = piped.stderr.take();
                self.start_acp(
                    myself,
                    AcpStart {
                        stdin,
                        stdout,
                        stderr,
                        process: AgentProcess::Host(HostProcess::Acp(piped)),
                        env,
                        resume,
                        container: None,
                    },
                )
                .await
            }
            HostProcess::Pty(pty) => self.start_pty(myself, pty).await,
            HostProcess::Helper(p) => {
                self.teardown_process(AgentProcess::Host(HostProcess::Helper(p)))
                    .await;
                Err(DaemonError::Internal(
                    "driver returned a helper process for an agent".to_owned(),
                ))
            }
        }
    }

    /// Starts the agent in a fresh session container behind a fresh per-session proxy
    /// (both are released on any failure).
    async fn start_container_channel(
        &mut self,
        myself: &ActorRef<SessionMsg>,
        launch: &ContainerLaunch,
        resume: Option<String>,
    ) -> DaemonResult<()> {
        self.release_runtime().await;
        let proxy = AgentProxy::spawn(&self.ctx, &self.session.session_id).await?;
        let proxy_socket = proxy.path().to_path_buf();
        self.proxy = Some(proxy);
        let result = self
            .spawn_in_container(myself, launch, proxy_socket, resume)
            .await;
        if result.is_err() {
            self.release_runtime().await;
        }
        result
    }

    async fn spawn_in_container(
        &mut self,
        myself: &ActorRef<SessionMsg>,
        launch: &ContainerLaunch,
        proxy_socket: PathBuf,
        resume: Option<String>,
    ) -> DaemonResult<()> {
        let profile_dir = if let Some(profile) = &self.profile {
            let dir = PathBuf::from(&profile.isolated_config_dir);
            tokio::fs::create_dir_all(&dir)
                .await
                .map_err(|e| DaemonError::Internal(format!("create profile dir: {e}")))?;
            Some(dir)
        } else {
            None
        };
        let mounts = build_container_mounts(&OciMountSpec {
            provider: self.provider(),
            worktree_path: self.working_dir(),
            common_git_dir: launch.common_git_dir.clone(),
            profile_dir,
            proxy_socket,
            caches: launch.caches.clone(),
            admin_socket: match &self.ctx.endpoint {
                LocalEndpoint::Unix(path) => Some(path.clone()),
                LocalEndpoint::NamedPipe(_) => None,
            },
            host_home: directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()),
        })?;
        let mut spec = OciContainerSpec::new(
            launch.image.clone(),
            format!(
                "soramux-{}-{}",
                self.session.session_id,
                self.generation + 1
            ),
            mounts,
        );
        spec.labels
            .insert(LABEL_SESSION_ID.to_owned(), self.session.session_id.clone());
        spec.network_mode.clone_from(&self.ctx.oci.network_mode);
        let driver = OciDriver::new(launch.engine.clone(), spec);
        let env = self.container_env(launch);
        let argv = self.prepare_launch_argv(&env, resume.as_deref());
        let process = driver
            .spawn_agent(SpawnSpec {
                argv,
                cwd: self.working_dir(),
                env: env.clone(),
                transport: self.transport(),
                pty_size: DEFAULT_PTY_SIZE,
            })
            .await;
        // Even a failed spawn may have created the container: keep the driver for cleanup.
        self.oci = Some(driver.clone());
        let process = process?;
        self.generation += 1;
        self.session.container_id = driver.container().map_or_default(|c| c.id().to_owned());
        tracing::info!(
            session_id = %self.session.session_id,
            engine = driver.engine().kind().as_str(),
            container = %self.session.container_id,
            "agent container started"
        );
        match process {
            OciProcess::Acp(mut piped) => {
                let (Some(stdin), Some(stdout)) = (piped.stdin.take(), piped.stdout.take()) else {
                    return Err(DaemonError::Internal(
                        "container stdio is not attached".to_owned(),
                    ));
                };
                let stderr = piped.stderr.take();
                self.start_acp(
                    myself,
                    AcpStart {
                        stdin,
                        stdout,
                        stderr,
                        process: AgentProcess::Oci(OciProcess::Acp(piped)),
                        env,
                        resume,
                        container: Some(ContainerAcp {
                            agent_root: PathBuf::from(CONTAINER_WORKSPACE),
                            helper_exec: driver.exec_target().map(HelperExecTarget::Oci),
                        }),
                    },
                )
                .await
            }
            OciProcess::Pty(pty) => self.start_pty(myself, pty).await,
            OciProcess::Helper(_) => Err(DaemonError::Internal(
                "driver returned a helper process for an agent".to_owned(),
            )),
        }
    }

    /// Starts the agent in a fresh Apple Container microVM behind a fresh per-session proxy.
    async fn start_apple_channel(
        &mut self,
        myself: &ActorRef<SessionMsg>,
        launch: &AppleContainerLaunch,
        resume: Option<String>,
    ) -> DaemonResult<()> {
        self.release_runtime().await;
        let proxy = AgentProxy::spawn(&self.ctx, &self.session.session_id).await?;
        let proxy_socket = proxy.path().to_path_buf();
        self.proxy = Some(proxy);
        let result = self
            .spawn_in_apple_container(myself, launch, proxy_socket, resume)
            .await;
        if result.is_err() {
            self.release_runtime().await;
        }
        result
    }

    async fn spawn_in_apple_container(
        &mut self,
        myself: &ActorRef<SessionMsg>,
        launch: &AppleContainerLaunch,
        proxy_socket: PathBuf,
        resume: Option<String>,
    ) -> DaemonResult<()> {
        let profile_dir = if let Some(profile) = &self.profile {
            let dir = PathBuf::from(&profile.isolated_config_dir);
            tokio::fs::create_dir_all(&dir)
                .await
                .map_err(|e| DaemonError::Internal(format!("create profile dir: {e}")))?;
            Some(dir)
        } else {
            None
        };
        let driver = AppleContainerDriver::from_mount_spec(AppleContainerSpec {
            image: launch.image.clone(),
            name: format!(
                "soramux-{}-{}",
                self.session.session_id,
                self.generation + 1
            ),
            mount_spec: OciMountSpec {
                provider: self.provider(),
                worktree_path: self.working_dir(),
                common_git_dir: launch.common_git_dir.clone(),
                profile_dir,
                proxy_socket,
                caches: OciCacheMounts::default(),
                admin_socket: match &self.ctx.endpoint {
                    LocalEndpoint::Unix(path) => Some(path.clone()),
                    LocalEndpoint::NamedPipe(_) => None,
                },
                host_home: directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()),
            },
        })?;
        let env = self.platform_env(
            APPLE_CONTAINER_HOME,
            APPLE_CONTAINER_AGENT_SOCKET,
            None,
            false,
        );
        let argv = self.prepare_launch_argv(&env, resume.as_deref());
        let process = driver
            .spawn_agent(SpawnSpec {
                argv,
                cwd: self.working_dir(),
                env: env.clone(),
                transport: self.transport(),
                pty_size: DEFAULT_PTY_SIZE,
            })
            .await;
        self.apple = Some(driver.clone());
        let process = process?;
        self.generation += 1;
        driver
            .container()
            .name()
            .clone_into(&mut self.session.container_id);
        match process {
            AppleContainerProcess::Acp(mut piped) => {
                let (Some(stdin), Some(stdout)) = (piped.stdin.take(), piped.stdout.take()) else {
                    return Err(DaemonError::Internal(
                        "Apple container stdio is not attached".to_owned(),
                    ));
                };
                let stderr = piped.stderr.take();
                self.start_acp(
                    myself,
                    AcpStart {
                        stdin,
                        stdout,
                        stderr,
                        process: AgentProcess::Apple(AppleContainerProcess::Acp(piped)),
                        env,
                        resume,
                        container: Some(ContainerAcp {
                            agent_root: PathBuf::from(APPLE_CONTAINER_WORKSPACE),
                            helper_exec: Some(HelperExecTarget::Apple(driver.clone())),
                        }),
                    },
                )
                .await
            }
            AppleContainerProcess::Pty(pty) => self.start_pty(myself, pty).await,
            AppleContainerProcess::Helper(_) => Err(DaemonError::Internal(
                "driver returned a helper process for an agent".to_owned(),
            )),
        }
    }

    /// Starts the agent in the WSL2 distro behind a fresh per-session proxy.
    async fn start_wsl_channel(
        &mut self,
        myself: &ActorRef<SessionMsg>,
        launch: &WslLaunch,
        resume: Option<String>,
    ) -> DaemonResult<()> {
        self.release_runtime().await;
        let driver = WslDriver::new(launch.config.clone(), self.working_dir())
            .map_err(|error| DaemonError::precondition(error.to_string()))?;
        let env = self.wsl_env(&driver)?;
        let argv = self.prepare_launch_argv(&env, resume.as_deref());
        let process = driver
            .spawn_agent(SpawnSpec {
                argv,
                cwd: self.working_dir(),
                env: env.clone(),
                transport: self.transport(),
                pty_size: DEFAULT_PTY_SIZE,
            })
            .await;
        self.wsl = Some(driver.clone());
        let process = process.map_err(DaemonError::from)?;
        self.generation += 1;
        match process {
            WslProcess::Acp(mut piped) => {
                let (Some(stdin), Some(stdout)) = (piped.stdin.take(), piped.stdout.take()) else {
                    return Err(DaemonError::Internal(
                        "WSL agent stdio is not piped".to_owned(),
                    ));
                };
                let stderr = piped.stderr.take();
                self.start_acp(
                    myself,
                    AcpStart {
                        stdin,
                        stdout,
                        stderr,
                        process: AgentProcess::Wsl(WslProcess::Acp(piped)),
                        env,
                        resume,
                        container: Some(ContainerAcp {
                            agent_root: PathBuf::from(driver.wsl_cwd()),
                            helper_exec: Some(HelperExecTarget::Wsl(driver.clone())),
                        }),
                    },
                )
                .await
            }
            WslProcess::Pty(pty) => self.start_pty(myself, pty).await,
            WslProcess::Helper(_) => Err(DaemonError::Internal(
                "driver returned a helper process for an agent".to_owned(),
            )),
        }
    }

    async fn start_pty(
        &mut self,
        myself: &ActorRef<SessionMsg>,
        pty: PtyHandle,
    ) -> DaemonResult<()> {
        let kind = if self.transport() == AgentTransport::AGENT_TRANSPORT_TERMINAL {
            PtyKind::PTY_KIND_TERMINAL
        } else {
            PtyKind::PTY_KIND_AGENT
        };
        let (io, _join) = Actor::spawn_linked(
            None,
            PtyIoActor,
            PtyIoArgs {
                ctx: Arc::clone(&self.ctx),
                session_id: self.session.session_id.clone(),
                kind,
                pty,
                owner: PtyOwner::Session(myself.clone()),
            },
            myself.get_cell(),
        )
        .await
        .map_err(|e| DaemonError::Internal(format!("spawn PtyIoActor: {e}")))?;
        self.channel = Channel::Pty { io };
        self.set_status(SessionStatus::SESSION_STATUS_RUNNING).await;
        Ok(())
    }

    /// Opens the ACP channel over a freshly spawned agent (`initialize` → `session/new|load`).
    ///
    /// # Errors
    /// Returns an error when the agent process cannot be spawned, the ACP handshake fails
    /// (auth required or timed out), or the initial model/mode override cannot be applied.
    async fn start_acp<W, R, E>(
        &mut self,
        myself: &ActorRef<SessionMsg>,
        start: AcpStart<W, R, E>,
    ) -> DaemonResult<()>
    where
        W: AsyncWrite + Send + Unpin + 'static,
        R: AsyncRead + Send + Unpin + 'static,
        E: AsyncRead + Send + Unpin + 'static,
    {
        let AcpStart {
            stdin,
            stdout,
            stderr,
            process,
            env,
            resume,
            container,
        } = start;
        if let Some(stderr) = stderr {
            drop(forward_stderr(stderr, self.session.session_id.clone()));
        }
        let mut config = AcpSessionConfig::new(
            self.session.session_id.clone(),
            self.working_dir(),
            env.clone(),
        );
        config.first_index = self.next_index;
        config.resume_acp_session_id = resume;
        config.flavor = self.acp_flavor;
        config.preferred_session_id = self.pending_claude_session_id.take();
        config.mcp_servers = self.mcp_servers(&env);
        // Native ACP `SystemPrompt` (ADR 0015 §6.3): only when the plan uses a primer. The
        // runtime attaches it only when the agent advertises support and this is not a probe.
        config.system_prompt = self
            .integration
            .uses_primer
            .then(|| {
                self.primer_prompt
                    .clone()
                    .or_else(|| self.render_mode_prompt())
            })
            .flatten();
        if let Some(container) = container {
            config.agent_root = Some(container.agent_root);
            config.helper_exec = container.helper_exec;
        }
        env!("CARGO_PKG_VERSION").clone_into(&mut config.client_version);
        let connected = tokio::time::timeout(
            self.ctx.tunables.agent_start_timeout,
            AcpSessionHandle::connect(stdin, stdout, config),
        )
        .await;
        let (handle, info, events) = match connected {
            Ok(Ok(connected)) => connected,
            Ok(Err(error)) => {
                self.teardown_process(process).await;
                return Err(match error {
                    RuntimeError::AcpAuthRequired(msg) => DaemonError::precondition(format!(
                        "the agent requires a login for profile `{}` ({msg}); authenticate in that profile's config dir first",
                        self.profile_id_str()
                    )),
                    other => other.into(),
                });
            }
            Err(_) => {
                self.teardown_process(process).await;
                return Err(DaemonError::unavailable(format!(
                    "ACP handshake did not complete within {:?}",
                    self.ctx.tunables.agent_start_timeout
                )));
            }
        };
        self.session.acp_session_id.clone_from(&info.acp_session_id);
        self.session.current_mode_id = info.current_mode_id.clone().unwrap_or_default();
        self.session.acp_init_json = init_json(&info);
        self.reconcile_primer_delivery(&info).await;
        if !self.initial_attachment_ids.is_empty() || !self.initial_resource_paths.is_empty() {
            self.ensure_attachment_exclude().await;
        }
        // Only a fresh `session/new` response before soramux applies any initial model override
        // represents the agent's baseline `default_model_id` (spec §3.1).
        self.apply_config_options(info.config_options, !info.resumed);
        let handle = Arc::new(handle);
        let (prompts, prompt_rx) = mpsc::unbounded_channel();
        let pump = tokio::spawn(acp_pump(
            Arc::clone(&handle),
            events,
            prompt_rx,
            myself.clone(),
            self.generation,
        ));
        self.channel = Channel::Acp {
            handle: Arc::clone(&handle),
            prompts,
            process: Some(process),
            _pump: pump,
        };
        if !self.mode_id.is_empty() && self.mode_id != self.session.current_mode_id {
            handle.set_mode(&self.mode_id).await?;
            self.session.current_mode_id.clone_from(&self.mode_id);
        }
        self.apply_initial_model_effort(&handle).await?;
        self.set_status(SessionStatus::SESSION_STATUS_IDLE).await;
        Ok(())
    }

    /// Applies initial `model_id` then `reasoning_effort` over ACP `session/set_config_option`.
    /// Model is applied first because changing the model can alter available thought levels.
    async fn apply_initial_model_effort(&mut self, handle: &AcpSessionHandle) -> DaemonResult<()> {
        if !self.model_id.is_empty() {
            if let Some(opt) = find_model_config_option(&self.config_options) {
                let config_id = opt.id.0.to_string();
                if self.session.model_id != self.model_id {
                    let updated = handle.set_config_option(&config_id, &self.model_id).await?;
                    self.apply_config_options(updated, false);
                }
            } else {
                tracing::warn!(
                    session_id = %self.session.session_id,
                    requested_model = %self.model_id,
                    "ACP agent does not advertise a model config option; ignoring model_id"
                );
            }
        }
        if !self.reasoning_effort.is_empty() {
            if let Some(opt) = find_effort_config_option(&self.config_options) {
                let config_id = opt.id.0.to_string();
                if self.session.reasoning_effort != self.reasoning_effort {
                    let updated = handle
                        .set_config_option(&config_id, &self.reasoning_effort)
                        .await?;
                    self.apply_config_options(updated, false);
                }
            } else {
                tracing::warn!(
                    session_id = %self.session.session_id,
                    requested_effort = %self.reasoning_effort,
                    "ACP agent does not advertise a thought_level config option; ignoring reasoning_effort"
                );
            }
        }
        Ok(())
    }

    /// Syncs `config_options`, `Session.model_id`, `Session.reasoning_effort`, and the
    /// `"configOptions"` entry inside `Session.acp_init_json`, and reports live ACP capabilities
    /// to `CapabilityRegistryActor`.
    fn apply_config_options(&mut self, options: Vec<SessionConfigOption>, initial_handshake: bool) {
        let (model, effort) = extract_model_and_effort(&options);
        if let Some(model) = model {
            self.session.model_id = model;
        }
        if let Some(effort) = effort {
            self.session.reasoning_effort = effort;
        }
        if !options.is_empty() {
            update_init_json_config_options(&mut self.session.acp_init_json, &options);
            if let Some(outcome) =
                capabilities_from_config_options(&options, &self.session.model_id)
                && let Ok(registry) = self.ctx.capabilities()
            {
                let _ = registry.send_message(CapabilityRegistryMsg::RecordLiveCapabilities {
                    profile_id: self.profile_id_str().to_owned(),
                    provider: self.provider(),
                    provider_id: self.session.provider_id.clone(),
                    runtime_kind: self.runtime_kind(),
                    is_scratch: self.project.is_none(),
                    initial_handshake,
                    outcome,
                });
            }
        }
        self.config_options = options;
    }

    async fn teardown_process(&self, process: AgentProcess) {
        let result = match process {
            AgentProcess::Host(process) => self.ctx.driver.teardown(process).await,
            AgentProcess::Oci(process) => match &self.oci {
                Some(driver) => driver.teardown(process).await,
                None => Ok(()),
            },
            AgentProcess::Apple(process) => match &self.apple {
                Some(driver) => driver.teardown(process).await,
                None => Ok(()),
            },
            AgentProcess::Wsl(process) => match &self.wsl {
                Some(driver) => driver.teardown(process).await,
                None => Ok(()),
            },
        };
        if let Err(error) = result {
            tracing::warn!(session_id = %self.session.session_id, %error, "agent teardown failed");
        }
    }

    /// Removes the session container (idempotent) and the per-session proxy socket.
    async fn release_runtime(&mut self) {
        if let Some(driver) = self.oci.take()
            && let Some(container) = driver.container()
            && let Err(error) = container.remove().await
        {
            tracing::warn!(session_id = %self.session.session_id, container = container.id(), %error, "container removal failed");
        }
        if let Some(driver) = self.apple.take()
            && let Err(error) = driver.container().remove().await
        {
            tracing::warn!(
                session_id = %self.session.session_id,
                container = driver.container().name(),
                %error,
                "Apple container removal failed"
            );
        }
        self.wsl = None;
        self.session.container_id.clear();
        if let Some(proxy) = self.proxy.take() {
            proxy.shutdown().await;
        }
    }

    /// Kills the agent process immediately, before the ACP connection is closed.
    async fn kill_agent(&mut self) {
        if let Channel::Acp { process, .. } = &mut self.channel
            && let Some(process) = process.take()
        {
            self.teardown_process(process).await;
        }
    }

    /// Closes the channel and kills the agent. Pending permission asks are cancelled.
    async fn teardown_channel(&mut self) {
        self.generation += 1;
        self.turn_in_flight = false;
        self.cancel_pending("session stopped");
        match std::mem::replace(&mut self.channel, Channel::None) {
            Channel::None => {}
            Channel::Acp {
                handle,
                prompts,
                process,
                ..
            } => {
                drop(prompts);
                handle.shutdown().await;
                if let Some(process) = process {
                    self.teardown_process(process).await;
                }
            }
            Channel::Pty { io } => {
                if let Err(error) =
                    call_infallible(&io, |r| PtyIoMsg::Kill { reply: r }, Some(PTY_KILL_TIMEOUT))
                        .await
                {
                    tracing::warn!(session_id = %self.session.session_id, %error, "PTY kill failed");
                }
                io.stop(None);
            }
        }
        self.release_runtime().await;
    }

    /// Drops pending permission prompts (the agent receives `cancelled`) and records the asks
    /// as cancelled.
    fn cancel_pending(&mut self, why: &str) {
        if self.pending.is_empty() {
            return;
        }
        let coordination = self.ctx.coordination().ok();
        for (ask_id, prompt) in self.pending.drain() {
            if let Err(error) = prompt.resolve(AcpPermissionDecision::Cancelled) {
                tracing::debug!(%ask_id, %error, "permission prompt already gone");
            }
            if let Some(coordination) = &coordination {
                let _ = coordination.send_message(CoordinationMsg::MarkResolved {
                    ask_id,
                    cancelled: true,
                    resolved_by: format!("soramuxd ({why})"),
                });
            }
        }
    }

    async fn fail(&mut self, reason: String) {
        tracing::warn!(session_id = %self.session.session_id, %reason, "session failed");
        self.stopping = true;
        self.failure_reason = Some(reason);
        self.teardown_channel().await;
        self.set_status(SessionStatus::SESSION_STATUS_FAILED).await;
        self.notify_child_stopped(true);
    }

    /// Tells `CoordinationActor` that this (child) session reached a terminal state.
    fn notify_child_stopped(&self, failed: bool) {
        if self.session.parent_session_id.is_empty() {
            return;
        }
        let Ok(coordination) = self.ctx.coordination() else {
            return;
        };
        let _ = coordination.send_message(CoordinationMsg::ChildSessionStopped {
            child_session_id: self.session.session_id.clone(),
            failed,
            reason: self.failure_reason.clone().unwrap_or_default(),
        });
    }

    /// The user's initial task text. The mode-aware primer is not part of this text;
    /// [`Self::first_turn_text`] adds it according to the §6.3 truth table.
    fn initial_text(&self) -> Option<String> {
        let task = self.initial_prompt.trim();
        (!task.is_empty()).then(|| task.to_owned())
    }

    /// Whether this user turn must carry the first-turn primer (ADR 0015 §6.3).
    fn primer_on_first_turn(&self) -> bool {
        if !self.integration.uses_primer || self.primer_delivered || self.primer_native {
            return false;
        }
        match self.integration.effective_mode {
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI => true,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
            | ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP
            | ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI => {
                self.inject_orchestrator_prompt
                    || !matches!(
                        self.integration.requested_mode,
                        ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED
                    )
            }
            _ => false,
        }
    }

    /// Renders the mode-aware primer when the effective plan uses one (ADR 0015 §6.2).
    fn render_mode_prompt(&self) -> Option<String> {
        let task = self.initial_prompt.trim();
        let project_name = self.project.as_ref().map_or("(none)", |p| p.name.as_str());
        let repo_root = self
            .project
            .as_ref()
            .map_or(self.session.working_dir.as_str(), |p| p.repo_root.as_str());
        let parent = Some(self.session.parent_session_id.as_str()).filter(|id| !id.is_empty());
        render_mode_aware_prompt(&PromptRenderSpec {
            ctx: OrchestratorPromptContext {
                session_id: &self.session.session_id,
                cluster_id: &self.ctx.cluster.cluster_id,
                project_name,
                repo_root,
                worktree_path: &self.session.working_dir,
                git_branch: &self.session.git_branch,
                parent_session_id: parent,
                task_prompt: if task.is_empty() {
                    "(await instructions)"
                } else {
                    task
                },
            },
            mode: self.integration.effective_mode,
            mcp_surface: self.integration.mcp_surface,
            tier: if self.session.parent_session_id.is_empty() {
                PromptTier::Full
            } else {
                PromptTier::Worker
            },
            caller_depth: self.caller_depth,
            supports_reactive_wakeup: self.transport() == AgentTransport::AGENT_TRANSPORT_ACP,
        })
    }

    /// Applies the §6.3 truth table for a user turn's text.
    ///
    /// When the primer is delivered as a native ACP `SystemPrompt` or has already been
    /// delivered, the text is unchanged. Otherwise the compact primer is prefixed exactly
    /// once. The caller must call [`Self::mark_primer_delivered`] only after the turn was
    /// actually dispatched.
    fn first_turn_text(&self, text: String) -> (String, bool) {
        if self.is_terminal_transport() || !self.primer_on_first_turn() {
            return (text, false);
        }
        let Some(prompt) = self
            .primer_prompt
            .clone()
            .or_else(|| self.render_mode_prompt())
        else {
            return (text, false);
        };
        let prompt = format!("<soramux_context version=\"1\">\n{prompt}\n</soramux_context>");
        if text.trim().is_empty() {
            (prompt, true)
        } else {
            (format!("{prompt}\n\n{text}"), true)
        }
    }

    /// Marks the first-turn primer as delivered and persists the flag. Called only after the
    /// turn carrying the primer was accepted by the agent channel.
    fn mark_primer_delivered(&mut self) {
        if self.primer_delivered || !self.integration.uses_primer || self.primer_native {
            return;
        }
        self.primer_delivered = true;
        let session_id = self.session.session_id.clone();
        let ctx = Arc::clone(&self.ctx);
        tokio::spawn(async move {
            if let Err(error) = ctx.sqlite.set_primer_delivered(&session_id, true).await {
                tracing::warn!(%session_id, %error, "failed to persist primer_delivered");
            }
        });
    }

    /// Reconciles `primer_delivered` with the ACP handshake (ADR 0015 §6.3 / §6.4).
    ///
    /// A native `SystemPrompt` counts as delivery. Otherwise a resumed session keeps the
    /// persisted flag; a fresh (`resumed == false`) session resets it so the next user turn
    /// re-establishes context.
    async fn reconcile_primer_delivery(&mut self, info: &AcpInitInfo) {
        if info.system_prompt_applied {
            self.primer_native = true;
            self.primer_delivered = true;
            if let Err(error) = self
                .ctx
                .sqlite
                .set_primer_delivered(&self.session.session_id, true)
                .await
            {
                tracing::warn!(session_id = %self.session.session_id, %error, "failed to persist primer_delivered");
            }
            return;
        }
        if !self.integration.uses_primer {
            return;
        }
        self.primer_native = false;
        if info.resumed {
            // A resumed ACP session may already have received the primer.
            self.primer_delivered = self
                .ctx
                .sqlite
                .get_primer_delivered(&self.session.session_id)
                .await
                .unwrap_or(false);
            return;
        }
        // `resumed == false` means a fresh ACP session: any persisted delivery belongs to the
        // replaced session, so the next prompt must re-establish context.
        if let Err(error) = self
            .ctx
            .sqlite
            .set_primer_delivered(&self.session.session_id, false)
            .await
        {
            tracing::warn!(session_id = %self.session.session_id, %error, "failed to reset primer_delivered");
        }
        self.primer_delivered = false;
    }

    /// True when the agent runs in an OCI / Apple Container / WSL sandbox.
    fn is_container_runtime(&self) -> bool {
        self.launch.is_some()
    }

    /// Copies attachment payloads into `<working_dir>/.soramux-attachments/` and returns the
    /// agent-visible absolute path for each storage-relative payload.
    async fn stage_container_attachments(
        &self,
        records: &[AttachmentRecord],
    ) -> DaemonResult<Vec<PathBuf>> {
        let staging_dir = self
            .working_dir()
            .join(soramux_core::worktree::ATTACHMENTS_DIR);
        tokio::fs::create_dir_all(&staging_dir)
            .await
            .map_err(|error| {
                DaemonError::Internal(format!("create attachment staging dir: {error}"))
            })?;
        let mut paths = Vec::with_capacity(records.len());
        for record in records {
            let source = attachments_root(&self.ctx.data_dir).join(&record.storage_rel_path);
            let destination = staging_dir.join(&record.storage_rel_path);
            tokio::fs::copy(&source, &destination)
                .await
                .map_err(|error| {
                    DaemonError::Internal(format!(
                        "copy attachment `{}` into the session worktree: {error}",
                        record.attachment_id
                    ))
                })?;
            let agent_root = match &self.launch {
                Some(PlatformLaunch::Oci(_)) => Some(PathBuf::from(CONTAINER_WORKSPACE)),
                Some(PlatformLaunch::AppleContainer(_)) => {
                    Some(PathBuf::from(APPLE_CONTAINER_WORKSPACE))
                }
                Some(PlatformLaunch::Wsl(_)) => {
                    self.wsl.as_ref().map(WslDriver::wsl_cwd).map(PathBuf::from)
                }
                None => None,
            }
            .ok_or_else(|| {
                DaemonError::Internal("container runtime path is not available".to_owned())
            })?;
            paths.push(
                agent_root
                    .join(soramux_core::worktree::ATTACHMENTS_DIR)
                    .join(&record.storage_rel_path),
            );
        }
        Ok(paths)
    }

    async fn resolve_attachments(
        &self,
        attachment_ids: &[String],
    ) -> DaemonResult<Vec<ResolvedAttachment>> {
        if attachment_ids.is_empty() {
            return Ok(Vec::new());
        }
        let records = self.ctx.sqlite.get_attachments(attachment_ids).await?;
        if let Some(missing) = attachment_ids
            .iter()
            .find(|id| !records.iter().any(|record| record.attachment_id == **id))
        {
            return Err(DaemonError::not_found(format!(
                "attachment `{missing}` not found"
            )));
        }
        let container_paths = if self.is_container_runtime() {
            Some(self.stage_container_attachments(&records).await?)
        } else {
            None
        };
        Ok(records
            .into_iter()
            .enumerate()
            .map(|(index, record)| {
                let host_path = attachments_root(&self.ctx.data_dir).join(&record.storage_rel_path);
                let agent_path = match &container_paths {
                    Some(paths) => paths
                        .get(index)
                        .cloned()
                        .unwrap_or_else(|| host_path.clone()),
                    None => host_path.clone(),
                };
                ResolvedAttachment {
                    attachment_id: record.attachment_id,
                    name: record.name,
                    mime_type: record.mime_type,
                    size_bytes: record.size_bytes,
                    is_image: record.is_image,
                    host_path,
                    agent_path,
                }
            })
            .collect())
    }

    /// Adds `.soramux-attachments/` to the repository's local exclude file (best effort).
    async fn ensure_attachment_exclude(&self) {
        let Some(project) = &self.project else {
            return;
        };
        let git_dir = Path::new(&project.repo_root).join(".git");
        if tokio::fs::metadata(&git_dir).await.is_err() {
            return;
        }
        let exclude = git_dir.join("info/exclude");
        let existing = match tokio::fs::read_to_string(&exclude).await {
            Ok(existing) => existing,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                tracing::debug!(%error, "attachment exclude file not readable");
                return;
            }
        };
        let Some(updated) = soramux_core::worktree::ensure_attachments_exclude_content(&existing)
        else {
            return;
        };
        if let Some(parent) = exclude.parent()
            && let Err(error) = tokio::fs::create_dir_all(parent).await
        {
            tracing::debug!(%error, "attachment exclude dir not created");
            return;
        }
        if let Err(error) = tokio::fs::write(&exclude, updated).await {
            tracing::debug!(%error, "attachment exclude not updated");
        }
    }

    fn user_prompt_updates(
        request: &SendPromptRequest,
        attachments: &[ResolvedAttachment],
    ) -> DaemonResult<(Vec<String>, PromptDispatch)> {
        let message_id = format!("usr_{}", uuid::Uuid::now_v7());
        // Transcript rows store the inner ACP `SessionUpdate` (exactly like agent updates);
        // the `sessionId` wrapper is only added on the wire by the ACP SDK.
        let user_chunk = |block: ContentBlock| -> DaemonResult<String> {
            serde_json::to_string(&SessionUpdate::UserMessageChunk(
                ContentChunk::new(block).message_id(MessageId::new(message_id.clone())),
            ))
            .map_err(|error| DaemonError::Internal(format!("serialize user chunk: {error}")))
        };
        let mut updates = Vec::new();
        if !request.content_json.is_empty() {
            let blocks = serde_json::from_str::<Vec<ContentBlock>>(&request.content_json)
                .map_err(|error| DaemonError::invalid(format!("content_json: {error}")))?;
            for block in blocks {
                updates.push(user_chunk(block)?);
            }
            return Ok((
                updates,
                PromptDispatch {
                    request: request.clone(),
                    attachments: attachments.to_vec(),
                },
            ));
        }
        if !request.text.is_empty() {
            updates.push(user_chunk(ContentBlock::Text(TextContent::new(
                request.text.clone(),
            )))?);
        }
        for attachment in attachments {
            updates.push(user_chunk(ContentBlock::ResourceLink(
                ResourceLink::new(
                    attachment.name.clone(),
                    format!("soramux-attachment://{}", attachment.attachment_id),
                )
                .mime_type(attachment.mime_type.clone())
                .size(i64::try_from(attachment.size_bytes).unwrap_or(i64::MAX)),
            ))?);
        }
        for path in &request.resource_paths {
            let name = Path::new(path)
                .file_name()
                .map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned());
            updates.push(user_chunk(ContentBlock::ResourceLink(ResourceLink::new(
                name,
                format!("soramux-workspace://{path}"),
            )))?);
        }
        Ok((
            updates,
            PromptDispatch {
                request: request.clone(),
                attachments: attachments.to_vec(),
            },
        ))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "linear PTY/ACP validation, primer injection, pre-turn checkpointing, and dispatch"
    )]
    async fn send_prompt(&mut self, mut request: SendPromptRequest) -> DaemonResult<()> {
        if self.is_terminal_transport() {
            return Err(DaemonError::precondition(
                "SendPrompt is not supported for Terminal sessions; attach over /ws/pty",
            ));
        }
        let pty_io = match &self.channel {
            Channel::None => {
                return Err(DaemonError::precondition("session is not running"));
            }
            Channel::Pty { io } => Some(io.clone()),
            Channel::Acp { .. } => None,
        };
        if let Some(io) = pty_io {
            if !request.attachment_ids.is_empty() || !request.resource_paths.is_empty() {
                return Err(DaemonError::precondition(
                    "PTY sessions do not support attachment_ids or resource_paths",
                ));
            }
            if request.text.is_empty() {
                return Err(DaemonError::invalid("text is required for PTY sessions"));
            }
            let (text, carried_primer) = self.first_turn_text(request.text);
            request.text = text;
            io.send_message(PtyIoMsg::DaemonInput(request.text.into_bytes()))
                .map_err(|_| DaemonError::unavailable("PTY channel is gone"))?;
            if carried_primer {
                self.mark_primer_delivered();
            }
            return Ok(());
        }
        let (handle, prompts) = match &self.channel {
            Channel::None | Channel::Pty { .. } => {
                return Err(DaemonError::precondition("session is not running"));
            }
            Channel::Acp {
                handle, prompts, ..
            } => (Arc::clone(handle), prompts.clone()),
        };
        if self.turn_in_flight {
            return Err(DaemonError::precondition(
                "a prompt turn is already in progress; cancel it or wait for turn_ended",
            ));
        }
        let raw_user_text = request.text.clone();
        if let Some(fork_primer) = self.fork_primer.take() {
            request.text = if request.text.trim().is_empty() {
                fork_primer
            } else {
                format!("{fork_primer}\n\n{}", request.text)
            };
        }
        let (text, carried_primer) = self.first_turn_text(request.text);
        request.text = text;
        if request.text.is_empty()
            && request.resource_paths.is_empty()
            && request.attachment_ids.is_empty()
            && request.content_json.is_empty()
        {
            return Err(DaemonError::invalid(
                "one of text, resource_paths, attachment_ids or content_json is required",
            ));
        }
        let attachments = self.resolve_attachments(&request.attachment_ids).await?;
        if !attachments.is_empty() {
            self.ensure_attachment_exclude().await;
        }
        let (user_updates, dispatch) = Self::user_prompt_updates(&request, &attachments)?;
        self.active_turn_checkpoint = self
            .ctx
            .capture_turn_checkpoint(
                &self.session.session_id,
                &self.working_dir(),
                "pre_turn",
                None,
                None,
                None,
                &raw_user_text,
            )
            .await
            .map(|ckpt| ActiveTurnCheckpoint {
                turn_number: ckpt.turn_number,
                tree_oid: ckpt.tree_oid,
                commit_oid: ckpt.commit_oid,
                prompt_excerpt: ckpt.prompt_excerpt,
            });
        let start = handle.reserve_transcript_indices(user_updates.len());
        for (offset, update_json) in user_updates.into_iter().enumerate() {
            let update = soramux_core::proto::AcpUpdate {
                session_id: self.session.session_id.clone(),
                index: start + u64::try_from(offset).unwrap_or(u64::MAX),
                kind: "user_message_chunk".to_owned(),
                update_json,
                acp_protocol_version: u32::from(soramux_runtime::ACP_PROTOCOL_VERSION),
                unix_ms: now_ms(),
                ..Default::default()
            };
            self.on_update(update).await;
        }
        prompts
            .send(dispatch)
            .map_err(|_| DaemonError::unavailable("ACP channel is gone"))?;
        if carried_primer {
            self.mark_primer_delivered();
        }
        self.turn_in_flight = true;
        self.set_status(SessionStatus::SESSION_STATUS_RUNNING).await;
        Ok(())
    }

    async fn on_update(&mut self, update: soramux_core::proto::AcpUpdate) {
        self.next_index = self.next_index.max(update.index.saturating_add(1));
        if let Err(error) = self.ctx.sqlite.append_transcript(&update).await {
            tracing::error!(session_id = %self.session.session_id, %error, "failed to persist transcript item");
        }
        match update.kind.as_str() {
            "current_mode_update" => {
                if let Some(mode) = serde_json::from_str::<serde_json::Value>(&update.update_json)
                    .ok()
                    .and_then(|v| {
                        v.get("currentModeId")
                            .and_then(|m| m.as_str())
                            .map(str::to_owned)
                    })
                {
                    self.session.current_mode_id = mode;
                    self.session.updated_unix_ms = now_ms();
                    self.persist_and_publish(None).await;
                }
            }
            "config_option_update" => {
                if let Some(options) =
                    serde_json::from_str::<serde_json::Value>(&update.update_json)
                        .ok()
                        .and_then(|v| v.get("configOptions").cloned())
                        .and_then(|v| serde_json::from_value::<Vec<SessionConfigOption>>(v).ok())
                {
                    self.apply_config_options(options, false);
                    self.session.updated_unix_ms = now_ms();
                    self.persist_and_publish(None).await;
                }
            }
            "usage_update" => self.forward_usage(&update),
            _ => {}
        }
        let completed_tool = completed_tool_call(&update.update_json);
        self.ctx.publish(update.into());
        if completed_tool {
            self.publish_workspace_invalidated("tool_completed");
        }
    }

    fn forward_usage(&self, update: &soramux_core::proto::AcpUpdate) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&update.update_json) else {
            return;
        };
        let cost = value.get("cost");
        let usd = cost
            .filter(|c| {
                c.get("currency")
                    .and_then(|v| v.as_str())
                    .is_some_and(|cur| cur.eq_ignore_ascii_case("USD"))
            })
            .and_then(|c| c.get("amount").and_then(serde_json::Value::as_f64));
        let sample = AcpUsageSample {
            session_id: self.session.session_id.clone(),
            profile_id: self.session.profile_id.clone(),
            provider: self
                .session
                .provider
                .as_known()
                .unwrap_or(AgentProvider::AGENT_PROVIDER_CUSTOM),
            used_tokens: value
                .get("used")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
            cumulative_usd: usd,
            unix_ms: update.unix_ms,
        };
        if let Ok(usage) = self.ctx.usage() {
            let _ = usage.send_message(UsageScannerMsg::AcpUsage(sample));
        }
    }

    async fn on_permission(&mut self, prompt: AcpPermissionPrompt) {
        let ask = AskRequest {
            ask_id: AskId::new().to_string(),
            cluster_id: self.ctx.cluster.cluster_id.clone(),
            session_id: self.session.session_id.clone(),
            question: permission_question(&prompt.tool_call_json),
            created_unix_ms: now_ms(),
            kind: AskKind::ASK_KIND_PERMISSION.into(),
            options: prompt
                .options
                .iter()
                .map(|o| AskOption {
                    option_id: o.option_id.clone(),
                    label: o.name.clone(),
                    permission_kind: permission_kind(&o.kind).into(),
                    ..Default::default()
                })
                .collect(),
            acp_tool_call_json: prompt.tool_call_json.clone(),
            ..Default::default()
        };
        let runtime_mode = resolve_runtime_mode(
            self.session
                .runtime_mode
                .as_known()
                .unwrap_or(RuntimeMode::RUNTIME_MODE_UNSPECIFIED),
            DEFAULT_HOST_RUNTIME_MODE,
        );
        // ADR 0015 §4.3: classify structured tool calls, never shell strings. The ACP kind
        // stays a hard gate (`execute`/`edit`/`delete` are never downgraded to read).
        let tool_call =
            serde_json::from_str::<serde_json::Value>(&prompt.tool_call_json).unwrap_or_default();
        let tool_kind = tool_call
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let class = soramux_core::orchestration::classify_permission_tool(tool_kind, &tool_call);
        let inside_workdir =
            permission_inside_workdir(Path::new(&self.session.working_dir), &prompt.tool_call_json);
        if permission_decision(runtime_mode, class, inside_workdir)
            == PermissionDecision::AutoApprove
            && let Some(option_id) = auto_approve_option(&prompt)
        {
            let ask_id = ask.ask_id.clone();
            if let Err(error) = prompt.resolve(AcpPermissionDecision::Selected(option_id.clone())) {
                tracing::warn!(%ask_id, %error, "auto-approved permission prompt is gone");
            }
            match self.ctx.coordination() {
                Ok(coordination) => {
                    let resolution = soramux_core::proto::AskResolution {
                        ask_id,
                        selected_option_id: option_id,
                        resolved_unix_ms: now_ms(),
                        ..Default::default()
                    };
                    if coordination
                        .send_message(CoordinationMsg::RegisterResolvedAsk { ask, resolution })
                        .is_err()
                    {
                        tracing::warn!(
                            "coordination mailbox closed; auto-approved ask not recorded"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "cannot record auto-approved permission request");
                }
            }
            return;
        }
        match self.ctx.coordination() {
            Ok(coordination) => {
                let ask_id = ask.ask_id.clone();
                if coordination
                    .send_message(CoordinationMsg::RegisterAsk { ask })
                    .is_err()
                {
                    tracing::warn!("coordination mailbox closed; cancelling permission request");
                    return;
                }
                self.pending.insert(ask_id, prompt);
                self.set_status(SessionStatus::SESSION_STATUS_WAITING_ASK)
                    .await;
            }
            Err(error) => {
                // Dropping the prompt answers `cancelled`; never auto-approve (SPEC §6.5).
                tracing::warn!(%error, "cannot surface permission request; cancelling it");
            }
        }
    }

    fn resolve_permission(&mut self, ask_id: &str, decision: AcpPermissionDecision) -> bool {
        let Some(prompt) = self.pending.remove(ask_id) else {
            tracing::debug!(%ask_id, "no pending permission request for ask");
            return false;
        };
        if let Err(error) = prompt.resolve(decision) {
            tracing::warn!(%ask_id, %error, "agent no longer awaits this permission");
        }
        true
    }

    /// Status after a permission decision or turn end, unless the session is terminal.
    fn settled_status(&self) -> Option<SessionStatus> {
        if self.stopping || is_terminal_status(status_of(&self.session)) {
            return None;
        }
        Some(if !self.pending.is_empty() {
            SessionStatus::SESSION_STATUS_WAITING_ASK
        } else if self.turn_in_flight {
            SessionStatus::SESSION_STATUS_RUNNING
        } else {
            SessionStatus::SESSION_STATUS_IDLE
        })
    }

    async fn on_turn_ended(&mut self, result: Result<PromptTurnEnded, RuntimeError>) {
        self.turn_in_flight = false;
        let ended = match result {
            Ok(ended) => ended,
            Err(RuntimeError::ConnectionClosed) => PromptTurnEnded {
                session_id: self.session.session_id.clone(),
                stop_reason: PromptStopReason::PROMPT_STOP_REASON_ERROR.into(),
                error_message: "the ACP connection closed during the turn".to_owned(),
                unix_ms: now_ms(),
                ..Default::default()
            },
            Err(error) => PromptTurnEnded {
                session_id: self.session.session_id.clone(),
                stop_reason: PromptStopReason::PROMPT_STOP_REASON_ERROR.into(),
                error_message: error.to_string(),
                unix_ms: now_ms(),
                ..Default::default()
            },
        };
        self.cancel_pending("turn ended");
        if let Some(pre) = self.active_turn_checkpoint.take() {
            let _ = self
                .ctx
                .capture_turn_checkpoint(
                    &self.session.session_id,
                    &self.working_dir(),
                    "post_turn",
                    Some(pre.turn_number),
                    Some(&pre.tree_oid),
                    Some(&pre.commit_oid),
                    &pre.prompt_excerpt,
                )
                .await;
        }
        let stop_reason = ended
            .stop_reason
            .as_known()
            .unwrap_or(PromptStopReason::PROMPT_STOP_REASON_UNSPECIFIED);
        let failed = stop_reason == PromptStopReason::PROMPT_STOP_REASON_ERROR;
        self.ctx.publish(ended.into());
        self.publish_workspace_invalidated("turn_ended");
        if let Some(status) = self.settled_status()
            && status != status_of(&self.session)
        {
            self.set_status(status).await;
        }
        if !self.session.parent_session_id.is_empty()
            && let Ok(coordination) = self.ctx.coordination()
        {
            let _ = coordination.send_message(CoordinationMsg::ChildTurnEnded {
                child_session_id: self.session.session_id.clone(),
                failed,
            });
        }
        self.deliver_pending_wakeups().await;
        self.drain_after_turn_settle(stop_reason).await;
        self.maybe_refresh_quota_after_turn();
    }

    /// Asks the account actor to refresh this session's quota if its snapshot is older than the
    /// post-turn TTL (ADR 0011 §3.2). Fire-and-forget: throttling lives in `AccountQuotaActor`.
    fn maybe_refresh_quota_after_turn(&self) {
        if self.session.profile_id.is_empty() {
            return;
        }
        let Ok(accounts) = self.ctx.accounts() else {
            return;
        };
        if let Err(error) = accounts.send_message(AccountQuotaMsg::MaybeRefreshAfterTurn {
            profile_id: self.session.profile_id.clone(),
        }) {
            tracing::debug!(
                session_id = %self.session.session_id,
                %error,
                "post-turn quota refresh not delivered"
            );
        }
    }

    /// Tells attached Web/native views that workspace-derived panes are stale.
    fn publish_workspace_invalidated(&self, reason: &str) {
        self.ctx.publish(
            WorkspaceInvalidated {
                session_id: self.session.session_id.clone(),
                kinds: vec![
                    WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_GIT_STATUS.into(),
                    WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_FILES.into(),
                    WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_PR_STATUS.into(),
                ],
                reason: reason.to_owned(),
                ..Default::default()
            }
            .into(),
        );
    }

    /// Queues a delegated-child notification, delivering immediately when the parent is idle.
    async fn child_task_update(&mut self, text: String) {
        if text.trim().is_empty() {
            return;
        }
        self.pending_wakeups.push(text);
        self.deliver_pending_wakeups().await;
    }

    /// Queues a reactive `AskResolvedWakeup`. Only ACP sessions can receive a new turn; PTY
    /// sessions ignore it (ADR 0015 §4.2.2).
    async fn ask_resolved_wakeup(&mut self, text: String) {
        if text.trim().is_empty() || !matches!(self.channel, Channel::Acp { .. }) {
            return;
        }
        self.pending_wakeups.push(text);
        self.deliver_pending_wakeups().await;
    }

    /// Delivers queued child notifications as one prompt turn when the session is idle.
    async fn deliver_pending_wakeups(&mut self) {
        if self.pending_wakeups.is_empty()
            || self.turn_in_flight
            || !self.pending.is_empty()
            || !matches!(self.channel, Channel::Acp { .. })
            || matches!(
                status_of(&self.session),
                SessionStatus::SESSION_STATUS_STOPPED
                    | SessionStatus::SESSION_STATUS_FAILED
                    | SessionStatus::SESSION_STATUS_COMPLETED
            )
        {
            return;
        }
        let text = std::mem::take(&mut self.pending_wakeups).join("\n\n");
        let request = SendPromptRequest {
            session_id: self.session.session_id.clone(),
            text,
            ..Default::default()
        };
        if let Err(error) = self.send_prompt(request).await {
            tracing::warn!(session_id = %self.session.session_id, %error, "child-task wakeup not delivered");
        }
    }

    fn can_auto_dispatch_acp_turn(&self) -> bool {
        !self.stopping
            && !self.turn_in_flight
            && self.pending.is_empty()
            && matches!(self.channel, Channel::Acp { .. })
            && !is_terminal_status(status_of(&self.session))
    }

    async fn steer_prompt(&mut self, mut request: SendPromptRequest) -> DaemonResult<()> {
        if !matches!(self.channel, Channel::Acp { .. }) {
            return Err(DaemonError::precondition(
                "mid-turn steering is only supported for running ACP sessions",
            ));
        }
        if !request.text.trim().is_empty()
            && !request.text.starts_with("[Operator mid-turn steer]:")
        {
            request.text = format!("[Operator mid-turn steer]: {}", request.text);
        }
        if !self.turn_in_flight && self.pending.is_empty() {
            return self.send_prompt(request).await;
        }
        self.pending_steer = Some(request);
        if let Channel::Acp { handle, .. } = &self.channel {
            let _ = handle.cancel();
        }
        self.cancel_pending("mid-turn steer");
        Ok(())
    }

    async fn drain_prompt_queue(&mut self) -> bool {
        if !self.can_auto_dispatch_acp_turn() {
            return false;
        }
        let popped = match self
            .ctx
            .sqlite
            .pop_next_queued_prompt(&self.session.session_id)
            .await
        {
            Ok(Some(popped)) => popped,
            Ok(None) => return false,
            Err(error) => {
                tracing::warn!(session_id = %self.session.session_id, %error, "failed to pop prompt queue");
                return false;
            }
        };
        let (item, remaining) = popped;
        self.ctx.publish(remaining.into());
        let req = SendPromptRequest {
            session_id: self.session.session_id.clone(),
            text: item.text,
            attachment_ids: item.attachment_ids,
            resource_paths: item.resource_paths,
            ..Default::default()
        };
        if let Err(error) = self.send_prompt(req).await {
            tracing::warn!(session_id = %self.session.session_id, %error, "queued prompt dispatch failed");
            return false;
        }
        true
    }

    async fn maybe_step_goal_loop(&mut self) {
        if !self.can_auto_dispatch_acp_turn() {
            return;
        }
        let Ok(Some(meta)) = self
            .ctx
            .sqlite
            .get_session_goal_meta(&self.session.session_id)
            .await
        else {
            return;
        };
        if meta.goal.is_empty() || meta.goal_paused {
            return;
        }
        if self
            .ctx
            .is_session_goal_satisfied(&self.session.session_id, meta.updated_unix_ms)
            .await
        {
            let _ = self
                .ctx
                .sqlite
                .set_session_goal(&self.session.session_id, "", 0, false, now_ms())
                .await;
            self.persist_and_publish(None).await;
            return;
        }
        if meta.goal_iteration >= meta.goal_max_iterations {
            let _ = self
                .ctx
                .sqlite
                .advance_session_goal_iteration(&self.session.session_id, false, true, now_ms())
                .await;
            self.persist_and_publish(None).await;
            return;
        }
        let Some(updated_meta) = self
            .ctx
            .sqlite
            .advance_session_goal_iteration(&self.session.session_id, true, false, now_ms())
            .await
            .ok()
            .flatten()
        else {
            return;
        };
        self.persist_and_publish(None).await;
        let check_prompt = format!(
            "[Autonomous /goal check ({}/{})]: Verify progress toward goal: `{}`. If all criteria are verified complete, include `[GOAL_COMPLETE]` in your response; otherwise continue remaining work.",
            updated_meta.goal_iteration, updated_meta.goal_max_iterations, updated_meta.goal
        );
        let req = SendPromptRequest {
            session_id: self.session.session_id.clone(),
            text: check_prompt,
            ..Default::default()
        };
        if let Err(error) = self.send_prompt(req).await {
            tracing::warn!(session_id = %self.session.session_id, %error, "goal verification turn not delivered");
        }
    }

    async fn drain_after_turn_settle(&mut self, stop_reason: PromptStopReason) {
        if !self.can_auto_dispatch_acp_turn() {
            return;
        }
        if let Some(steer_req) = self.pending_steer.take() {
            if let Err(error) = self.send_prompt(steer_req).await {
                tracing::warn!(session_id = %self.session.session_id, %error, "mid-turn steer dispatch failed");
            }
            return;
        }
        match stop_reason {
            PromptStopReason::PROMPT_STOP_REASON_END_TURN => {
                if !self.drain_prompt_queue().await {
                    self.maybe_step_goal_loop().await;
                }
            }
            PromptStopReason::PROMPT_STOP_REASON_ERROR => {
                if let Ok(Some(_)) = self
                    .ctx
                    .sqlite
                    .advance_session_goal_iteration(&self.session.session_id, false, true, now_ms())
                    .await
                {
                    self.persist_and_publish(None).await;
                }
            }
            _ => {}
        }
    }

    async fn set_runtime_mode(&mut self, runtime_mode: RuntimeMode) -> DaemonResult<Session> {
        if runtime_mode == RuntimeMode::RUNTIME_MODE_UNSPECIFIED {
            return Err(DaemonError::invalid(
                "runtime_mode must not be UNSPECIFIED when setting a live session policy",
            ));
        }
        if is_terminal_status(status_of(&self.session)) {
            return Err(DaemonError::precondition(
                "cannot change the runtime mode of a terminal session",
            ));
        }
        if self.is_terminal_transport() {
            return Err(DaemonError::precondition(
                "SetSessionRuntimeMode is not supported for Terminal sessions",
            ));
        }
        if self
            .session
            .runtime_mode
            .as_known()
            .is_some_and(|current| current == runtime_mode)
        {
            return Ok(self.session.clone());
        }
        self.session.runtime_mode = runtime_mode.into();
        self.session.updated_unix_ms = now_ms();
        self.persist_and_publish(None).await;
        Ok(self.session.clone())
    }

    async fn stop(
        &mut self,
        force_kill: bool,
        cleanup_worktree: bool,
        reason: Option<String>,
    ) -> DaemonResult<()> {
        self.stopping = true;
        if force_kill {
            self.kill_agent().await;
        }
        self.teardown_channel().await;
        if is_terminal_status(status_of(&self.session)) {
            return Ok(());
        }
        if let Some(reason) = reason {
            self.failure_reason = Some(reason);
        }
        self.set_status(SessionStatus::SESSION_STATUS_STOPPED).await;
        if cleanup_worktree && self.session.is_worktree {
            let result = match self.ctx.worktrees() {
                Ok(worktrees) => {
                    call(
                        &worktrees,
                        |r| WorktreeMsg::Remove {
                            project_id: self.session.project_id.clone(),
                            path: self.session.working_dir.clone(),
                            reply: r,
                        },
                        None,
                    )
                    .await
                }
                Err(e) => Err(e),
            };
            if let Err(error) = result {
                tracing::warn!(session_id = %self.session.session_id, %error, "worktree kept after stop");
            }
        }
        Ok(())
    }
}

impl Actor for SessionActor {
    type Msg = SessionMsg;
    type State = SessionState;
    type Arguments = SessionArgs;

    fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        args: SessionArgs,
    ) -> impl Future<Output = Result<Self::State, ActorProcessingErr>> + Send {
        std::future::ready(Ok(SessionState {
            ctx: args.ctx,
            session: args.session,
            argv: args.argv,
            base_argv: args.base_argv,
            profile_executable: args.profile_executable,
            acp_flavor: args.acp_flavor,
            pending_claude_session_id: None,
            launch_env: args.launch_env,
            profile: args.profile,
            project: args.project,
            initial_prompt: args.initial_prompt,
            inject_orchestrator_prompt: args.inject_orchestrator_prompt,
            mode_id: args.mode_id,
            model_id: args.model_id,
            reasoning_effort: args.reasoning_effort,
            initial_attachment_ids: args.initial_attachment_ids,
            initial_resource_paths: args.initial_resource_paths,
            config_options: Vec::new(),
            channel: Channel::None,
            generation: 0,
            pending: HashMap::new(),
            turn_in_flight: false,
            stopping: false,
            failure_reason: None,
            next_index: 1,
            launch: args.launch,
            oci: None,
            apple: None,
            wsl: None,
            proxy: None,
            pending_wakeups: Vec::new(),
            integration: args.integration,
            caller_depth: args.caller_depth,
            primer_prompt: args.primer.prompt,
            primer_native: false,
            primer_delivered: false,
            active_turn_checkpoint: None,
            pending_steer: None,
            fork_primer: None,
        }))
    }

    async fn post_stop(
        &self,
        _myself: ActorRef<Self::Msg>,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        // Stopped without `Stop` (e.g. daemon shutdown): never leave an agent running.
        if !matches!(state.channel, Channel::None) {
            state.teardown_channel().await;
        }
        state.release_runtime().await;
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one arm per session message keeps the state machine in one place"
    )]
    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            SessionMsg::Start { reply: port } => match state.start_channel(&myself, None).await {
                Ok(()) => {
                    if !state.is_terminal_transport()
                        && (state.initial_text().is_some()
                            || !state.initial_attachment_ids.is_empty()
                            || !state.initial_resource_paths.is_empty())
                    {
                        let text = state.initial_text().unwrap_or_default();
                        let request = SendPromptRequest {
                            session_id: state.session.session_id.clone(),
                            text: if state.transport() == AgentTransport::AGENT_TRANSPORT_PTY {
                                format!("{text}\r")
                            } else {
                                text
                            },
                            attachment_ids: state.initial_attachment_ids.clone(),
                            resource_paths: state.initial_resource_paths.clone(),
                            ..Default::default()
                        };
                        if let Err(error) = state.send_prompt(request).await {
                            tracing::warn!(session_id = %state.session.session_id, %error, "initial prompt not delivered");
                        }
                    }
                    reply(port, Ok(state.session.clone()));
                }
                Err(error) => {
                    state.fail(format!("agent failed to start: {error}")).await;
                    reply(port, Err(error));
                    myself.stop(None);
                }
            },
            SessionMsg::SendPrompt {
                request,
                reply: port,
            } => {
                let result = state.send_prompt(request).await;
                reply(port, result);
            }
            SessionMsg::CancelPrompt { reply: port } => {
                let result = match &state.channel {
                    Channel::Acp { handle, .. } => {
                        if state.turn_in_flight {
                            let cancelled = handle.cancel().map_err(DaemonError::from);
                            state.cancel_pending("turn cancelled");
                            if cancelled.is_ok()
                                && status_of(&state.session)
                                    == SessionStatus::SESSION_STATUS_WAITING_ASK
                            {
                                state
                                    .set_status(SessionStatus::SESSION_STATUS_RUNNING)
                                    .await;
                            }
                            cancelled
                        } else {
                            Ok(())
                        }
                    }
                    Channel::Pty { .. } => Err(DaemonError::precondition(
                        "CancelPrompt is only supported for ACP sessions",
                    )),
                    Channel::None => Err(DaemonError::precondition("session is not running")),
                };
                reply(port, result);
            }
            SessionMsg::SetMode {
                mode_id,
                reply: port,
            } => match &state.channel {
                Channel::Acp { handle, .. } if !mode_id.is_empty() => {
                    let handle = Arc::clone(handle);
                    let me = myself.clone();
                    tokio::spawn(async move {
                        match handle.set_mode(&mode_id).await {
                            Ok(()) => {
                                if let Err(e) = me.send_message(SessionMsg::ModeApplied {
                                    mode_id,
                                    reply: port,
                                }) {
                                    tracing::debug!(error = %e, "session stopped during set_mode");
                                }
                            }
                            Err(error) => reply(port, Err(error.into())),
                        }
                    });
                }
                Channel::Acp { .. } => {
                    reply(port, Err(DaemonError::invalid("mode_id is required")));
                }
                Channel::Pty { .. } => reply(
                    port,
                    Err(DaemonError::precondition(
                        "SetSessionMode is only supported for ACP sessions",
                    )),
                ),
                Channel::None => reply(
                    port,
                    Err(DaemonError::precondition("session is not running")),
                ),
            },
            SessionMsg::ModeApplied {
                mode_id,
                reply: port,
            } => {
                state.session.current_mode_id.clone_from(&mode_id);
                state.mode_id = mode_id;
                state.session.updated_unix_ms = now_ms();
                state.persist_and_publish(None).await;
                reply(port, Ok(state.session.clone()));
            }
            SessionMsg::SetModel {
                model_id,
                reasoning_effort,
                reply: port,
            } => {
                let model_id = model_id.trim().to_owned();
                let reasoning_effort = reasoning_effort.trim().to_owned();
                if model_id.is_empty() && reasoning_effort.is_empty() {
                    reply(
                        port,
                        Err(DaemonError::invalid(
                            "at least one of model_id or reasoning_effort is required",
                        )),
                    );
                    return Ok(());
                }
                if !is_valid_option_value(&model_id) || !is_valid_option_value(&reasoning_effort) {
                    reply(
                        port,
                        Err(DaemonError::invalid(
                            "model_id and reasoning_effort must not start with '-' or contain control characters",
                        )),
                    );
                    return Ok(());
                }
                match &state.channel {
                    Channel::Acp { handle, .. } => {
                        let handle = Arc::clone(handle);
                        let mut options = state.config_options.clone();
                        let me = myself.clone();
                        tokio::spawn(async move {
                            if !model_id.is_empty() {
                                let Some(config_id) =
                                    find_model_config_option(&options).map(|o| o.id.0.to_string())
                                else {
                                    reply(
                                        port,
                                        Err(DaemonError::precondition(
                                            "agent does not advertise a model config option",
                                        )),
                                    );
                                    return;
                                };
                                match handle.set_config_option(&config_id, &model_id).await {
                                    Ok(updated) => options = updated,
                                    Err(error) => {
                                        reply(port, Err(error.into()));
                                        return;
                                    }
                                }
                            }
                            if !reasoning_effort.is_empty() {
                                let Some(config_id) =
                                    find_effort_config_option(&options).map(|o| o.id.0.to_string())
                                else {
                                    reply(
                                        port,
                                        Err(DaemonError::precondition(
                                            "agent does not advertise a thought_level config option",
                                        )),
                                    );
                                    return;
                                };
                                match handle
                                    .set_config_option(&config_id, &reasoning_effort)
                                    .await
                                {
                                    Ok(updated) => options = updated,
                                    Err(error) => {
                                        reply(port, Err(error.into()));
                                        return;
                                    }
                                }
                            }
                            if let Err(e) = me.send_message(SessionMsg::ModelApplied {
                                config_options: options,
                                requested_model: model_id,
                                requested_effort: reasoning_effort,
                                reply: port,
                            }) {
                                tracing::debug!(error = %e, "session stopped during set_model");
                            }
                        });
                    }
                    Channel::Pty { .. } => reply(
                        port,
                        Err(DaemonError::precondition(
                            "SetSessionModel is only supported for ACP sessions",
                        )),
                    ),
                    Channel::None => reply(
                        port,
                        Err(DaemonError::precondition("session is not running")),
                    ),
                }
            }
            SessionMsg::ModelApplied {
                config_options,
                requested_model,
                requested_effort,
                reply: port,
            } => {
                state.apply_config_options(config_options, false);
                if !requested_model.is_empty() {
                    state.model_id = if state.session.model_id.is_empty() {
                        requested_model
                    } else {
                        state.session.model_id.clone()
                    };
                }
                if !requested_effort.is_empty() {
                    state.reasoning_effort = if state.session.reasoning_effort.is_empty() {
                        requested_effort
                    } else {
                        state.session.reasoning_effort.clone()
                    };
                }
                state.session.updated_unix_ms = now_ms();
                state.persist_and_publish(None).await;
                reply(port, Ok(state.session.clone()));
            }
            SessionMsg::SwitchAccount {
                profile,
                auto_resume,
                reply: port,
            } => {
                if state.is_terminal_transport() {
                    reply(
                        port,
                        Err(DaemonError::precondition(
                            "SwitchSessionAccount is not supported for Terminal sessions",
                        )),
                    );
                    return Ok(());
                }
                if state.turn_in_flight {
                    reply(
                        port,
                        Err(DaemonError::precondition(
                            "cannot switch accounts while a prompt turn is in progress",
                        )),
                    );
                    return Ok(());
                }
                if let Err(error) = crate::actors::account::ensure_profile_enabled(&profile) {
                    reply(port, Err(error));
                    return Ok(());
                }
                // ADR 0015 §6.4: re-resolve against the new profile, preserving the session's
                // explicit mode (an `UNSPECIFIED` request re-resolves from the new profile).
                let catalog = state.ctx.catalog();
                let runtime_mode = resolve_runtime_mode(
                    state
                        .session
                        .runtime_mode
                        .as_known()
                        .unwrap_or(RuntimeMode::RUNTIME_MODE_UNSPECIFIED),
                    DEFAULT_HOST_RUNTIME_MODE,
                );
                let integration = match crate::integration::prepare_session_integration(
                    &state.ctx,
                    Some(profile.as_ref()),
                    &state.session.provider_id,
                    catalog.get(&state.session.provider_id),
                    state.integration.requested_mode,
                    state.transport(),
                    state.runtime_kind(),
                    runtime_mode,
                    &state.session.parent_session_id,
                    state.caller_depth,
                )
                .await
                {
                    Ok(integration) => integration,
                    Err(error) => {
                        reply(port, Err(error));
                        return Ok(());
                    }
                };
                let plan = integration.plan;
                let soramux_bin_dir = match crate::integration::ensure_soramux_bin_dir(
                    &state.ctx,
                    &plan,
                    state.runtime_kind(),
                )
                .await
                {
                    Ok(dir) => dir,
                    Err(error) => {
                        reply(port, Err(error));
                        return Ok(());
                    }
                };
                let mut argv = state.base_argv.clone();
                if let Err(error) = crate::actors::account::apply_profile_launch(
                    Some(profile.as_ref()),
                    &mut argv,
                    state.profile_executable,
                ) {
                    reply(port, Err(error));
                    return Ok(());
                }
                let resume = (auto_resume && !state.session.acp_session_id.is_empty())
                    .then(|| state.session.acp_session_id.clone());
                // ADR 0010 §5.3.3: stop any operator terminal bound to the old container/profile.
                if let Ok(supervisor) = state.ctx.sessions() {
                    let _ = supervisor.send_message(SessionSupervisorMsg::CloseOperatorTerminal {
                        session_id: state.session.session_id.clone(),
                    });
                }
                state.teardown_channel().await;
                state.session.profile_id.clone_from(&profile.profile_id);
                state.profile = Some(*profile);
                state.argv = argv;
                state.session.tool_integration_mode = plan.requested_mode.into();
                state.session.effective_tool_integration_mode = plan.effective_mode.into();
                state
                    .session
                    .integration_warnings
                    .clone_from(&plan.warnings);
                state.integration = plan;
                state.launch_env.soramux_bin_dir = soramux_bin_dir;
                state.primer_prompt = state
                    .integration
                    .uses_primer
                    .then(|| state.render_mode_prompt())
                    .flatten();
                state.primer_native = false;
                // `start_acp` re-establishes delivery from the handshake: native prompt or a
                // fresh session resets `primer_delivered`; a resumed one keeps the DB truth.
                state.primer_delivered = false;
                state
                    .set_status(SessionStatus::SESSION_STATUS_STARTING)
                    .await;
                match state.start_channel(&myself, resume).await {
                    Ok(()) => reply(port, Ok(state.session.clone())),
                    Err(error) => {
                        state
                            .fail(format!("agent failed to restart: {error}"))
                            .await;
                        reply(port, Err(error));
                        myself.stop(None);
                    }
                }
            }
            SessionMsg::Rename { title, reply: port } => {
                state.session.title = title;
                state.persist_and_publish(None).await;
                reply(port, Ok(state.session.clone()));
            }
            SessionMsg::Stop {
                force_kill,
                cleanup_worktree,
                reason,
                reply: port,
            } => {
                let result = state.stop(force_kill, cleanup_worktree, reason).await;
                if result.is_ok() {
                    state.notify_child_stopped(false);
                }
                reply(port, result);
                myself.stop(None);
            }
            SessionMsg::Snapshot { reply: port } => reply(port, state.session.clone()),
            SessionMsg::PtyChannel { reply: port } => {
                let io = match &state.channel {
                    Channel::Pty { io } => Some(io.clone()),
                    _ => None,
                };
                reply(port, io);
            }
            SessionMsg::ResolvePermission { ask_id, decision } => {
                if state.resolve_permission(&ask_id, decision)
                    && let Some(status) = state.settled_status()
                    && status != status_of(&state.session)
                {
                    state.set_status(status).await;
                }
                state.deliver_pending_wakeups().await;
            }
            SessionMsg::SetRuntimeMode {
                runtime_mode,
                reply: port,
            } => {
                reply(port, state.set_runtime_mode(runtime_mode).await);
            }
            SessionMsg::ChildTaskUpdate { text } => {
                state.child_task_update(text).await;
            }
            SessionMsg::AskResolvedWakeup { text } => {
                state.ask_resolved_wakeup(text).await;
            }
            SessionMsg::SteerPrompt {
                request,
                reply: port,
            } => {
                reply(port, state.steer_prompt(request).await);
            }
            SessionMsg::PrepareRewind {
                target_transcript_index,
                replay_primer,
                reply: port,
            } => {
                state.pending_steer = None;
                state.active_turn_checkpoint = None;
                if state.turn_in_flight
                    && let Channel::Acp { handle, .. } = &state.channel
                {
                    let _ = handle.cancel();
                }
                state.cancel_pending("session rewound");
                state.next_index = target_transcript_index.saturating_add(1);
                state.fork_primer = replay_primer;
                reply(port, Ok(()));
            }
            SessionMsg::SyncTurnMeta { reply: port } => {
                let _ = state
                    .ctx
                    .sqlite
                    .hydrate_session_turn_meta(&mut state.session)
                    .await;
                reply(port, state.session.clone());
            }
            SessionMsg::DrainPromptQueue => {
                let _ = state.drain_prompt_queue().await;
            }
            SessionMsg::SetForkPrimer { primer } => {
                state.fork_primer = (!primer.trim().is_empty()).then_some(primer);
            }
            SessionMsg::Acp { generation, event } => {
                if generation != state.generation {
                    return Ok(());
                }
                match event {
                    AcpClientEvent::Update(update) => state.on_update(update).await,
                    AcpClientEvent::PermissionRequested(prompt) => {
                        state.on_permission(prompt).await;
                    }
                    AcpClientEvent::Disconnected { error } => {
                        if !state.stopping {
                            let reason = error.map_or_else(
                                || "the agent exited".to_owned(),
                                |e| format!("ACP connection failed: {e}"),
                            );
                            state.fail(reason).await;
                            myself.stop(None);
                        }
                    }
                }
            }
            SessionMsg::TurnEnded { generation, result } => {
                if generation == state.generation {
                    state.on_turn_ended(result).await;
                }
            }
            SessionMsg::PtyExited { exit_code } => {
                if !state.stopping {
                    state.stopping = true;
                    state.channel = Channel::None;
                    state.release_runtime().await;
                    if exit_code == 0 || state.is_terminal_transport() {
                        state
                            .set_status(SessionStatus::SESSION_STATUS_STOPPED)
                            .await;
                    } else {
                        state.failure_reason = Some(format!("agent exited with code {exit_code}"));
                        state.set_status(SessionStatus::SESSION_STATUS_FAILED).await;
                    }
                    myself.stop(None);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use agent_client_protocol::v1::schema::{
        SessionConfigOptionCategory, SessionConfigSelectOption,
    };
    use soramux_core::orchestration::{PermissionToolClass, classify_permission_tool};

    use super::*;

    #[test]
    fn completed_tool_call_only_matches_completed_tool_updates() {
        assert!(completed_tool_call(
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"c-1","status":"completed"}"#
        ));
        assert!(completed_tool_call(
            r#"{"sessionUpdate":"tool_call","toolCallId":"c-2","status":"completed"}"#
        ));
        for json in [
            r#"{"sessionUpdate":"tool_call_update","toolCallId":"c-1","status":"in_progress"}"#,
            r#"{"sessionUpdate":"tool_call","toolCallId":"c-1","status":"failed"}"#,
            r#"{"sessionUpdate":"agent_message_chunk","status":"completed"}"#,
            "not json",
        ] {
            assert!(!completed_tool_call(json), "{json}");
        }
    }

    /// ADR 0015 §4.3 through the daemon's actual decision path.
    fn permission_gate(
        mode: RuntimeMode,
        tool_kind: &str,
        call: &serde_json::Value,
    ) -> PermissionDecision {
        permission_decision(mode, classify_permission_tool(tool_kind, call), true)
    }

    #[test]
    fn approval_required_always_asks_even_for_read_mcp_tools() {
        let read = serde_json::json!({
            "_meta": {"mcpToolName": "soramux_worktree_list"},
            "kind": "other"
        });
        assert_eq!(
            permission_gate(RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED, "other", &read),
            PermissionDecision::AskHuman
        );
    }

    #[test]
    fn mutating_kinds_are_never_dowgraded_by_a_read_meta_name() {
        for kind in ["execute", "edit", "delete", "move"] {
            let read = serde_json::json!({
                "_meta": {"mcpToolName": "soramux_worktree_analyze"},
                "rawInput": {"name": "soramux_task_status"}
            });
            assert_eq!(
                classify_permission_tool(kind, &read),
                PermissionToolClass::from_acp_kind(kind),
                "kind `{kind}` must keep its ACP class"
            );
        }
        // Under the mode that only auto-approves in-workdir edits, execute/delete/move
        // (and edits outside the workdir) still ask.
        let execute = serde_json::json!({"_meta": {"mcpToolName": "soramux_worktree_list"}});
        assert_eq!(
            permission_gate(
                RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS,
                "execute",
                &execute
            ),
            PermissionDecision::AskHuman
        );
    }

    #[test]
    fn auto_accept_edits_auto_approves_only_read_classified_mcp_tools() {
        let read = serde_json::json!({
            "_meta": {"mcpToolName": "soramux_worktree_list"}
        });
        assert_eq!(
            permission_gate(RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS, "other", &read),
            PermissionDecision::AutoApprove
        );
        let mutating = serde_json::json!({
            "_meta": {"mcpToolName": "soramux_worktree_prune"}
        });
        assert_eq!(
            permission_gate(
                RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS,
                "other",
                &mutating
            ),
            PermissionDecision::AskHuman
        );
        let dispatcher_read = serde_json::json!({
            "_meta": {"mcpToolName": "soramux_tool_call"},
            "rawInput": {"name": "soramux_task_status"}
        });
        assert_eq!(
            permission_gate(
                RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS,
                "other",
                &dispatcher_read
            ),
            PermissionDecision::AutoApprove
        );
        let dispatcher_mutating = serde_json::json!({
            "_meta": {"mcpToolName": "soramux_tool_call"},
            "rawInput": {"name": "soramux_delegate_task"}
        });
        assert_eq!(
            permission_gate(
                RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS,
                "other",
                &dispatcher_mutating
            ),
            PermissionDecision::AskHuman
        );
    }

    #[test]
    fn shell_command_strings_are_never_read_classified() {
        let shell = serde_json::json!({
            "title": "soramux worktree list",
            "kind": "other"
        });
        assert_eq!(
            permission_gate(RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS, "other", &shell),
            PermissionDecision::AskHuman
        );
    }

    #[test]
    fn capabilities_from_config_options_extracts_models_and_active_model_efforts() {
        let options = vec![
            SessionConfigOption::select(
                "model",
                "Model",
                "claude-sonnet-4".to_owned(),
                vec![
                    SessionConfigSelectOption::new("claude-opus-4", "Opus 4")
                        .description("Deep reasoning"),
                    SessionConfigSelectOption::new("claude-sonnet-4", "Sonnet 4")
                        .description("Balanced"),
                ],
            )
            .category(SessionConfigOptionCategory::Model),
            SessionConfigOption::select(
                "thought_level",
                "Thought Level",
                "high".to_owned(),
                vec![
                    SessionConfigSelectOption::new("low", "Low"),
                    SessionConfigSelectOption::new("high", "High"),
                ],
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        ];

        let outcome = capabilities_from_config_options(&options, "").unwrap();
        assert_eq!(outcome.source, CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE);
        assert_eq!(outcome.default_model_id, "claude-sonnet-4");
        assert_eq!(outcome.active_model_id.as_deref(), Some("claude-sonnet-4"));
        assert_eq!(outcome.models.len(), 2);
        assert_eq!(outcome.efforts.len(), 2);
        assert_eq!(outcome.default_reasoning_effort, "high");
        assert!(outcome.supports_live_model_switch);
        assert_eq!(outcome.models[0].supported_efforts, Vec::new());
        assert_eq!(outcome.models[1].default_effort, "high");
        assert_eq!(outcome.models[1].supported_efforts.len(), 2);

        // Effort-only config_option_update falls back to the session's active model id.
        let effort_only = vec![
            SessionConfigOption::select(
                "thought_level",
                "Thought Level",
                "max".to_owned(),
                vec![SessionConfigSelectOption::new("max", "Max")],
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        ];
        let effort_outcome =
            capabilities_from_config_options(&effort_only, "claude-opus-4").unwrap();
        assert_eq!(effort_outcome.models, Vec::new());
        assert_eq!(
            effort_outcome.active_model_id.as_deref(),
            Some("claude-opus-4")
        );
        assert_eq!(effort_outcome.default_reasoning_effort, "max");
    }

    #[test]
    fn permission_inside_workdir_reads_locations_and_raw_input() {
        let root = Path::new("/repo/.worktree/fix");
        assert!(permission_inside_workdir(root, r#"{"title":"no paths"}"#));
        assert!(permission_inside_workdir(
            root,
            r#"{"locations":[{"path":"src/main.rs"}],"rawInput":{"file_path":"README.md"}}"#,
        ));
        assert!(!permission_inside_workdir(
            root,
            r#"{"locations":[{"path":"/etc/passwd"}]}"#,
        ));
        assert!(!permission_inside_workdir(
            root,
            r#"{"rawInput":{"paths":["ok.txt","../../outside.txt"]}}"#,
        ));
        // `..` normalization: textually prefixed but lexically outside.
        assert!(!permission_inside_workdir(
            root,
            r#"{"rawInput":{"path":"../../outside.txt"}}"#,
        ));
        // A sibling directory that shares the prefix must not count as inside.
        assert!(!permission_inside_workdir(
            root,
            r#"{"rawInput":{"path":"/repo/.worktree/fix-other/x"}}"#,
        ));
    }

    #[test]
    fn auto_approve_prefers_allow_always_then_once() {
        let options = |options: &[(&str, &str)]| {
            options
                .iter()
                .map(|(id, kind)| soramux_runtime::acp::AcpPermissionOption {
                    option_id: (*id).to_owned(),
                    name: (*id).to_owned(),
                    kind: (*kind).to_owned(),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            auto_approve_choice(&options(&[
                ("once", "allow_once"),
                ("always", "allow_always"),
            ])),
            Some("always".to_owned())
        );
        assert_eq!(
            auto_approve_choice(&options(&[
                ("reject", "reject_once"),
                ("once", "allow_once"),
            ])),
            Some("once".to_owned())
        );
        assert_eq!(
            auto_approve_choice(&options(&[("reject", "reject_once")])),
            None
        );
    }
}
