//! Southbound ACP client: soramuxd drives an agent over the Agent Client Protocol
//! (docs/protocols/acp-integration.md §1, ADR 0006).
//!
//! Built strictly on the official `agent-client-protocol` SDK (stable protocol v1). The
//! connection runs on piped stdio of a process spawned by a
//! [`RuntimeDriver`](soramux_core::runtime::RuntimeDriver); the SDK never spawns agents itself.
//!
//! - `session/update` is relayed **verbatim** as [`AcpUpdate`] (raw JSON, never re-modelled).
//! - `session/request_permission` becomes an [`AcpPermissionPrompt`] the daemon resolves.
//! - `fs/*` is confined to the session `working_dir`; escapes are JSON-RPC errors.
//! - `terminal/*` runs through the session's [`RuntimeDriver`](soramux_core::runtime::RuntimeDriver)
//!   (Host, OCI, Apple Container, or WSL) with the sanitized session env and a 1 MiB output
//!   ring per terminal.
//!
//! The SDK's handlers run inside the connection's dispatch loop, so anything that waits on
//! the human or on a process (permission, `terminal/wait_for_exit`) is moved off the loop with
//! `ConnectionTo::spawn`.

mod terminal;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AuthMethod, CancelNotification, ClientCapabilities, CloseSessionRequest, ContentBlock,
    CreateTerminalRequest, CreateTerminalResponse, FileSystemCapabilities, ImageContent,
    Implementation, InitializeRequest, InitializeResponse, KillTerminalRequest,
    KillTerminalResponse, LoadSessionRequest, McpServer, NewSessionRequest, PermissionOptionKind,
    PromptRequest, ReadTextFileRequest, ReadTextFileResponse, ReleaseTerminalRequest,
    ReleaseTerminalResponse, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, ResourceLink, SelectedPermissionOutcome, SessionConfigKind,
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigOptionValue,
    SessionConfigSelectOptions, SessionId, SetSessionConfigOptionRequest, SetSessionModeRequest,
    StopReason, SystemPrompt, TerminalExitStatus, TerminalOutputRequest, TerminalOutputResponse,
    TextContent, WaitForTerminalExitRequest, WaitForTerminalExitResponse, WriteTextFileRequest,
    WriteTextFileResponse,
};
use agent_client_protocol::v1::{ConnectionTo, Responder};
use agent_client_protocol::{Agent, ByteStreams, Client, ErrorCode, JsonRpcNotification};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};

use base64::Engine as _;
use soramux_core::agent::AcpTransportFlavor;
use soramux_core::capability::CapabilityProbeOutcome;
use soramux_core::proto::{
    AcpUpdate, CapabilitySource, EffortOption, ModelOption, PromptStopReason, PromptTurnEnded,
    SendPromptRequest,
};

use crate::fs_sandbox::{
    read_text_file_confined, resolve_confined_path, spawn_blocking, write_text_file_confined,
};
use crate::{ACP_PROTOCOL_VERSION, RuntimeError};

/// Runs ACP `terminal/*` helpers inside the session's sandbox.
#[derive(Debug, Clone)]
pub enum HelperExecTarget {
    /// Podman / Docker container exec API.
    Oci(crate::oci::OciExecTarget),
    /// Apple Container microVM.
    Apple(crate::apple_container::AppleContainerDriver),
    /// WSL2 distribution.
    Wsl(crate::wsl::WslDriver),
}

pub use terminal::TERMINAL_OUTPUT_LIMIT;
use terminal::TerminalManager;

/// How long [`AcpSessionHandle::shutdown`] waits for the connection task.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long [`AcpSessionHandle::probe`] waits for an optional `session/close` roundtrip.
const PROBE_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Everything needed to open one ACP session over an already-spawned agent.
#[derive(Debug, Clone)]
pub struct AcpSessionConfig {
    /// soramux session id (stamped on every [`AcpUpdate`] / [`PromptTurnEnded`]).
    pub session_id: String,
    /// `Session.working_dir`: ACP `cwd` and the `fs/*` / `terminal/*` confinement root.
    pub working_dir: PathBuf,
    /// MCP servers passed to `session/new` / `session/load` (normally `soramux mcp`).
    pub mcp_servers: Vec<McpServer>,
    /// Stored ACP session id to resume with `session/load` when the agent supports it.
    pub resume_acp_session_id: Option<String>,
    /// Sanitized environment for `terminal/create` helpers (same as the agent's).
    pub helper_env: BTreeMap<String, String>,
    /// First [`AcpUpdate::index`] to assign (continue a persisted transcript).
    pub first_index: u64,
    /// Where `working_dir` appears to the agent when it runs in a container (`/workspace`).
    /// Used as the ACP `cwd`; agent paths under it are mapped back onto `working_dir` before
    /// `fs/*` confinement, and prompt resource links are mapped into it.
    pub agent_root: Option<PathBuf>,
    /// Run `terminal/*` helpers in the session's sandbox instead of on the host.
    pub helper_exec: Option<HelperExecTarget>,
    /// `clientInfo.name` sent in `initialize`.
    pub client_name: String,
    /// `clientInfo.version` sent in `initialize`.
    pub client_version: String,
    /// Probe-only mode (docs/architecture/agent-capability-discovery.md §3.2, §7.3):
    /// advertises `fs.readTextFile = false`, `fs.writeTextFile = false`, `terminal = false`,
    /// always sends `mcp_servers = []`, never calls `session/load` or `session/prompt`, and
    /// rejects any client-capability callback invoked by the agent.
    pub probe_only: bool,
    /// Native ACP v1 system prompt (ADR 0015 §6.1). Attached to both `session/new` and
    /// `session/load` in `SystemPromptMode::Append` when the agent advertises
    /// `sessionCapabilities.systemPrompt` and this is not a probe.
    pub system_prompt: Option<String>,
    /// Wire protocol flavor (official ACP SDK vs built-in direct CLI bridge, ADR 0022).
    pub flavor: AcpTransportFlavor,
    /// Preferred session id for direct CLI bridges that accept `--session-id` on spawn (Claude).
    pub preferred_session_id: Option<String>,
}

impl AcpSessionConfig {
    /// Config with no MCP servers, no resume, index starting at 0.
    #[must_use]
    pub fn new(
        session_id: impl Into<String>,
        working_dir: impl Into<PathBuf>,
        helper_env: BTreeMap<String, String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            working_dir: working_dir.into(),
            mcp_servers: Vec::new(),
            resume_acp_session_id: None,
            helper_env,
            first_index: 0,
            agent_root: None,
            helper_exec: None,
            client_name: "soramuxd".to_owned(),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
            probe_only: false,
            system_prompt: None,
            flavor: AcpTransportFlavor::NativeAcp,
            preferred_session_id: None,
        }
    }

    /// Restricted config for non-prompting capability probes
    /// (docs/architecture/agent-capability-discovery.md §3.2, §7.3).
    ///
    /// Advertises `fs.readTextFile = false`, `fs.writeTextFile = false`, `terminal = false`,
    /// passes `mcp_servers = []`, and refuses `session/prompt` as well as all `fs/*` and
    /// `terminal/*` requests.
    #[must_use]
    pub fn probe_only(session_id: impl Into<String>, working_dir: impl Into<PathBuf>) -> Self {
        Self {
            probe_only: true,
            ..Self::new(session_id, working_dir, BTreeMap::new())
        }
    }
}

/// Agent-advertised `promptCapabilities` (ACP `initialize`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PromptCapabilities {
    /// Agent supports `image` content blocks in prompts.
    pub image: bool,
    /// Agent supports `audio` content blocks in prompts.
    pub audio: bool,
    /// Agent supports embedded `resource` context blocks in prompts.
    pub embedded_context: bool,
}

/// What the agent reported during `initialize` and session setup.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent ACP capability flags (load/close/resume/system-prompt) reported verbatim"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpInitInfo {
    /// Negotiated ACP protocol version (always [`ACP_PROTOCOL_VERSION`]).
    pub protocol_version: u16,
    /// `agentInfo.name`, if provided.
    pub agent_name: Option<String>,
    /// `agentInfo.version`, if provided.
    pub agent_version: Option<String>,
    /// `agentCapabilities.loadSession`.
    pub load_session_supported: bool,
    /// `agentCapabilities.sessionCapabilities.close.is_some()`.
    pub close_session_supported: bool,
    /// Typed `authMethods` advertised in `initialize`.
    pub auth_methods: Vec<AuthMethod>,
    /// Verbatim `authMethods` JSON array.
    pub auth_methods_json: String,
    /// The ACP session id (persist it to resume later).
    pub acp_session_id: String,
    /// Whether an existing session was resumed via `session/load`.
    pub resumed: bool,
    /// Verbatim `modes` (`SessionModeState`) JSON, if the agent advertises modes.
    pub modes_json: Option<String>,
    /// Current mode id, if the agent advertises modes.
    pub current_mode_id: Option<String>,
    /// Typed session configuration options (`model`, `thought_level`, etc.), if advertised.
    pub config_options: Vec<SessionConfigOption>,
    /// Verbatim `configOptions` JSON array, if the agent advertises config options.
    pub config_options_json: Option<String>,
    /// `promptCapabilities` advertised by the agent.
    pub prompt_capabilities: PromptCapabilities,
    /// Verbatim `_meta` object of the `session/new` (or `session/load`) response, if present.
    pub session_meta_json: Option<String>,
    /// `agentCapabilities.sessionCapabilities.systemPrompt.is_some()` (ADR 0015 §6.1).
    pub system_prompt_supported: bool,
    /// `true` when a configured system prompt was attached to `session/new` or `session/load`.
    pub system_prompt_applied: bool,
}

/// One attachment resolved from SQLite and the daemon's immutable attachment store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAttachment {
    /// `att_<uuid>` identifier referenced by inline prompt tokens.
    pub attachment_id: String,
    /// Sanitized display name.
    pub name: String,
    /// Sniffed MIME type.
    pub mime_type: String,
    /// Payload size in bytes.
    pub size_bytes: u64,
    /// Whether the payload is an inline-previewable image.
    pub is_image: bool,
    /// Absolute host path of the stored payload.
    pub host_path: PathBuf,
    /// Path as visible to the agent (host path or container path).
    pub agent_path: PathBuf,
}

/// Output of a non-prompting ACP capability probe ([`AcpSessionHandle::probe`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpProbeResult {
    /// Handshake and `session/new` metadata when session setup succeeded; `None` when the agent
    /// returned ACP `AUTH_REQUIRED` (`-32000`).
    pub init_info: Option<AcpInitInfo>,
    /// Typed `authMethods` advertised in `initialize`.
    pub auth_methods: Vec<AuthMethod>,
    /// Verbatim `authMethods` JSON array from `initialize`.
    pub auth_methods_json: String,
    /// `true` when `initialize` or `session/new` failed with ACP `AUTH_REQUIRED` (`-32000`).
    pub auth_required: bool,
    /// Structured error message from `AUTH_REQUIRED` (callers must redact before surfacing).
    pub auth_error: Option<String>,
    /// `true` when `session/close` was sent and acknowledged (only possible when the agent
    /// advertised `sessionCapabilities.close`).
    pub session_closed: bool,
}

impl AcpProbeResult {
    /// Returns the human-readable names of advertised ACP authentication methods.
    #[must_use]
    pub fn auth_method_names(&self) -> Vec<&str> {
        self.auth_methods
            .iter()
            .filter_map(|method| match method {
                AuthMethod::Agent(m) => Some(m.name.as_str()),
                AuthMethod::Terminal(m) => Some(m.name.as_str()),
                _ => None,
            })
            .collect()
    }
}

/// One flattened choice extracted from a select-type ACP [`SessionConfigOption`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSelectChoice {
    /// ACP `SessionConfigValueId`.
    pub id: String,
    /// Human-readable option label.
    pub name: String,
    /// Optional short description.
    pub description: String,
}

/// Finds the ACP config option representing the session's model selector.
///
/// Prefers `category == Model` per ACP spec; falls back to an uncategorized option whose
/// id is `"model"`.
#[must_use]
pub fn find_model_config_option(options: &[SessionConfigOption]) -> Option<&SessionConfigOption> {
    options
        .iter()
        .find(|o| o.category == Some(SessionConfigOptionCategory::Model))
        .or_else(|| {
            options
                .iter()
                .find(|o| o.category.is_none() && o.id.0.as_ref() == "model")
        })
}

/// Finds the ACP config option representing reasoning / thought effort.
///
/// Prefers `category == ThoughtLevel` per ACP spec; falls back to an uncategorized option
/// whose id is `"thought_level"`, `"reasoning_effort"`, or `"effort"`.
#[must_use]
pub fn find_effort_config_option(options: &[SessionConfigOption]) -> Option<&SessionConfigOption> {
    options
        .iter()
        .find(|o| o.category == Some(SessionConfigOptionCategory::ThoughtLevel))
        .or_else(|| {
            options.iter().find(|o| {
                o.category.is_none()
                    && matches!(
                        o.id.0.as_ref(),
                        "thought_level" | "reasoning_effort" | "effort"
                    )
            })
        })
}

/// Extracts `(current_value, flattened_choices)` from a select-kind [`SessionConfigOption`].
#[must_use]
pub fn extract_select_choices(
    option: &SessionConfigOption,
) -> Option<(String, Vec<AcpSelectChoice>)> {
    let SessionConfigKind::Select(select) = &option.kind else {
        return None;
    };
    let mut choices = Vec::new();
    match &select.options {
        SessionConfigSelectOptions::Ungrouped(items) => {
            for item in items {
                choices.push(AcpSelectChoice {
                    id: item.value.0.to_string(),
                    name: item.name.clone(),
                    description: item.description.clone().unwrap_or_default(),
                });
            }
        }
        SessionConfigSelectOptions::Grouped(groups) => {
            for group in groups {
                for item in &group.options {
                    choices.push(AcpSelectChoice {
                        id: item.value.0.to_string(),
                        name: item.name.clone(),
                        description: item.description.clone().unwrap_or_default(),
                    });
                }
            }
        }
        _ => {}
    }
    Some((select.current_value.0.to_string(), choices))
}

/// Extracts `(current_model_id, current_reasoning_effort)` from ACP `configOptions`.
#[must_use]
pub fn extract_model_and_effort(
    options: &[SessionConfigOption],
) -> (Option<String>, Option<String>) {
    let model = find_model_config_option(options)
        .and_then(extract_select_choices)
        .map(|(current, _)| current);
    let effort = find_effort_config_option(options)
        .and_then(extract_select_choices)
        .map(|(current, _)| current);
    (model, effort)
}

/// Maps ACP `configOptions` (`model` and `thought_level` select options) into a
/// [`CapabilityProbeOutcome`] attributed to `source`.
///
/// Returns `None` when neither a select-kind model option nor a select-kind effort option is
/// present.
///
/// When both model and effort options are present, the observed `thought_level` options are
/// attached to the currently selected model entry inside `models` and mirrored into
/// `efforts` / `default_reasoning_effort` with `active_model_id` populated, allowing
/// [`soramux_core::capability::merge_capability_outcome`] to merge per-model efforts cleanly
/// for both pre-session probes (`CAPABILITY_SOURCE_ACP_PROBE`) and live sessions
/// (`CAPABILITY_SOURCE_ACP_LIVE`).
#[must_use]
pub fn config_options_to_probe_outcome(
    options: &[SessionConfigOption],
    source: CapabilitySource,
) -> Option<CapabilityProbeOutcome> {
    let model_select = find_model_config_option(options).and_then(extract_select_choices);
    let effort_select = find_effort_config_option(options).and_then(extract_select_choices);
    if model_select.is_none() && effort_select.is_none() {
        return None;
    }

    let (default_reasoning_effort, efforts) = effort_select.map_or_else(
        || (String::new(), Vec::new()),
        |(current, choices)| {
            let efforts = choices
                .into_iter()
                .map(|c| EffortOption {
                    id: c.id,
                    name: c.name,
                    description: c.description,
                    ..Default::default()
                })
                .collect();
            (current, efforts)
        },
    );

    let (default_model_id, models) = model_select.map_or_else(
        || (String::new(), Vec::new()),
        |(current, choices)| {
            let models = choices
                .into_iter()
                .map(|c| {
                    let is_active = !current.is_empty() && c.id == current;
                    ModelOption {
                        id: c.id,
                        name: c.name,
                        description: c.description,
                        supported_efforts: if is_active {
                            efforts.clone()
                        } else {
                            Vec::new()
                        },
                        default_effort: if is_active {
                            default_reasoning_effort.clone()
                        } else {
                            String::new()
                        },
                        ..Default::default()
                    }
                })
                .collect();
            (current, models)
        },
    );

    let active_model_id = (!default_model_id.is_empty()).then(|| default_model_id.clone());

    Some(CapabilityProbeOutcome {
        models,
        default_model_id,
        efforts,
        default_reasoning_effort,
        active_model_id,
        supports_live_model_switch: true,
        source,
        auth_required: false,
        error_message: String::new(),
    })
}

/// Events emitted by an ACP connection, in arrival order.
#[derive(Debug)]
pub enum AcpClientEvent {
    /// One relayed `session/update`.
    Update(AcpUpdate),
    /// The agent asks for permission; resolve it with [`AcpPermissionPrompt::resolve`].
    PermissionRequested(AcpPermissionPrompt),
    /// The connection ended (agent exit, transport error, or shutdown).
    Disconnected {
        /// Error description if the connection failed rather than closing cleanly.
        error: Option<String>,
    },
}

/// One option of a permission prompt (ACP `PermissionOption`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpPermissionOption {
    /// ACP `optionId`.
    pub option_id: String,
    /// Human-readable label.
    pub name: String,
    /// ACP `kind`: `allow_once`, `allow_always`, `reject_once` or `reject_always`.
    pub kind: String,
}

/// The daemon's answer to a permission prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpPermissionDecision {
    /// The user chose this `option_id`.
    Selected(String),
    /// The prompt was dismissed / the turn was cancelled.
    Cancelled,
}

/// A pending ACP `session/request_permission`. Dropping it answers `cancelled`.
#[derive(Debug)]
pub struct AcpPermissionPrompt {
    /// soramux session id.
    pub session_id: String,
    /// ACP session id the request belongs to.
    pub acp_session_id: String,
    /// Verbatim ACP `toolCall` JSON.
    pub tool_call_json: String,
    /// Options offered by the agent.
    pub options: Vec<AcpPermissionOption>,
    reply: oneshot::Sender<AcpPermissionDecision>,
}

impl AcpPermissionPrompt {
    pub(crate) fn new(
        session_id: String,
        acp_session_id: String,
        tool_call_json: String,
        options: Vec<AcpPermissionOption>,
        reply: oneshot::Sender<AcpPermissionDecision>,
    ) -> Self {
        Self {
            session_id,
            acp_session_id,
            tool_call_json,
            options,
            reply,
        }
    }

    /// Sends the decision to the agent.
    ///
    /// # Errors
    /// [`RuntimeError::InvalidSpec`] if the selected option was not offered (the prompt is
    /// returned unchanged inside the error path is not possible, so validate first with
    /// [`Self::has_option`]); [`RuntimeError::ConnectionClosed`] if the request is gone
    /// (connection closed or turn cancelled).
    pub fn resolve(self, decision: AcpPermissionDecision) -> Result<(), RuntimeError> {
        if let AcpPermissionDecision::Selected(id) = &decision
            && !self.has_option(id)
        {
            return Err(RuntimeError::InvalidSpec(format!(
                "permission option `{id}` was not offered"
            )));
        }
        self.reply
            .send(decision)
            .map_err(|_| RuntimeError::ConnectionClosed)
    }

    /// Whether `option_id` is one of the offered options.
    #[must_use]
    pub fn has_option(&self, option_id: &str) -> bool {
        self.options.iter().any(|o| o.option_id == option_id)
    }
}

/// `session/update` decoded only as far as routing needs; `update` stays raw JSON so it is
/// relayed verbatim (ADR 0006: never re-model ACP payloads).
#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcNotification)]
#[notification(method = "session/update")]
struct RawSessionUpdate {
    #[serde(rename = "sessionId")]
    session_id: String,
    update: serde_json::Value,
    #[serde(flatten)]
    rest: serde_json::Map<String, serde_json::Value>,
}

/// Per-connection client state shared by the SDK handlers.
#[derive(Debug)]
struct ClientState {
    session_id: String,
    working_dir: PathBuf,
    agent_root: Option<PathBuf>,
    probe_only: bool,
    events: mpsc::UnboundedSender<AcpClientEvent>,
    next_index: AtomicU64,
    /// Bumped on every `session/cancel`; pending permission prompts resolve as cancelled.
    cancel_gen: watch::Sender<u64>,
    terminals: TerminalManager,
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Maps a runtime error to the JSON-RPC error sent back to the agent.
fn rpc_error(err: &RuntimeError) -> agent_client_protocol::Error {
    let code = match err {
        RuntimeError::NotFound(_) => ErrorCode::RESOURCE_NOT_FOUND,
        RuntimeError::PathEscape { .. } | RuntimeError::InvalidSpec(_) => ErrorCode::INVALID_PARAMS,
        _ => ErrorCode::INTERNAL_ERROR,
    };
    agent_client_protocol::Error::new(code, err.to_string())
}

fn respond_result<T>(
    responder: Responder<T>,
    result: Result<T, RuntimeError>,
) -> Result<(), agent_client_protocol::Error>
where
    T: agent_client_protocol::JsonRpcResponse,
{
    match result {
        Ok(response) => responder.respond(response),
        Err(err) => {
            tracing::debug!(error = %err, "ACP client request rejected");
            responder.respond_with_error(rpc_error(&err))
        }
    }
}

fn kind_str(kind: PermissionOptionKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

impl ClientState {
    /// Maps an agent-visible path (under `agent_root`, e.g. `/workspace/src/x.rs`) onto the
    /// host worktree; other paths are returned unchanged and confined as usual.
    fn host_path(&self, requested: &Path) -> PathBuf {
        match &self.agent_root {
            Some(agent_root) => match requested.strip_prefix(agent_root) {
                Ok(rel) => self.working_dir.join(rel),
                Err(_) => requested.to_path_buf(),
            },
            None => requested.to_path_buf(),
        }
    }

    fn on_session_update(&self, notification: &RawSessionUpdate) {
        let kind = notification
            .update
            .get("sessionUpdate")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let update = AcpUpdate {
            session_id: self.session_id.clone(),
            index: self.next_index.fetch_add(1, Ordering::Relaxed),
            kind,
            update_json: notification.update.to_string(),
            acp_protocol_version: u32::from(ACP_PROTOCOL_VERSION),
            unix_ms: now_ms(),
            ..Default::default()
        };
        if self.events.send(AcpClientEvent::Update(update)).is_err() {
            tracing::debug!(session_id = %self.session_id, "ACP update dropped: no receiver");
        }
    }

    fn probe_disabled_error() -> agent_client_protocol::Error {
        agent_client_protocol::Error::new(
            ErrorCode::METHOD_NOT_FOUND,
            "client capability disabled in ACP probe-only mode",
        )
    }

    fn on_request_permission(
        &self,
        request: &RequestPermissionRequest,
        responder: Responder<RequestPermissionResponse>,
        cx: &ConnectionTo<Agent>,
    ) -> Result<(), agent_client_protocol::Error> {
        if self.probe_only {
            return responder.respond(RequestPermissionResponse::new(
                RequestPermissionOutcome::Cancelled,
            ));
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        let prompt = AcpPermissionPrompt {
            session_id: self.session_id.clone(),
            acp_session_id: request.session_id.0.to_string(),
            tool_call_json: serde_json::to_string(&request.tool_call)?,
            options: request
                .options
                .iter()
                .map(|o| AcpPermissionOption {
                    option_id: o.option_id.0.to_string(),
                    name: o.name.clone(),
                    kind: kind_str(o.kind),
                })
                .collect(),
            reply: reply_tx,
        };
        let offered: Vec<String> = prompt.options.iter().map(|o| o.option_id.clone()).collect();
        let mut cancel = self.cancel_gen.subscribe();
        cancel.mark_unchanged();
        if self
            .events
            .send(AcpClientEvent::PermissionRequested(prompt))
            .is_err()
        {
            return responder.respond(RequestPermissionResponse::new(
                RequestPermissionOutcome::Cancelled,
            ));
        }
        // Waiting on the human must not hold the dispatch loop.
        cx.spawn(async move {
            let decision = tokio::select! {
                decision = reply_rx => decision.unwrap_or(AcpPermissionDecision::Cancelled),
                _ = cancel.changed() => AcpPermissionDecision::Cancelled,
            };
            let outcome = match decision {
                AcpPermissionDecision::Selected(id) if offered.contains(&id) => {
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id))
                }
                AcpPermissionDecision::Selected(id) => {
                    tracing::warn!(option_id = %id, "unknown permission option; cancelling");
                    RequestPermissionOutcome::Cancelled
                }
                AcpPermissionDecision::Cancelled => RequestPermissionOutcome::Cancelled,
            };
            responder.respond(RequestPermissionResponse::new(outcome))
        })
    }

    async fn on_read_text_file(
        &self,
        request: ReadTextFileRequest,
        responder: Responder<ReadTextFileResponse>,
    ) -> Result<(), agent_client_protocol::Error> {
        if self.probe_only {
            return responder.respond_with_error(Self::probe_disabled_error());
        }
        let result = read_text_file_confined(
            &self.working_dir,
            &self.host_path(&request.path),
            request.line,
            request.limit,
        )
        .await
        .map(ReadTextFileResponse::new);
        respond_result(responder, result)
    }

    async fn on_write_text_file(
        &self,
        request: WriteTextFileRequest,
        responder: Responder<WriteTextFileResponse>,
    ) -> Result<(), agent_client_protocol::Error> {
        if self.probe_only {
            return responder.respond_with_error(Self::probe_disabled_error());
        }
        let path = self.host_path(&request.path);
        let result = write_text_file_confined(&self.working_dir, &path, request.content)
            .await
            .map(|()| WriteTextFileResponse::new());
        respond_result(responder, result)
    }

    async fn on_create_terminal(
        &self,
        request: CreateTerminalRequest,
        responder: Responder<CreateTerminalResponse>,
    ) -> Result<(), agent_client_protocol::Error> {
        if self.probe_only {
            return responder.respond_with_error(Self::probe_disabled_error());
        }
        let env = request.env.into_iter().map(|v| (v.name, v.value)).collect();
        let result = self
            .terminals
            .create(
                request.command,
                request.args,
                env,
                request.cwd.map(|cwd| self.host_path(&cwd)),
                request.output_byte_limit,
            )
            .await
            .map(CreateTerminalResponse::new);
        respond_result(responder, result)
    }

    fn on_terminal_output(
        &self,
        request: &TerminalOutputRequest,
        responder: Responder<TerminalOutputResponse>,
    ) -> Result<(), agent_client_protocol::Error> {
        if self.probe_only {
            return responder.respond_with_error(Self::probe_disabled_error());
        }
        let result = self.terminals.output(&request.terminal_id.0).map(|snap| {
            TerminalOutputResponse::new(snap.output, snap.truncated)
                .exit_status(snap.exit.map(to_acp_exit))
        });
        respond_result(responder, result)
    }

    fn on_wait_for_terminal_exit(
        &self,
        request: &WaitForTerminalExitRequest,
        responder: Responder<WaitForTerminalExitResponse>,
        cx: &ConnectionTo<Agent>,
    ) -> Result<(), agent_client_protocol::Error> {
        if self.probe_only {
            return responder.respond_with_error(Self::probe_disabled_error());
        }
        match self.terminals.wait_for_exit(&request.terminal_id.0) {
            Err(err) => respond_result(responder, Err(err)),
            Ok(wait) => cx.spawn(async move {
                let result = wait
                    .await
                    .map(|info| WaitForTerminalExitResponse::new(to_acp_exit(info)));
                respond_result(responder, result)
            }),
        }
    }

    fn on_kill_terminal(
        &self,
        request: &KillTerminalRequest,
        responder: Responder<KillTerminalResponse>,
    ) -> Result<(), agent_client_protocol::Error> {
        if self.probe_only {
            return responder.respond_with_error(Self::probe_disabled_error());
        }
        let result = self
            .terminals
            .kill(&request.terminal_id.0)
            .map(|()| KillTerminalResponse::new());
        respond_result(responder, result)
    }

    fn on_release_terminal(
        &self,
        request: &ReleaseTerminalRequest,
        responder: Responder<ReleaseTerminalResponse>,
    ) -> Result<(), agent_client_protocol::Error> {
        if self.probe_only {
            return responder.respond_with_error(Self::probe_disabled_error());
        }
        let result = self
            .terminals
            .release(&request.terminal_id.0)
            .map(|()| ReleaseTerminalResponse::new());
        respond_result(responder, result)
    }
}

fn to_acp_exit(info: terminal::ExitInfo) -> TerminalExitStatus {
    TerminalExitStatus::new()
        .exit_code(info.exit_code)
        .signal(info.signal)
}

/// A live ACP-compatible session over one agent process (official ACP SDK or a built-in direct
/// CLI protocol bridge per ADR 0022). All methods take `&self` and the handle is `Send + Sync`,
/// so it can be owned by an actor.
#[derive(Debug)]
pub struct AcpSessionHandle {
    backend: AcpBackend,
}

#[derive(Debug)]
enum AcpBackend {
    Native(NativeAcpHandle),
    Codex(crate::direct::codex::CodexAppServerHandle),
    Claude(crate::direct::claude::ClaudeStreamJsonHandle),
}

#[derive(Debug)]
struct NativeAcpHandle {
    cx: ConnectionTo<Agent>,
    acp_session_id: SessionId,
    close_session_supported: bool,
    prompt_capabilities: PromptCapabilities,
    state: Arc<ClientState>,
    shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl AcpSessionHandle {
    /// Spawns the underlying `agent-client-protocol` client task and returns an uninitialized
    /// handle before `initialize` / `session/new`.
    #[expect(
        clippy::too_many_lines,
        reason = "one handler registration per ACP client method keeps the method table in one place"
    )]
    async fn start_connection<W, R>(
        writer: W,
        reader: R,
        config: &AcpSessionConfig,
    ) -> Result<(NativeAcpHandle, mpsc::UnboundedReceiver<AcpClientEvent>), RuntimeError>
    where
        W: AsyncWrite + Send + Unpin + 'static,
        R: AsyncRead + Send + Unpin + 'static,
    {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let state = Arc::new(ClientState {
            session_id: config.session_id.clone(),
            working_dir: config.working_dir.clone(),
            agent_root: config.agent_root.clone(),
            probe_only: config.probe_only,
            events: events_tx.clone(),
            next_index: AtomicU64::new(config.first_index),
            cancel_gen: watch::Sender::new(0),
            terminals: TerminalManager::new(
                config.working_dir.clone(),
                config.helper_env.clone(),
                config.helper_exec.clone(),
            ),
        });

        let (cx_tx, cx_rx) = oneshot::channel::<ConnectionTo<Agent>>();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let transport = ByteStreams::new(writer.compat_write(), reader.compat());
        let s1 = Arc::clone(&state);
        let s2 = Arc::clone(&state);
        let s3 = Arc::clone(&state);
        let s4 = Arc::clone(&state);
        let s5 = Arc::clone(&state);
        let s6 = Arc::clone(&state);
        let s7 = Arc::clone(&state);
        let s8 = Arc::clone(&state);
        let s9 = Arc::clone(&state);
        let client = Client
            .v1()
            .name("soramuxd")
            .on_receive_notification(
                async move |n: RawSessionUpdate, _cx| {
                    s1.on_session_update(&n);
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |req: RequestPermissionRequest, responder, cx| {
                    s2.on_request_permission(&req, responder, &cx)
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: ReadTextFileRequest, responder, _cx| {
                    s3.on_read_text_file(req, responder).await
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: WriteTextFileRequest, responder, _cx| {
                    s4.on_write_text_file(req, responder).await
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: CreateTerminalRequest, responder, _cx| {
                    s5.on_create_terminal(req, responder).await
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: TerminalOutputRequest, responder, _cx| {
                    s6.on_terminal_output(&req, responder)
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: WaitForTerminalExitRequest, responder, cx| {
                    s7.on_wait_for_terminal_exit(&req, responder, &cx)
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: KillTerminalRequest, responder, _cx| {
                    s8.on_kill_terminal(&req, responder)
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: ReleaseTerminalRequest, responder, _cx| {
                    s9.on_release_terminal(&req, responder)
                },
                agent_client_protocol::on_receive_request!(),
            );
        let task_state = Arc::clone(&state);
        let task = tokio::spawn(async move {
            let result = client
                .connect_with(transport, async move |cx: ConnectionTo<Agent>| {
                    // The receiver only disappears if `connect` was abandoned.
                    let _ = cx_tx.send(cx.clone());
                    tokio::select! {
                        _ = shutdown_rx => {}
                        () = cx.incoming_closed() => {}
                    }
                    Ok(())
                })
                .await;
            task_state.terminals.release_all();
            let error = result.err().map(|e| e.to_string());
            if let Some(error) = &error {
                tracing::warn!(session_id = %task_state.session_id, %error, "ACP connection failed");
            }
            // The daemon may already have dropped the receiver during shutdown.
            let _ = events_tx.send(AcpClientEvent::Disconnected { error });
        });

        let Ok(cx) = cx_rx.await else {
            // `connect_with` failed before running the main function; surface the reason.
            return Err(match task.await {
                Ok(()) => RuntimeError::ConnectionClosed,
                Err(e) => RuntimeError::io("ACP connection task", std::io::Error::other(e)),
            });
        };

        Ok((
            NativeAcpHandle {
                cx,
                acp_session_id: SessionId::new(""),
                close_session_supported: false,
                prompt_capabilities: PromptCapabilities::default(),
                state,
                shutdown_tx: Mutex::new(Some(shutdown_tx)),
                task: Mutex::new(Some(task)),
            },
            events_rx,
        ))
    }

    /// Opens the ACP connection over `writer` (agent stdin) / `reader` (agent stdout), dispatching
    /// to either the official `agent-client-protocol` SDK (`NativeAcp`) or a built-in direct CLI
    /// bridge (`CodexAppServer`, `ClaudeStreamJson` — ADR 0022).
    ///
    /// # Errors
    /// [`RuntimeError::AcpAuthRequired`] if the agent needs a login,
    /// [`RuntimeError::Acp`] for other agent errors, [`RuntimeError::ConnectionClosed`] if the
    /// agent exits, or [`RuntimeError::InvalidSpec`] for a protocol-version mismatch.
    pub async fn connect<W, R>(
        writer: W,
        reader: R,
        config: AcpSessionConfig,
    ) -> Result<(Self, AcpInitInfo, mpsc::UnboundedReceiver<AcpClientEvent>), RuntimeError>
    where
        W: AsyncWrite + Send + Unpin + 'static,
        R: AsyncRead + Send + Unpin + 'static,
    {
        match config.flavor {
            AcpTransportFlavor::NativeAcp => {
                let (mut handle, events_rx) =
                    Self::start_connection(writer, reader, &config).await?;
                let init = match handle.handshake_initialize(&config).await {
                    Ok(init) => init,
                    Err(err) => {
                        handle.shutdown().await;
                        return Err(err);
                    }
                };
                match handle.handshake_session(&config, init).await {
                    Ok((acp_session_id, info)) => {
                        handle.acp_session_id = acp_session_id;
                        handle.close_session_supported = info.close_session_supported;
                        handle.prompt_capabilities = info.prompt_capabilities;
                        Ok((
                            Self {
                                backend: AcpBackend::Native(handle),
                            },
                            info,
                            events_rx,
                        ))
                    }
                    Err(err) => {
                        handle.shutdown().await;
                        Err(err)
                    }
                }
            }
            AcpTransportFlavor::CodexAppServer => {
                let (handle, info, events_rx) =
                    crate::direct::codex::CodexAppServerHandle::connect(writer, reader, config)
                        .await?;
                Ok((
                    Self {
                        backend: AcpBackend::Codex(handle),
                    },
                    info,
                    events_rx,
                ))
            }
            AcpTransportFlavor::ClaudeStreamJson => {
                let (handle, info, events_rx) =
                    crate::direct::claude::ClaudeStreamJsonHandle::connect(writer, reader, &config);
                Ok((
                    Self {
                        backend: AcpBackend::Claude(handle),
                    },
                    info,
                    events_rx,
                ))
            }
        }
    }

    /// Runs a non-prompting capability probe using the specified wire protocol flavor.
    ///
    /// # Errors
    /// Same as [`Self::probe`].
    pub async fn probe_with_flavor<W, R>(
        writer: W,
        reader: R,
        working_dir: impl Into<PathBuf>,
        flavor: AcpTransportFlavor,
    ) -> Result<AcpProbeResult, RuntimeError>
    where
        W: AsyncWrite + Send + Unpin + 'static,
        R: AsyncRead + Send + Unpin + 'static,
    {
        if flavor == AcpTransportFlavor::NativeAcp {
            return Self::probe(writer, reader, working_dir).await;
        }
        let mut config = AcpSessionConfig::probe_only("probe", working_dir);
        config.flavor = flavor;
        match Self::connect(writer, reader, config).await {
            Ok((handle, info, _events)) => {
                handle.shutdown().await;
                Ok(AcpProbeResult {
                    auth_methods: info.auth_methods.clone(),
                    auth_methods_json: info.auth_methods_json.clone(),
                    init_info: Some(info),
                    auth_required: false,
                    auth_error: None,
                    session_closed: false,
                })
            }
            Err(RuntimeError::AcpAuthRequired(msg)) => Ok(AcpProbeResult {
                init_info: None,
                auth_methods: Vec::new(),
                auth_methods_json: "[]".to_owned(),
                auth_required: true,
                auth_error: Some(msg),
                session_closed: false,
            }),
            Err(err) => Err(err),
        }
    }

    /// Runs a non-prompting ACP capability probe over `writer` / `reader`
    /// (docs/architecture/agent-capability-discovery.md §3.2, §7.3).
    ///
    /// Advertises `fs.readTextFile = false`, `fs.writeTextFile = false`, `terminal = false`,
    /// runs `initialize` -> `session/new` with `mcp_servers = []`, captures `configOptions`
    /// and `authMethods` / `AUTH_REQUIRED` errors, sends `session/close` **only if** the agent
    /// advertised `sessionCapabilities.close`, and shuts down cleanly without ever sending
    /// `session/prompt`.
    ///
    /// # Errors
    /// [`RuntimeError::Acp`] for non-auth agent errors, [`RuntimeError::ConnectionClosed`] if
    /// the agent exits unexpectedly, or [`RuntimeError::InvalidSpec`] for a protocol mismatch.
    /// Structured ACP `AUTH_REQUIRED` (`-32000`) responses are returned in
    /// [`AcpProbeResult::auth_required`] alongside `authMethods` from `initialize`.
    pub async fn probe<W, R>(
        writer: W,
        reader: R,
        working_dir: impl Into<PathBuf>,
    ) -> Result<AcpProbeResult, RuntimeError>
    where
        W: AsyncWrite + Send + Unpin + 'static,
        R: AsyncRead + Send + Unpin + 'static,
    {
        let config = AcpSessionConfig::probe_only("probe", working_dir);
        let (mut handle, _events_rx) = Self::start_connection(writer, reader, &config).await?;

        let init = match handle.handshake_initialize(&config).await {
            Ok(init) => init,
            Err(RuntimeError::AcpAuthRequired(msg)) => {
                handle.shutdown().await;
                return Ok(AcpProbeResult {
                    init_info: None,
                    auth_methods: Vec::new(),
                    auth_methods_json: "[]".to_owned(),
                    auth_required: true,
                    auth_error: Some(msg),
                    session_closed: false,
                });
            }
            Err(err) => {
                handle.shutdown().await;
                return Err(err);
            }
        };

        let auth_methods = init.auth_methods.clone();
        let auth_methods_json = serde_json::to_string(&auth_methods)
            .map_err(|e| RuntimeError::InvalidSpec(format!("auth methods: {e}")))?;

        let (acp_session_id, info) = match handle.handshake_session(&config, init).await {
            Ok(pair) => pair,
            Err(RuntimeError::AcpAuthRequired(msg)) => {
                handle.shutdown().await;
                return Ok(AcpProbeResult {
                    init_info: None,
                    auth_methods,
                    auth_methods_json,
                    auth_required: true,
                    auth_error: Some(msg),
                    session_closed: false,
                });
            }
            Err(err) => {
                handle.shutdown().await;
                return Err(err);
            }
        };

        handle.acp_session_id = acp_session_id;
        handle.close_session_supported = info.close_session_supported;

        let mut session_closed = false;
        if info.close_session_supported {
            match tokio::time::timeout(PROBE_CLOSE_TIMEOUT, handle.close_session()).await {
                Ok(Ok(())) => session_closed = true,
                Ok(Err(err)) => {
                    tracing::debug!(error = %err, "ACP probe session/close failed");
                }
                Err(_) => {
                    tracing::debug!("ACP probe session/close timed out");
                }
            }
        }

        handle.shutdown().await;

        Ok(AcpProbeResult {
            init_info: Some(info),
            auth_methods,
            auth_methods_json,
            auth_required: false,
            auth_error: None,
            session_closed,
        })
    }

    /// The ACP session id (or Codex thread id / Claude session id for direct CLI bridges).
    #[must_use]
    pub fn acp_session_id(&self) -> &str {
        match &self.backend {
            AcpBackend::Native(h) => &h.acp_session_id.0,
            AcpBackend::Codex(h) => h.acp_session_id(),
            AcpBackend::Claude(h) => h.acp_session_id(),
        }
    }

    /// Whether the agent advertised `promptCapabilities.image`.
    #[must_use]
    pub const fn prompt_image_supported(&self) -> bool {
        match &self.backend {
            AcpBackend::Native(h) => h.prompt_capabilities.image,
            AcpBackend::Codex(h) => h.prompt_image_supported(),
            AcpBackend::Claude(_) => true,
        }
    }

    /// Whether the agent advertised `promptCapabilities.audio`.
    #[must_use]
    pub const fn prompt_audio_supported(&self) -> bool {
        match &self.backend {
            AcpBackend::Native(h) => h.prompt_capabilities.audio,
            AcpBackend::Codex(h) => h.prompt_audio_supported(),
            AcpBackend::Claude(_) => false,
        }
    }

    /// Whether the agent advertised `promptCapabilities.embeddedContext`.
    #[must_use]
    pub const fn prompt_embedded_context_supported(&self) -> bool {
        match &self.backend {
            AcpBackend::Native(h) => h.prompt_capabilities.embedded_context,
            AcpBackend::Codex(h) => h.prompt_embedded_context_supported(),
            AcpBackend::Claude(_) => false,
        }
    }

    /// Whether the agent advertised `sessionCapabilities.close` during `initialize`.
    #[must_use]
    pub const fn close_session_supported(&self) -> bool {
        match &self.backend {
            AcpBackend::Native(h) => h.close_session_supported,
            AcpBackend::Codex(_) | AcpBackend::Claude(_) => false,
        }
    }

    /// Sends `session/close` for this session.
    ///
    /// # Errors
    /// Agent errors or [`RuntimeError::ConnectionClosed`].
    pub async fn close_session(&self) -> Result<(), RuntimeError> {
        match &self.backend {
            AcpBackend::Native(h) => h.close_session().await,
            AcpBackend::Codex(_) | AcpBackend::Claude(_) => Ok(()),
        }
    }

    /// Sends `session/close` only if the agent advertised `sessionCapabilities.close`.
    /// Returns `Ok(true)` if `session/close` was sent and succeeded, `Ok(false)` if unsupported.
    ///
    /// # Errors
    /// Agent errors or [`RuntimeError::ConnectionClosed`] when `session/close` is supported
    /// and fails.
    pub async fn close_if_supported(&self) -> Result<bool, RuntimeError> {
        match &self.backend {
            AcpBackend::Native(h) => h.close_if_supported().await,
            AcpBackend::Codex(_) | AcpBackend::Claude(_) => Ok(false),
        }
    }

    /// Sends `session/prompt` and waits for the turn to end.
    ///
    /// # Errors
    /// Same as [`Self::prompt_with_attachments`].
    pub async fn prompt(
        &self,
        request: &SendPromptRequest,
    ) -> Result<PromptTurnEnded, RuntimeError> {
        self.prompt_with_attachments(request, &[]).await
    }

    /// Sends a prompt turn with resolved attachments and waits for the turn to end.
    ///
    /// # Errors
    /// Invalid prompt, path escape, I/O error, or [`RuntimeError::ConnectionClosed`].
    pub async fn prompt_with_attachments(
        &self,
        request: &SendPromptRequest,
        attachments: &[ResolvedAttachment],
    ) -> Result<PromptTurnEnded, RuntimeError> {
        match &self.backend {
            AcpBackend::Native(h) => h.prompt_with_attachments(request, attachments).await,
            AcpBackend::Codex(h) => h.prompt_with_attachments(request, attachments).await,
            AcpBackend::Claude(h) => h.prompt_with_attachments(request, attachments).await,
        }
    }

    /// Reserves `count` contiguous transcript indices for daemon-emitted updates.
    #[must_use]
    pub fn reserve_transcript_indices(&self, count: usize) -> u64 {
        match &self.backend {
            AcpBackend::Native(h) => h.reserve_transcript_indices(count),
            AcpBackend::Codex(h) => h.reserve_transcript_indices(count),
            AcpBackend::Claude(h) => h.reserve_transcript_indices(count),
        }
    }

    /// Sends `session/cancel` (or direct CLI interrupt) and cancels pending permission prompts.
    ///
    /// # Errors
    /// [`RuntimeError::ConnectionClosed`] if the agent is gone.
    pub fn cancel(&self) -> Result<(), RuntimeError> {
        match &self.backend {
            AcpBackend::Native(h) => h.cancel(),
            AcpBackend::Codex(h) => {
                h.cancel();
                Ok(())
            }
            AcpBackend::Claude(h) => {
                h.cancel();
                Ok(())
            }
        }
    }

    /// Calls `session/set_mode` (or updates mode on the direct CLI bridge).
    ///
    /// # Errors
    /// Agent errors (unknown mode id) or [`RuntimeError::ConnectionClosed`].
    pub async fn set_mode(&self, mode_id: &str) -> Result<(), RuntimeError> {
        match &self.backend {
            AcpBackend::Native(h) => h.set_mode(mode_id).await,
            AcpBackend::Codex(h) => h.set_mode(mode_id),
            AcpBackend::Claude(h) => h.set_mode(mode_id).await,
        }
    }

    /// Calls `session/set_config_option` (or updates model/effort on the direct CLI bridge).
    ///
    /// # Errors
    /// Agent errors (unknown config id or invalid value) or [`RuntimeError::ConnectionClosed`].
    pub async fn set_config_option(
        &self,
        config_id: &str,
        value_id: &str,
    ) -> Result<Vec<SessionConfigOption>, RuntimeError> {
        match &self.backend {
            AcpBackend::Native(h) => h.set_config_option(config_id, value_id).await,
            AcpBackend::Codex(h) => h.set_config_option(config_id, value_id),
            AcpBackend::Claude(h) => h.set_config_option(config_id, value_id).await,
        }
    }

    /// Closes the connection and waits briefly for the I/O task. Idempotent.
    pub async fn shutdown(&self) {
        match &self.backend {
            AcpBackend::Native(h) => h.shutdown().await,
            AcpBackend::Codex(h) => h.shutdown().await,
            AcpBackend::Claude(h) => h.shutdown().await,
        }
    }
}

impl NativeAcpHandle {
    async fn handshake_initialize(
        &self,
        config: &AcpSessionConfig,
    ) -> Result<InitializeResponse, RuntimeError> {
        let client_capabilities = if config.probe_only {
            ClientCapabilities::new()
                .fs(FileSystemCapabilities::new()
                    .read_text_file(false)
                    .write_text_file(false))
                .terminal(false)
        } else {
            ClientCapabilities::new()
                .fs(FileSystemCapabilities::new()
                    .read_text_file(true)
                    .write_text_file(true))
                .terminal(true)
        };
        let init = self
            .cx
            .send_request(
                InitializeRequest::new(ProtocolVersion::V1)
                    .client_capabilities(client_capabilities)
                    .client_info(Implementation::new(
                        config.client_name.clone(),
                        config.client_version.clone(),
                    )),
            )
            .block_task()
            .await?;
        if init.protocol_version != ProtocolVersion::V1 {
            return Err(RuntimeError::InvalidSpec(format!(
                "agent negotiated unsupported ACP protocol version {:?}",
                init.protocol_version
            )));
        }
        Ok(init)
    }

    async fn handshake_session(
        &self,
        config: &AcpSessionConfig,
        init: InitializeResponse,
    ) -> Result<(SessionId, AcpInitInfo), RuntimeError> {
        let load_session_supported = init.agent_capabilities.load_session;
        let close_session_supported = init.agent_capabilities.session_capabilities.close.is_some();
        let cwd = config.agent_root.as_ref().unwrap_or(&config.working_dir);
        let mcp_servers = if config.probe_only {
            Vec::new()
        } else {
            config.mcp_servers.clone()
        };
        let system_prompt_supported = init
            .agent_capabilities
            .session_capabilities
            .system_prompt
            .is_some();
        // Probe-only sessions never attach a system prompt, even if one was configured
        // (ADR 0015 §6.1).
        let system_prompt = (system_prompt_supported && !config.probe_only)
            .then_some(config.system_prompt.as_deref())
            .flatten()
            .map(|text| SystemPrompt::new(vec![ContentBlock::from(text)]));
        let system_prompt_applied = system_prompt.is_some();

        let (acp_session_id, modes, config_options, session_meta, resumed) =
            match &config.resume_acp_session_id {
                Some(id) if !config.probe_only && load_session_supported => {
                    let id = SessionId::new(id.as_str());
                    let request = LoadSessionRequest::new(id.clone(), cwd.clone())
                        .mcp_servers(mcp_servers)
                        .system_prompt(system_prompt);
                    let resp = self.cx.send_request(request).block_task().await?;
                    (id, resp.modes, resp.config_options, resp.meta, true)
                }
                _ => {
                    let request = NewSessionRequest::new(cwd.clone())
                        .mcp_servers(mcp_servers)
                        .system_prompt(system_prompt);
                    let resp = self.cx.send_request(request).block_task().await?;
                    (
                        resp.session_id,
                        resp.modes,
                        resp.config_options,
                        resp.meta,
                        false,
                    )
                }
            };

        let config_options_json = config_options
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| RuntimeError::InvalidSpec(format!("config_options: {e}")))?;

        let auth_methods_json = serde_json::to_string(&init.auth_methods)
            .map_err(|e| RuntimeError::InvalidSpec(format!("auth methods: {e}")))?;

        let info = AcpInitInfo {
            protocol_version: ACP_PROTOCOL_VERSION,
            agent_name: init.agent_info.as_ref().map(|i| i.name.clone()),
            agent_version: init.agent_info.as_ref().map(|i| i.version.clone()),
            load_session_supported,
            close_session_supported,
            auth_methods: init.auth_methods,
            auth_methods_json,
            acp_session_id: acp_session_id.0.to_string(),
            resumed,
            modes_json: modes
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| RuntimeError::InvalidSpec(format!("modes: {e}")))?,
            current_mode_id: modes.as_ref().map(|m| m.current_mode_id.0.to_string()),
            config_options: config_options.unwrap_or_default(),
            config_options_json,
            prompt_capabilities: PromptCapabilities {
                image: init.agent_capabilities.prompt_capabilities.image,
                audio: init.agent_capabilities.prompt_capabilities.audio,
                embedded_context: init.agent_capabilities.prompt_capabilities.embedded_context,
            },
            session_meta_json: session_meta
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| RuntimeError::InvalidSpec(format!("session _meta: {e}")))?,
            system_prompt_supported,
            system_prompt_applied,
        };
        Ok((acp_session_id, info))
    }

    /// Calls `session/close` for this session.
    ///
    /// # Errors
    /// Agent errors or [`RuntimeError::ConnectionClosed`].
    async fn close_session(&self) -> Result<(), RuntimeError> {
        self.cx
            .send_request(CloseSessionRequest::new(self.acp_session_id.clone()))
            .block_task()
            .await
            .map(|_| ())
            .map_err(RuntimeError::from)
    }

    /// Sends `session/close` only if the agent advertised `sessionCapabilities.close`.
    /// Returns `Ok(true)` if `session/close` was sent and succeeded, `Ok(false)` if unsupported.
    ///
    /// # Errors
    /// Agent errors or [`RuntimeError::ConnectionClosed`] when `session/close` is supported
    /// and fails.
    pub async fn close_if_supported(&self) -> Result<bool, RuntimeError> {
        if !self.close_session_supported {
            return Ok(false);
        }
        self.close_session().await.map(|()| true)
    }

    /// Sends `session/prompt` with resolved attachments and waits for the turn to end.
    ///
    /// `content_json` remains a verbatim override. Otherwise the text block is enriched with a
    /// `<soramux_context>` metadata block and `[Attached …]` path lines, images are inlined as
    /// base64 `ImageContent` when the agent advertised `promptCapabilities.image`, and other
    /// attachments are sent as `ResourceLink`s to their agent-visible paths.
    ///
    /// # Errors
    /// [`RuntimeError::InvalidSpec`] for malformed `content_json`, an empty prompt, or when
    /// called on a probe-only handle; [`RuntimeError::PathEscape`] for resource paths outside
    /// the worktree; [`RuntimeError::ConnectionClosed`] if the agent is gone; [`RuntimeError::Io`]
    /// when an attachment payload cannot be read.
    async fn prompt_with_attachments(
        &self,
        request: &SendPromptRequest,
        attachments: &[ResolvedAttachment],
    ) -> Result<PromptTurnEnded, RuntimeError> {
        if self.state.probe_only {
            return Err(RuntimeError::InvalidSpec(
                "session/prompt is disabled in ACP probe-only mode".to_owned(),
            ));
        }
        let blocks = self.prompt_blocks(request, attachments).await?;
        let response = self
            .cx
            .send_request(PromptRequest::new(self.acp_session_id.clone(), blocks))
            .block_task()
            .await;
        let mut turn = PromptTurnEnded {
            session_id: self.state.session_id.clone(),
            ..Default::default()
        };
        match response {
            Ok(resp) => turn.stop_reason = map_stop_reason(resp.stop_reason).into(),
            Err(err) => match RuntimeError::from(err) {
                RuntimeError::ConnectionClosed => return Err(RuntimeError::ConnectionClosed),
                other => {
                    turn.stop_reason = PromptStopReason::PROMPT_STOP_REASON_ERROR.into();
                    turn.error_message = other.to_string();
                }
            },
        }
        turn.unix_ms = now_ms();
        Ok(turn)
    }

    async fn prompt_blocks(
        &self,
        request: &SendPromptRequest,
        attachments: &[ResolvedAttachment],
    ) -> Result<Vec<ContentBlock>, RuntimeError> {
        if !request.content_json.is_empty() {
            return serde_json::from_str(&request.content_json)
                .map_err(|e| RuntimeError::InvalidSpec(format!("content_json: {e}")));
        }
        let mut blocks = Vec::new();
        if !request.text.is_empty() || !attachments.is_empty() {
            blocks.push(ContentBlock::Text(TextContent::new(enrich_prompt_text(
                &request.text,
                attachments,
            ))));
        }
        for rel in &request.resource_paths {
            let root = self.state.working_dir.clone();
            let rel_path = PathBuf::from(rel);
            let agent_root = self.state.agent_root.clone();
            let path = spawn_blocking(move || {
                let path = resolve_confined_path(&root, &rel_path)?;
                Ok(match agent_root {
                    Some(agent_root) => to_agent_path(&root, &agent_root, &path)?,
                    None => path,
                })
            })
            .await?;
            let name = path
                .file_name()
                .map_or_else(|| rel.clone(), |n| n.to_string_lossy().into_owned());
            blocks.push(ContentBlock::ResourceLink(ResourceLink::new(
                name,
                file_uri(&path),
            )));
        }
        for attachment in attachments {
            if attachment.is_image && self.prompt_capabilities.image {
                let path = attachment.host_path.clone();
                let data = spawn_blocking(move || {
                    std::fs::read(&path).map_err(|error| {
                        RuntimeError::io(format!("read `{}`", path.display()), error)
                    })
                })
                .await?;
                blocks.push(ContentBlock::Image(
                    ImageContent::new(
                        base64::engine::general_purpose::STANDARD.encode(data),
                        attachment.mime_type.clone(),
                    )
                    .uri(file_uri(&attachment.agent_path)),
                ));
            } else {
                blocks.push(ContentBlock::ResourceLink(
                    ResourceLink::new(attachment.name.clone(), file_uri(&attachment.agent_path))
                        .mime_type(attachment.mime_type.clone())
                        .size(i64::try_from(attachment.size_bytes).unwrap_or(i64::MAX)),
                ));
            }
        }
        if blocks.is_empty() {
            return Err(RuntimeError::InvalidSpec("prompt is empty".to_owned()));
        }
        Ok(blocks)
    }

    /// Reserves `count` contiguous transcript indices for daemon-emitted updates.
    ///
    /// The daemon must persist and publish the updates before dispatching the prompt. Reserving
    /// from the same atomic counter that stamps agent notifications keeps all indices strictly
    /// monotonic and collision-free.
    #[must_use]
    pub fn reserve_transcript_indices(&self, count: usize) -> u64 {
        if count == 0 {
            return self.state.next_index.load(Ordering::Relaxed);
        }
        self.state
            .next_index
            .fetch_add(count as u64, Ordering::Relaxed)
    }

    /// Sends `session/cancel` and answers every pending permission prompt with `cancelled`
    /// (as ACP requires). The in-flight [`Self::prompt`] then ends with `cancelled`.
    ///
    /// # Errors
    /// [`RuntimeError::ConnectionClosed`] if the agent is gone.
    pub fn cancel(&self) -> Result<(), RuntimeError> {
        self.state
            .cancel_gen
            .send_modify(|g| *g = g.wrapping_add(1));
        self.cx
            .send_notification(CancelNotification::new(self.acp_session_id.clone()))
            .map_err(RuntimeError::from)
    }

    /// Calls `session/set_mode`.
    ///
    /// # Errors
    /// Agent errors (unknown mode id) or [`RuntimeError::ConnectionClosed`].
    pub async fn set_mode(&self, mode_id: &str) -> Result<(), RuntimeError> {
        self.cx
            .send_request(SetSessionModeRequest::new(
                self.acp_session_id.clone(),
                mode_id.to_owned(),
            ))
            .block_task()
            .await
            .map(|_| ())
            .map_err(RuntimeError::from)
    }

    /// Calls `session/set_config_option` with a select value id (used for `model`,
    /// `thought_level`, etc.) and returns the agent's full updated `configOptions` list.
    ///
    /// # Errors
    /// Agent errors (unknown config id or invalid value) or [`RuntimeError::ConnectionClosed`].
    pub async fn set_config_option(
        &self,
        config_id: &str,
        value_id: &str,
    ) -> Result<Vec<SessionConfigOption>, RuntimeError> {
        self.cx
            .send_request(SetSessionConfigOptionRequest::new(
                self.acp_session_id.clone(),
                config_id.to_owned(),
                SessionConfigOptionValue::value_id(value_id.to_owned()),
            ))
            .block_task()
            .await
            .map(|resp| resp.config_options)
            .map_err(RuntimeError::from)
    }

    /// Closes the connection, kills ACP terminals and waits briefly for the I/O task.
    /// Idempotent. The agent process itself is torn down by its driver.
    pub async fn shutdown(&self) {
        if let Some(tx) = self.shutdown_tx.lock().ok().and_then(|mut g| g.take()) {
            // Already finished if the connection task is gone.
            let _ = tx.send(());
        }
        let task = self.task.lock().ok().and_then(|mut g| g.take());
        if let Some(mut task) = task
            && tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut task)
                .await
                .is_err()
        {
            tracing::warn!(session_id = %self.state.session_id, "ACP task did not stop; aborting");
            task.abort();
        }
    }
}

impl Drop for NativeAcpHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.get_mut().ok().and_then(Option::take) {
            let _ = tx.send(());
        }
    }
}

fn map_stop_reason(reason: StopReason) -> PromptStopReason {
    match reason {
        StopReason::EndTurn => PromptStopReason::PROMPT_STOP_REASON_END_TURN,
        StopReason::MaxTokens => PromptStopReason::PROMPT_STOP_REASON_MAX_TOKENS,
        StopReason::MaxTurnRequests => PromptStopReason::PROMPT_STOP_REASON_MAX_TURN_REQUESTS,
        StopReason::Refusal => PromptStopReason::PROMPT_STOP_REASON_REFUSAL,
        StopReason::Cancelled => PromptStopReason::PROMPT_STOP_REASON_CANCELLED,
        _ => PromptStopReason::PROMPT_STOP_REASON_UNSPECIFIED,
    }
}

/// `file://` URI for an absolute path (RFC 8089), percent-encoding reserved bytes.
/// Maps a confined host path under `working_dir` to the agent's view under `agent_root`.
pub(crate) fn to_agent_path(
    working_dir: &Path,
    agent_root: &Path,
    host: &Path,
) -> Result<PathBuf, RuntimeError> {
    let root = std::fs::canonicalize(working_dir).map_err(|e| {
        RuntimeError::io(
            format!("canonicalize working dir `{}`", working_dir.display()),
            e,
        )
    })?;
    let rel = host
        .strip_prefix(&root)
        .or_else(|_| host.strip_prefix(working_dir))
        .map_err(|_| RuntimeError::PathEscape {
            root: root.clone(),
            requested: host.to_path_buf(),
        })?;
    Ok(agent_root.join(rel))
}

fn file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !raw.starts_with('/') {
        out.push('/');
    }
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~:".contains(&b) {
            out.push(char::from(b));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub(crate) fn enrich_prompt_text(text: &str, attachments: &[ResolvedAttachment]) -> String {
    if attachments.is_empty() {
        return text.to_owned();
    }
    let mut enriched = String::with_capacity(text.len() + attachments.len() * 192);
    enriched.push_str(text);
    if !text.is_empty() {
        enriched.push_str("\n\n");
    }
    enriched.push_str("<soramux_context version=\"1\">\n");
    let mut path_lines = String::new();
    for attachment in attachments {
        let kind = if attachment.is_image { "image" } else { "file" };
        let path = escape_xml(&attachment.agent_path.to_string_lossy());
        let _ = writeln!(
            enriched,
            "  <context kind=\"{kind}\" id=\"{}\" name=\"{}\" mimeType=\"{}\" sizeBytes=\"{}\" attachmentId=\"{}\" path=\"{path}\" />",
            escape_xml(&attachment.attachment_id),
            escape_xml(&attachment.name),
            escape_xml(&attachment.mime_type),
            attachment.size_bytes,
            escape_xml(&attachment.attachment_id),
        );
        let label = if attachment.is_image { "image" } else { "file" };
        let _ = writeln!(
            path_lines,
            "[Attached {label} \"{}\" is saved at: {}]",
            attachment.name,
            attachment.agent_path.display()
        );
    }
    enriched.push_str("</soramux_context>\n");
    enriched.push_str(&path_lines);
    enriched
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Logs an agent's stderr line by line at `debug` until EOF, so the pipe never fills up.
pub fn forward_stderr(
    stderr: impl AsyncRead + Send + Unpin + 'static,
    session_id: String,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => tracing::debug!(%session_id, agent_stderr = %line),
                Ok(None) => return,
                Err(e) => {
                    tracing::debug!(%session_id, error = %e, "agent stderr closed");
                    return;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_are_encoded() {
        assert_eq!(
            file_uri(Path::new("/repo/.worktree/a b/%x#.rs")),
            "file:///repo/.worktree/a%20b/%25x%23.rs"
        );
    }

    #[test]
    fn prompt_text_lists_attachment_metadata_and_paths() {
        let attachment = ResolvedAttachment {
            attachment_id: "att_1".to_owned(),
            name: "a&b.png".to_owned(),
            mime_type: "image/png".to_owned(),
            size_bytes: 65_000,
            is_image: true,
            host_path: PathBuf::from("/data/att_1.png"),
            agent_path: PathBuf::from("/workspace/.soramux-attachments/att_1.png"),
        };
        let text = enrich_prompt_text("look", std::slice::from_ref(&attachment));
        assert!(text.starts_with("look\n\n<soramux_context version=\"1\">"));
        assert!(text.contains("kind=\"image\""));
        assert!(text.contains("name=\"a&amp;b.png\""));
        assert!(text.contains("mimeType=\"image/png\""));
        assert!(text.contains("sizeBytes=\"65000\""));
        assert!(text.contains("attachmentId=\"att_1\""));
        assert!(text.contains("path=\"/workspace/.soramux-attachments/att_1.png\""));
        assert!(text.contains(
            "[Attached image \"a&b.png\" is saved at: /workspace/.soramux-attachments/att_1.png]"
        ));
        assert!(text.contains("</soramux_context>\n[Attached image"));
        assert!(text.ends_with("att_1.png]\n"));
        assert_eq!(enrich_prompt_text("plain", &[]), "plain");
    }

    #[test]
    fn stop_reasons_map() {
        assert_eq!(
            map_stop_reason(StopReason::Cancelled),
            PromptStopReason::PROMPT_STOP_REASON_CANCELLED
        );
        assert_eq!(
            map_stop_reason(StopReason::EndTurn),
            PromptStopReason::PROMPT_STOP_REASON_END_TURN
        );
    }

    #[test]
    fn extracts_model_and_effort_from_grouped_and_ungrouped_config_options() {
        use agent_client_protocol::v1::schema::{
            SessionConfigSelectGroup, SessionConfigSelectOption,
        };

        let model_opt = SessionConfigOption::select(
            "llm_model",
            "Model",
            "opus",
            vec![SessionConfigSelectGroup::new(
                "anthropic",
                "Anthropic",
                vec![
                    SessionConfigSelectOption::new("opus", "Opus").description("Most capable"),
                    SessionConfigSelectOption::new("sonnet", "Sonnet").description("Balanced"),
                ],
            )],
        )
        .category(SessionConfigOptionCategory::Model);

        let effort_opt = SessionConfigOption::select(
            "effort_level",
            "Effort",
            "high",
            vec![
                SessionConfigSelectOption::new("low", "Low"),
                SessionConfigSelectOption::new("high", "High"),
            ],
        )
        .category(SessionConfigOptionCategory::ThoughtLevel);

        let options = vec![model_opt, effort_opt];
        let (model, effort) = extract_model_and_effort(&options);
        assert_eq!(model.as_deref(), Some("opus"));
        assert_eq!(effort.as_deref(), Some("high"));

        let (_, model_choices) =
            extract_select_choices(find_model_config_option(&options).unwrap()).unwrap();
        assert_eq!(model_choices.len(), 2);
        assert_eq!(model_choices[0].id, "opus");
        assert_eq!(model_choices[0].description, "Most capable");

        let outcome = config_options_to_probe_outcome(
            &options,
            CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE,
        )
        .unwrap();
        assert_eq!(
            outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE
        );
        assert_eq!(outcome.default_model_id, "opus");
        assert_eq!(outcome.active_model_id.as_deref(), Some("opus"));
        assert_eq!(outcome.default_reasoning_effort, "high");
        assert!(outcome.supports_live_model_switch);
        assert!(!outcome.auth_required);
        assert_eq!(outcome.efforts.len(), 2);
        assert_eq!(outcome.models.len(), 2);
        assert_eq!(outcome.models[0].id, "opus");
        assert_eq!(outcome.models[0].default_effort, "high");
        assert_eq!(outcome.models[0].supported_efforts.len(), 2);
        assert_eq!(outcome.models[1].id, "sonnet");
        assert_eq!(outcome.models[1].default_effort, "");
        assert_eq!(outcome.models[1].supported_efforts, Vec::new());

        assert!(
            config_options_to_probe_outcome(&[], CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE)
                .is_none()
        );
    }
}
