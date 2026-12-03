//! `soramux mcp` — the stdio MCP server exposed to managed agents.
//!
//! The ten tools below are the complete agent-facing surface from
//! docs/standards/agent-prompt-template.md. Human-only RPCs (`ResolveAsk`,
//! `ListPendingAsks`, session/account administration and project
//! registration) are deliberately absent, and no tool opens a network
//! listener: the server speaks MCP over stdin/stdout and proxies to the
//! daemon through the environment-provided local socket and scoped token.

use anyhow::Context as _;
use rmcp::{
    ServerHandler,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use soramux_sdk::SoramuxClient;
use soramux_sdk::v1::DelegateTaskRequest;

use crate::cli::{
    parse_delegate_mode_slug, parse_provider, parse_runtime, parse_runtime_mode_slug,
    parse_task_isolation_slug,
};
use crate::commands::{
    analyze_worktrees_request, ask_human_request, delegate_request, list_messages_request,
    lock_worktree_request, prune_worktrees_request, report_status_request, send_message_request,
    unlock_worktree_request,
};
use crate::output::format_sdk_error;

/// Starts the stdio MCP server for one managed session.
///
/// # Errors
/// Returns an error when the MCP handshake cannot start or the transport
/// closes with a join failure.
pub async fn serve_stdio(client: SoramuxClient, session_id: String) -> anyhow::Result<()> {
    let server = SoramuxMcpServer::new(client, session_id);
    let running = rmcp::serve_server(server, rmcp::transport::stdio())
        .await
        .context("starting the stdio MCP server")?;
    running
        .waiting()
        .await
        .context("waiting for the stdio MCP server")?;
    Ok(())
}

/// MCP handler state: the SDK client plus the acting session id.
#[derive(Debug, Clone)]
pub struct SoramuxMcpServer {
    client: SoramuxClient,
    session_id: String,
}

impl SoramuxMcpServer {
    /// Creates a server for `client`, acting as `session_id`.
    #[must_use]
    pub fn new(client: SoramuxClient, session_id: String) -> Self {
        Self { client, session_id }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct AskHumanParams {
    /// The question to show the human in the Ask Inbox.
    question: String,
    /// Suggested answers rendered as buttons.
    #[serde(default)]
    options: Vec<String>,
    /// Wait for the human's answer instead of returning the ask id immediately.
    #[serde(default)]
    blocking: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SendMessageParams {
    /// Recipient session id.
    to_session_id: String,
    /// Message body.
    body: String,
    /// Recipient cluster id; the local cluster when omitted.
    #[serde(default)]
    to_cluster_id: Option<String>,
    /// Paths to artifacts the recipient should read.
    #[serde(default)]
    artifact_paths: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ListMessagesParams {
    /// Maximum number of messages to return.
    #[serde(default = "default_message_limit")]
    limit: u32,
}

fn default_message_limit() -> u32 {
    20
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ReportTaskStatusParams {
    /// Task state: `progress`, `done`, `blocked` or `failed`.
    state: McpTaskState,
    /// One-line summary of what changed or what is blocking.
    summary: String,
    /// Paths to artifacts a reviewer needs.
    #[serde(default)]
    artifact_paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum McpTaskState {
    /// Work is ongoing.
    Progress,
    /// Work is complete.
    Done,
    /// Work cannot proceed without input.
    Blocked,
    /// Work failed.
    Failed,
}

impl McpTaskState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Progress => "progress",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct DelegateTaskParams {
    /// Task prompt for the child session.
    prompt: String,
    /// Agent provider (`claude-code`, `codex`, `antigravity`, `opencode`, `cursor`, `custom`).
    #[serde(default)]
    provider: Option<String>,
    /// Canonical provider id (`claude_code`, `registry:<id>`, `custom:<slug>`, `terminal`);
    /// takes precedence over `provider`.
    #[serde(default)]
    provider_id: Option<String>,
    /// Account profile id.
    #[serde(default)]
    profile_id: Option<String>,
    /// Runtime (`host`, `podman`, `docker`, `apple-container`, `wsl`, `win-sandbox`, `kubernetes`).
    #[serde(default)]
    runtime: Option<String>,
    /// Registered project id.
    #[serde(default)]
    project_id: Option<String>,
    /// Place the child session on another cluster.
    #[serde(default)]
    target_cluster_id: Option<String>,
    /// Create an isolated worktree for the child session.
    #[serde(default)]
    create_worktree: bool,
    /// Model id; defaults to the parent's model.
    #[serde(default)]
    model_id: Option<String>,
    /// Reasoning effort id; defaults to the target model's default effort.
    #[serde(default)]
    reasoning_effort: Option<String>,
    /// Delegation role (`implementation`, `research`, `review`, `design`, `test`, `general`).
    #[serde(default)]
    role: Option<String>,
    /// Isolation: `shared` (default, parent's working dir) or `worktree`.
    #[serde(default)]
    isolation: Option<String>,
    /// Mode: `async` (default; the parent is woken automatically, never poll) or `wait`.
    #[serde(default)]
    mode: Option<String>,
    /// `wait` timeout in milliseconds (max 60000).
    #[serde(default)]
    timeout_ms: Option<u32>,
    /// Child runtime mode slug (`approval-required`, `auto-accept-edits`, `auto`, `full-access`,
    /// `inherit`); never exceeds the parent's own mode.
    #[serde(default)]
    runtime_mode: Option<String>,
    /// Interaction mode: `inherit` (default), `default` or `plan`.
    #[serde(default)]
    interaction_mode: Option<String>,
    /// Task title shown in the parent transcript.
    #[serde(default)]
    title: Option<String>,
    /// Idempotency key: retries with the same key return the existing task.
    #[serde(default)]
    client_request_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TaskStatusParams {
    /// Delegated task id.
    task_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TaskCancelParams {
    /// Delegated task id.
    task_id: String,
    /// Reason recorded on the task.
    #[serde(default)]
    reason: Option<String>,
    /// Remove the child's worktree when clean.
    #[serde(default)]
    cleanup_worktree: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ListSubagentsParams {
    /// Include finished tasks.
    #[serde(default)]
    include_finished: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct OrchestratorCapabilitiesParams {
    /// Case-insensitive filter on provider / model.
    #[serde(default)]
    search: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SessionLaunchParams {
    /// Initial prompt for the new top-level session.
    prompt: String,
    /// Registered project id (defaults to the caller's project).
    #[serde(default)]
    project_id: Option<String>,
    /// Canonical provider id (defaults to the caller's provider).
    #[serde(default)]
    provider_id: Option<String>,
    /// Account profile id.
    #[serde(default)]
    profile_id: Option<String>,
    /// Model id.
    #[serde(default)]
    model_id: Option<String>,
    /// Reasoning effort id.
    #[serde(default)]
    reasoning_effort: Option<String>,
    /// Runtime mode slug; never exceeds the caller's mode.
    #[serde(default)]
    runtime_mode: Option<String>,
    /// Interaction mode: `inherit`, `default` or `plan`.
    #[serde(default)]
    interaction_mode: Option<String>,
    /// Workspace strategy: `current` (default) or `worktree`.
    #[serde(default)]
    workspace_strategy: Option<String>,
    /// Base branch for `workspace_strategy = "worktree"`.
    #[serde(default)]
    base_branch: Option<String>,
    /// Session title.
    #[serde(default)]
    title: Option<String>,
    /// Idempotency key.
    #[serde(default)]
    client_request_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SessionListParams {
    /// Registered project id filter.
    #[serde(default)]
    project_id: Option<String>,
    /// Include stopped sessions.
    #[serde(default)]
    include_stopped: bool,
    /// Include delegated subagent sessions.
    #[serde(default)]
    include_subagents: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SessionReadParams {
    /// Session id.
    session_id: String,
    /// Maximum assistant-text excerpt size (default 4000).
    #[serde(default)]
    max_transcript_chars: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SessionSendParams {
    /// Target top-level session id.
    session_id: String,
    /// Follow-up prompt text.
    text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SessionCancelParams {
    /// Target session id.
    session_id: String,
    /// Stop the session instead of only cancelling the active turn.
    #[serde(default)]
    stop: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct WorktreeProjectParams {
    /// Registered project id.
    project_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct PruneWorktreesParams {
    /// Registered project id.
    project_id: String,
    /// Actually delete worktrees; `false` (the default) is a dry run.
    #[serde(default)]
    apply: bool,
    /// Also remove dirty worktrees (locked worktrees are always skipped).
    #[serde(default)]
    include_dirty: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct LockWorktreeParams {
    /// Registered project id.
    project_id: String,
    /// Worktree slug (`<repo_root>/.worktree/<slug>`).
    slug: String,
    /// Reason recorded by `git worktree lock`.
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct UnlockWorktreeParams {
    /// Registered project id.
    project_id: String,
    /// Worktree slug (`<repo_root>/.worktree/<slug>`).
    slug: String,
}

#[tool_router]
impl SoramuxMcpServer {
    /// Ask the human a question and optionally wait for the answer.
    #[tool]
    async fn soramux_ask_human(
        &self,
        Parameters(params): Parameters<AskHumanParams>,
    ) -> Result<CallToolResult, String> {
        let request = ask_human_request(
            self.session_id.clone(),
            params.question,
            params.options,
            params.blocking,
        );
        if params.blocking {
            let (ask, resolution) = crate::ask::ask_and_wait(&self.client, request)
                .await
                .map_err(|error| format_sdk_error(&error))?;
            json_result(&serde_json::json!({
                "ask": ask,
                "resolution": resolution,
            }))
        } else {
            let ask = self
                .client
                .ask_human(request)
                .await
                .map_err(|error| format_sdk_error(&error))?;
            json_result(&ask)
        }
    }

    /// Send a message to another session, optionally to a peer cluster.
    #[tool]
    async fn soramux_send_message(
        &self,
        Parameters(params): Parameters<SendMessageParams>,
    ) -> Result<CallToolResult, String> {
        let request = send_message_request(
            self.session_id.clone(),
            params.to_session_id,
            params.body,
            params.to_cluster_id,
            params.artifact_paths,
        );
        let message = self
            .client
            .send_message(request)
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&message)
    }

    /// List recent messages involving the caller's session.
    #[tool]
    async fn soramux_list_messages(
        &self,
        Parameters(params): Parameters<ListMessagesParams>,
    ) -> Result<CallToolResult, String> {
        let response = self
            .client
            .list_messages(list_messages_request(self.session_id.clone(), params.limit))
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&response)
    }

    /// Report progress, completion, a blocker or a failure to the orchestrator.
    #[tool]
    async fn soramux_report_task_status(
        &self,
        Parameters(params): Parameters<ReportTaskStatusParams>,
    ) -> Result<CallToolResult, String> {
        let report = self
            .client
            .report_task_status(report_status_request(
                self.session_id.clone(),
                params.state.as_str(),
                params.summary,
                params.artifact_paths,
            ))
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&report)
    }

    /// Show providers, account profiles, cached models/efforts and the caller's runtime-mode
    /// ceiling. Read-only and secret-free.
    #[tool]
    async fn soramux_orchestrator_capabilities(
        &self,
        Parameters(params): Parameters<OrchestratorCapabilitiesParams>,
    ) -> Result<CallToolResult, String> {
        let response = self
            .client
            .get_orchestrator_capabilities(soramux_sdk::v1::GetOrchestratorCapabilitiesRequest {
                session_id: self.session_id.clone(),
                search: params.search.unwrap_or_default(),
                ..Default::default()
            })
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&response)
    }

    /// Delegate a sub-task to a new child session. `mode = "async"` (default) returns at once and
    /// wakes the parent automatically when the task finishes — do NOT poll; `mode = "wait"` holds
    /// the call up to `timeout_ms` (max 60 s) and returns early on completion, failure or a
    /// blocking Ask.
    #[tool]
    async fn soramux_delegate_task(
        &self,
        Parameters(params): Parameters<DelegateTaskParams>,
    ) -> Result<CallToolResult, String> {
        let provider = match params.provider.as_deref() {
            Some(value) => Some(parse_provider(value).ok_or_else(|| {
                format!(
                    "unknown provider `{value}`; expected claude-code, codex, antigravity, \
                     opencode, cursor or custom"
                )
            })?),
            None => None,
        };
        let runtime = match params.runtime.as_deref() {
            Some(value) => Some(parse_runtime(value).ok_or_else(|| {
                format!(
                    "unknown runtime `{value}`; expected host, podman, docker, \
                     apple-container, wsl, win-sandbox or kubernetes"
                )
            })?),
            None => None,
        };
        let provider_id = params.provider_id.filter(|value| !value.trim().is_empty());
        if let Some(provider_id) = provider_id.as_deref() {
            soramux_core::agent::ProviderId::parse(provider_id.trim())
                .map_err(|error| format!("invalid provider_id: {error}"))?;
        }
        if let Some(target) = params.target_cluster_id.as_deref() {
            soramux_sdk::ClusterId::parse(target)
                .map_err(|error| format!("invalid target cluster: {error}"))?;
        }
        let isolation = parse_task_isolation_slug(params.isolation.as_deref().unwrap_or(""))
            .ok_or_else(|| "isolation must be `shared` or `worktree`".to_owned())?;
        let mode = parse_delegate_mode_slug(params.mode.as_deref().unwrap_or(""))
            .ok_or_else(|| "mode must be `async` or `wait`".to_owned())?;
        let runtime_mode = parse_runtime_mode_slug(params.runtime_mode.as_deref().unwrap_or(""))
            .ok_or_else(|| {
                format!(
                    "unknown runtime_mode `{}`; expected approval-required, auto-accept-edits, \
                     auto, full-access or inherit",
                    params.runtime_mode.as_deref().unwrap_or_default()
                )
            })?;
        let interaction_mode = params.interaction_mode.unwrap_or_default();
        let interaction_mode = match interaction_mode.trim() {
            "" | "inherit" | "default" | "plan" => interaction_mode.trim().to_owned(),
            other => {
                return Err(format!(
                    "unknown interaction_mode `{other}`; expected inherit, default or plan"
                ));
            }
        };
        let role = params.role.unwrap_or_default();
        if soramux_core::orchestration::normalize_delegate_role(&role).is_none() {
            return Err(format!(
                "unknown role `{role}`; expected implementation, research, review, design, test \
                 or general"
            ));
        }
        let response = self
            .client
            .delegate_task(DelegateTaskRequest {
                model_id: params.model_id.unwrap_or_default(),
                reasoning_effort: params.reasoning_effort.unwrap_or_default(),
                role: role.trim().to_owned(),
                isolation: isolation.into(),
                mode: mode.into(),
                timeout_ms: params.timeout_ms.unwrap_or(0),
                runtime_mode: runtime_mode.into(),
                interaction_mode,
                title: params.title.unwrap_or_default(),
                client_request_id: params.client_request_id.unwrap_or_default(),
                ..delegate_request(
                    self.session_id.clone(),
                    params.prompt,
                    provider,
                    provider_id,
                    params.profile_id,
                    runtime,
                    params.project_id,
                    params.target_cluster_id,
                    params.create_worktree,
                )
            })
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&response)
    }

    /// Read one delegated task (marks a terminal result delivered). Do not poll this from an
    /// async delegation: the parent is woken automatically.
    #[tool]
    async fn soramux_task_status(
        &self,
        Parameters(params): Parameters<TaskStatusParams>,
    ) -> Result<CallToolResult, String> {
        let task = self
            .client
            .get_task_status(soramux_sdk::v1::GetTaskStatusRequest {
                session_id: self.session_id.clone(),
                task_id: params.task_id,
                ..Default::default()
            })
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&task)
    }

    /// Cancel a delegated task and stop its child session.
    #[tool]
    async fn soramux_task_cancel(
        &self,
        Parameters(params): Parameters<TaskCancelParams>,
    ) -> Result<CallToolResult, String> {
        let task = self
            .client
            .cancel_task(soramux_sdk::v1::CancelTaskRequest {
                session_id: self.session_id.clone(),
                task_id: params.task_id,
                reason: params.reason.unwrap_or_default(),
                cleanup_worktree: params.cleanup_worktree,
                ..Default::default()
            })
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&task)
    }

    /// List the subagents this session delegated to.
    #[tool]
    async fn soramux_list_subagents(
        &self,
        Parameters(params): Parameters<ListSubagentsParams>,
    ) -> Result<CallToolResult, String> {
        let response = self
            .client
            .list_subagents(soramux_sdk::v1::ListSubagentsRequest {
                session_id: self.session_id.clone(),
                include_finished: params.include_finished,
                ..Default::default()
            })
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&response)
    }

    /// Launch an independent top-level session (visible in the sidebar). It runs asynchronously;
    /// use `soramux_session_read` to collect its result.
    #[tool]
    async fn soramux_session_launch(
        &self,
        Parameters(params): Parameters<SessionLaunchParams>,
    ) -> Result<CallToolResult, String> {
        let runtime_mode = parse_runtime_mode_slug(params.runtime_mode.as_deref().unwrap_or(""))
            .ok_or_else(|| {
                format!(
                    "unknown runtime_mode `{}`; expected approval-required, auto-accept-edits, \
                     auto, full-access or inherit",
                    params.runtime_mode.as_deref().unwrap_or_default()
                )
            })?;
        let summary = self
            .client
            .launch_session(soramux_sdk::v1::LaunchSessionRequest {
                caller_session_id: self.session_id.clone(),
                project_id: params.project_id.unwrap_or_default(),
                provider_id: params.provider_id.unwrap_or_default(),
                profile_id: params.profile_id.unwrap_or_default(),
                model_id: params.model_id.unwrap_or_default(),
                reasoning_effort: params.reasoning_effort.unwrap_or_default(),
                runtime_mode: runtime_mode.into(),
                interaction_mode: params.interaction_mode.unwrap_or_default(),
                workspace_strategy: params.workspace_strategy.unwrap_or_default(),
                base_branch: params.base_branch.unwrap_or_default(),
                title: params.title.unwrap_or_default(),
                prompt: params.prompt,
                client_request_id: params.client_request_id.unwrap_or_default(),
                ..Default::default()
            })
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&summary)
    }

    /// List managed top-level sessions (optionally filtered by project).
    #[tool]
    async fn soramux_session_list(
        &self,
        Parameters(params): Parameters<SessionListParams>,
    ) -> Result<CallToolResult, String> {
        let response = self
            .client
            .list_managed_sessions(soramux_sdk::v1::ListManagedSessionsRequest {
                caller_session_id: self.session_id.clone(),
                project_id: params.project_id.unwrap_or_default(),
                include_stopped: params.include_stopped,
                include_subagents: params.include_subagents,
                ..Default::default()
            })
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&response)
    }

    /// Read a session's metadata, subagent list and recent assistant text.
    #[tool]
    async fn soramux_session_read(
        &self,
        Parameters(params): Parameters<SessionReadParams>,
    ) -> Result<CallToolResult, String> {
        let response = self
            .client
            .read_session(soramux_sdk::v1::ReadSessionRequest {
                caller_session_id: self.session_id.clone(),
                session_id: params.session_id,
                max_transcript_chars: params.max_transcript_chars.unwrap_or(0),
                ..Default::default()
            })
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&response)
    }

    /// Send a follow-up prompt to a top-level session this caller launched.
    #[tool]
    async fn soramux_session_send(
        &self,
        Parameters(params): Parameters<SessionSendParams>,
    ) -> Result<CallToolResult, String> {
        let summary = self
            .client
            .send_to_session(soramux_sdk::v1::SendToSessionRequest {
                caller_session_id: self.session_id.clone(),
                session_id: params.session_id,
                text: params.text,
                ..Default::default()
            })
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&summary)
    }

    /// Interrupt a launched session's active turn, or stop it entirely (`stop = true`).
    #[tool]
    async fn soramux_session_cancel(
        &self,
        Parameters(params): Parameters<SessionCancelParams>,
    ) -> Result<CallToolResult, String> {
        let summary = self
            .client
            .cancel_managed_session(soramux_sdk::v1::CancelManagedSessionRequest {
                caller_session_id: self.session_id.clone(),
                session_id: params.session_id,
                stop: params.stop,
                ..Default::default()
            })
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&summary)
    }

    /// List the worktrees of a project with disk, dirty and orphan status.
    #[tool]
    async fn soramux_worktree_list(
        &self,
        Parameters(params): Parameters<WorktreeProjectParams>,
    ) -> Result<CallToolResult, String> {
        let response = self
            .client
            .analyze_worktrees(analyze_worktrees_request(params.project_id))
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&response)
    }

    /// Analyse the worktrees of a project in detail.
    #[tool]
    async fn soramux_worktree_analyze(
        &self,
        Parameters(params): Parameters<WorktreeProjectParams>,
    ) -> Result<CallToolResult, String> {
        let response = self
            .client
            .analyze_worktrees(analyze_worktrees_request(params.project_id))
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&response)
    }

    /// Prune orphaned/clean worktrees (dry run unless `apply` is true).
    #[tool]
    async fn soramux_worktree_prune(
        &self,
        Parameters(params): Parameters<PruneWorktreesParams>,
    ) -> Result<CallToolResult, String> {
        let response = self
            .client
            .prune_worktrees(prune_worktrees_request(
                params.project_id,
                !params.apply,
                params.include_dirty,
            ))
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&response)
    }

    /// Lock a worktree so prune/cleanup never removes it.
    #[tool]
    async fn soramux_worktree_lock(
        &self,
        Parameters(params): Parameters<LockWorktreeParams>,
    ) -> Result<CallToolResult, String> {
        let worktree = self
            .client
            .lock_worktree(lock_worktree_request(
                params.project_id,
                params.slug,
                params.reason,
            ))
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&worktree)
    }

    /// Remove a worktree lock.
    #[tool]
    async fn soramux_worktree_unlock(
        &self,
        Parameters(params): Parameters<UnlockWorktreeParams>,
    ) -> Result<CallToolResult, String> {
        let worktree = self
            .client
            .unlock_worktree(unlock_worktree_request(params.project_id, params.slug))
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&worktree)
    }
}

#[allow(
    clippy::unused_async_trait_impl,
    reason = "rmcp's #[tool_handler] generates async trait methods without awaits"
)]
#[tool_handler]
impl ServerHandler for SoramuxMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("soramux", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Coordinate through the soramux tools: ask the human when a decision is \
                 irreversible or changes scope, message sibling sessions, report task \
                 status, and use the worktree tools only within your own project.",
            )
    }
}

fn json_result<T: serde::Serialize>(value: &T) -> Result<CallToolResult, String> {
    let encoded = serde_json::to_value(value)
        .map_err(|error| format!("failed to encode the tool result as JSON: {error}"))?;
    Ok(CallToolResult::structured(encoded))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};

    use rmcp::model::Tool;
    use soramux_sdk::{SoramuxClient, SoramuxClientConfig};

    use super::*;

    fn tools() -> Vec<Tool> {
        SoramuxMcpServer::tool_router().list_all()
    }

    fn tool_by_name(name: &str) -> Tool {
        tools()
            .into_iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("missing tool {name}"))
    }

    fn required(tool: &Tool) -> BTreeSet<&str> {
        tool.input_schema
            .get("required")
            .and_then(|value| value.as_array())
            .map_or_default(|values| values.iter().filter_map(|value| value.as_str()).collect())
    }

    #[test]
    fn exposes_exactly_the_agent_tools() {
        let tools = tools();
        assert_eq!(tools.len(), 19);
        let names: BTreeSet<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        assert_eq!(
            names,
            BTreeSet::from([
                "soramux_ask_human",
                "soramux_delegate_task",
                "soramux_list_messages",
                "soramux_list_subagents",
                "soramux_orchestrator_capabilities",
                "soramux_report_task_status",
                "soramux_send_message",
                "soramux_session_cancel",
                "soramux_session_launch",
                "soramux_session_list",
                "soramux_session_read",
                "soramux_session_send",
                "soramux_task_cancel",
                "soramux_task_status",
                "soramux_worktree_analyze",
                "soramux_worktree_list",
                "soramux_worktree_lock",
                "soramux_worktree_prune",
                "soramux_worktree_unlock",
            ])
        );
    }

    #[test]
    fn human_only_rpcs_are_not_exposed() {
        let tools = tools();
        let names: BTreeSet<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        for forbidden in [
            "soramux_resolve_ask",
            "soramux_list_pending_asks",
            "soramux_create_session",
            "soramux_list_sessions",
            "soramux_get_session",
            "soramux_account_quota",
            "soramux_register_project",
            "soramux_cluster_info",
        ] {
            assert!(
                !names.contains(forbidden),
                "{forbidden} must not be exposed"
            );
        }
    }

    #[test]
    fn every_tool_has_a_description_and_object_schema() {
        for tool in tools() {
            assert!(
                tool.description
                    .as_deref()
                    .is_some_and(|description| { !description.is_empty() }),
                "{} is missing a description",
                tool.name
            );
            assert_eq!(
                tool.input_schema
                    .get("type")
                    .and_then(|value| value.as_str()),
                Some("object"),
                "{} inputSchema must be an object",
                tool.name
            );
            assert!(
                tool.input_schema
                    .get("properties")
                    .and_then(|value| value.as_object())
                    .is_some_and(|properties| !properties.is_empty()),
                "{} is missing properties",
                tool.name
            );
        }
    }

    #[test]
    fn schemas_declare_the_required_tool_arguments() {
        let expected: HashMap<&str, BTreeSet<&str>> = HashMap::from([
            ("soramux_ask_human", BTreeSet::from(["question"])),
            (
                "soramux_send_message",
                BTreeSet::from(["to_session_id", "body"]),
            ),
            (
                "soramux_report_task_status",
                BTreeSet::from(["state", "summary"]),
            ),
            ("soramux_delegate_task", BTreeSet::from(["prompt"])),
            ("soramux_task_status", BTreeSet::from(["task_id"])),
            ("soramux_task_cancel", BTreeSet::from(["task_id"])),
            ("soramux_session_launch", BTreeSet::from(["prompt"])),
            ("soramux_session_read", BTreeSet::from(["session_id"])),
            (
                "soramux_session_send",
                BTreeSet::from(["session_id", "text"]),
            ),
            ("soramux_session_cancel", BTreeSet::from(["session_id"])),
            ("soramux_worktree_list", BTreeSet::from(["project_id"])),
            ("soramux_worktree_analyze", BTreeSet::from(["project_id"])),
            ("soramux_worktree_prune", BTreeSet::from(["project_id"])),
            (
                "soramux_worktree_lock",
                BTreeSet::from(["project_id", "slug"]),
            ),
            (
                "soramux_worktree_unlock",
                BTreeSet::from(["project_id", "slug"]),
            ),
        ]);
        for (name, required_fields) in expected {
            assert_eq!(required(&tool_by_name(name)), required_fields, "{name}");
        }
        for name in [
            "soramux_list_messages",
            "soramux_list_subagents",
            "soramux_orchestrator_capabilities",
            "soramux_session_list",
        ] {
            assert_eq!(required(&tool_by_name(name)), BTreeSet::new(), "{name}");
        }
    }

    fn unreachable_server() -> SoramuxMcpServer {
        let socket = std::env::temp_dir().join(format!(
            "soramux-cli-mcp-test-{}-missing.sock",
            std::process::id()
        ));
        let client = SoramuxClient::new(SoramuxClientConfig::from_socket_arg(
            socket.to_string_lossy().into_owned(),
        ))
        .expect("client");
        SoramuxMcpServer::new(client, "session-test".to_owned())
    }

    fn assert_unreachable(result: Result<CallToolResult, String>) {
        let error = result.expect_err("daemon is not reachable");
        assert!(
            error.contains("not running or not reachable"),
            "unexpected tool error: {error}"
        );
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one exhaustive dispatch assertion per tool"
    )]
    async fn every_tool_dispatches_to_the_sdk() {
        let server = unreachable_server();

        assert_unreachable(
            server
                .soramux_ask_human(Parameters(AskHumanParams {
                    question: "ship it?".to_owned(),
                    options: Vec::new(),
                    blocking: false,
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_send_message(Parameters(SendMessageParams {
                    to_session_id: "session-2".to_owned(),
                    body: "hello".to_owned(),
                    to_cluster_id: None,
                    artifact_paths: Vec::new(),
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_list_messages(Parameters(ListMessagesParams { limit: 5 }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_report_task_status(Parameters(ReportTaskStatusParams {
                    state: McpTaskState::Done,
                    summary: "finished".to_owned(),
                    artifact_paths: Vec::new(),
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_delegate_task(Parameters(DelegateTaskParams {
                    prompt: "do it".to_owned(),
                    provider: None,
                    provider_id: None,
                    profile_id: None,
                    runtime: None,
                    project_id: None,
                    target_cluster_id: None,
                    create_worktree: false,
                    model_id: None,
                    reasoning_effort: None,
                    role: None,
                    isolation: None,
                    mode: None,
                    timeout_ms: None,
                    runtime_mode: None,
                    interaction_mode: None,
                    title: None,
                    client_request_id: None,
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_orchestrator_capabilities(Parameters(OrchestratorCapabilitiesParams {
                    search: None,
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_task_status(Parameters(TaskStatusParams {
                    task_id: "task-1".to_owned(),
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_task_cancel(Parameters(TaskCancelParams {
                    task_id: "task-1".to_owned(),
                    reason: None,
                    cleanup_worktree: false,
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_list_subagents(Parameters(ListSubagentsParams {
                    include_finished: false,
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_session_launch(Parameters(SessionLaunchParams {
                    prompt: "build it".to_owned(),
                    project_id: None,
                    provider_id: None,
                    profile_id: None,
                    model_id: None,
                    reasoning_effort: None,
                    runtime_mode: None,
                    interaction_mode: None,
                    workspace_strategy: None,
                    base_branch: None,
                    title: None,
                    client_request_id: None,
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_session_list(Parameters(SessionListParams {
                    project_id: None,
                    include_stopped: false,
                    include_subagents: false,
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_session_read(Parameters(SessionReadParams {
                    session_id: "session-2".to_owned(),
                    max_transcript_chars: None,
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_session_send(Parameters(SessionSendParams {
                    session_id: "session-2".to_owned(),
                    text: "continue".to_owned(),
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_session_cancel(Parameters(SessionCancelParams {
                    session_id: "session-2".to_owned(),
                    stop: false,
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_worktree_list(Parameters(WorktreeProjectParams {
                    project_id: "project-1".to_owned(),
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_worktree_analyze(Parameters(WorktreeProjectParams {
                    project_id: "project-1".to_owned(),
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_worktree_prune(Parameters(PruneWorktreesParams {
                    project_id: "project-1".to_owned(),
                    apply: false,
                    include_dirty: false,
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_worktree_lock(Parameters(LockWorktreeParams {
                    project_id: "project-1".to_owned(),
                    slug: "slug-1".to_owned(),
                    reason: None,
                }))
                .await,
        );
        assert_unreachable(
            server
                .soramux_worktree_unlock(Parameters(UnlockWorktreeParams {
                    project_id: "project-1".to_owned(),
                    slug: "slug-1".to_owned(),
                }))
                .await,
        );
    }

    #[tokio::test]
    async fn delegate_validates_provider_and_target_before_rpc() {
        let server = unreachable_server();
        let error = server
            .soramux_delegate_task(Parameters(DelegateTaskParams {
                prompt: "do it".to_owned(),
                provider: Some("not-a-provider".to_owned()),
                provider_id: None,
                profile_id: None,
                runtime: None,
                project_id: None,
                target_cluster_id: None,
                create_worktree: false,
                model_id: None,
                reasoning_effort: None,
                role: None,
                isolation: None,
                mode: None,
                timeout_ms: None,
                runtime_mode: None,
                interaction_mode: None,
                title: None,
                client_request_id: None,
            }))
            .await
            .expect_err("invalid provider");
        assert!(error.contains("unknown provider"), "{error}");

        let error = server
            .soramux_delegate_task(Parameters(DelegateTaskParams {
                prompt: "do it".to_owned(),
                provider: None,
                provider_id: None,
                profile_id: None,
                runtime: None,
                project_id: None,
                target_cluster_id: Some("bad cluster".to_owned()),
                create_worktree: false,
                model_id: None,
                reasoning_effort: None,
                role: None,
                isolation: None,
                mode: None,
                timeout_ms: None,
                runtime_mode: None,
                interaction_mode: None,
                title: None,
                client_request_id: None,
            }))
            .await
            .expect_err("invalid target cluster");
        assert!(error.contains("invalid target cluster"), "{error}");

        let error = server
            .soramux_delegate_task(Parameters(DelegateTaskParams {
                prompt: "do it".to_owned(),
                provider: None,
                provider_id: Some("Registry:Goose".to_owned()),
                profile_id: None,
                runtime: None,
                project_id: None,
                target_cluster_id: None,
                create_worktree: false,
                model_id: None,
                reasoning_effort: None,
                role: None,
                isolation: None,
                mode: None,
                timeout_ms: None,
                runtime_mode: None,
                interaction_mode: None,
                title: None,
                client_request_id: None,
            }))
            .await
            .expect_err("invalid provider_id");
        assert!(error.contains("invalid provider_id"), "{error}");
    }
}
