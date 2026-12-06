//! `soramux mcp` — the stdio MCP server exposed to managed agents.
//!
//! ADR 0015 §4.1 role tiers and surfaces:
//! - `full/all` keeps the original 19-tool catalog (bare `soramux mcp`).
//! - `full/core` exposes the six blocking/coordination tools.
//! - `full/deferred` exposes those six plus `soramux_tool_search`/`soramux_tool_call`.
//! - `worker/core` exposes ask/report/message; `worker/all` adds the five delegation
//!   tools at depth 1; `worker/deferred` additionally gets search/call at depth 1 only.
//!
//! `tools/list` exposure is context shaping only. Authority stays with
//! `CoordinationActor` and `soramux_core::auth`; every tool still acts through the
//! caller's scoped session token.

use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

use anyhow::Context as _;
use rmcp::{
    Peer, RoleServer, ServerHandler,
    handler::server::{
        tool::{ToolCallContext, ToolRouter},
        wrapper::Parameters,
    },
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, JsonObject,
        ProgressNotificationParam, ProgressToken, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use soramux_sdk::v1::{AskHumanRequest, DelegateTaskRequest};
use soramux_sdk::{SdkError, SoramuxClient};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::cli::{
    McpOptions, McpSurfaceArg, McpTierArg, parse_delegate_mode_slug, parse_provider, parse_runtime,
    parse_runtime_mode_slug, parse_task_isolation_slug,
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
pub async fn serve_stdio(
    client: SoramuxClient,
    session_id: String,
    options: McpOptions,
    block_timeout: Duration,
) -> anyhow::Result<()> {
    let server = SoramuxMcpServer::with_timeout(client, session_id, options, block_timeout);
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
    tool_router: ToolRouter<Self>,
    full_router: ToolRouter<Self>,
    allowed_secondary: HashSet<&'static str>,
    block_timeout: Duration,
}

impl SoramuxMcpServer {
    /// Creates a server for `client`, acting as `session_id`.
    #[must_use]
    pub fn new(client: SoramuxClient, session_id: String) -> Self {
        Self::with_options(client, session_id, McpOptions::default())
    }

    /// Creates a server with the ADR 0015 tier/surface/depth exposure.
    #[must_use]
    pub fn with_options(client: SoramuxClient, session_id: String, options: McpOptions) -> Self {
        Self::with_timeout(client, session_id, options, Duration::from_secs(45))
    }

    /// Creates a server with an explicit server-side block timeout.
    #[must_use]
    pub fn with_timeout(
        client: SoramuxClient,
        session_id: String,
        options: McpOptions,
        block_timeout: Duration,
    ) -> Self {
        let full_router = Self::full_tool_router();
        let mut tool_router = full_router.clone();
        let allowed_secondary = allowed_secondary(options);
        let exposed = exposed_tools(options);
        for name in TOOL_CATALOG.iter().copied() {
            if !exposed.contains(&name) {
                tool_router.remove_route(name);
            }
        }
        Self {
            client,
            session_id,
            tool_router,
            full_router,
            allowed_secondary,
            block_timeout,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct AskHumanParams {
    question: String,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    blocking: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ToolSearchParams {
    /// Case-insensitive substring match over tool name, description and parameter names.
    query: String,
    /// Optional category filter (`coordination`, `session`, `worktree`, `all`).
    #[serde(default)]
    category: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ToolCallParams {
    /// Exact tool name from the tier/depth-allowed secondary catalog.
    name: String,
    /// Arguments object validated against the target tool's typed params struct.
    #[serde(default)]
    arguments: JsonObject,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SendMessageParams {
    to_session_id: String,
    body: String,
    #[serde(default)]
    to_cluster_id: Option<String>,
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
    state: String,
    summary: String,
    #[serde(default)]
    artifact_paths: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct DelegateTaskParams {
    prompt: String,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default)]
    runtime: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    target_cluster_id: Option<String>,
    #[serde(default)]
    create_worktree: bool,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    reasoning_effort: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    isolation: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u32>,
    #[serde(default)]
    runtime_mode: Option<String>,
    #[serde(default)]
    interaction_mode: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    client_request_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TaskStatusParams {
    task_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct TaskCancelParams {
    task_id: String,
    #[serde(default)]
    reason: Option<String>,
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

#[tool_router(router = full_tool_router, vis = "pub(crate)")]
impl SoramuxMcpServer {
    /// Ask the human; optionally wait.
    #[tool]
    async fn soramux_ask_human(
        &self,
        Parameters(params): Parameters<AskHumanParams>,
        peer: Peer<RoleServer>,
        context: RequestContext<RoleServer>,
        ct: CancellationToken,
    ) -> Result<CallToolResult, String> {
        let request = ask_human_request(
            self.session_id.clone(),
            params.question,
            params.options,
            params.blocking,
        );
        if params.blocking {
            let server_timeout = self.block_timeout;
            let request = AskHumanRequest {
                wait_timeout_ms: u32::try_from(server_timeout.as_millis()).unwrap_or(u32::MAX),
                ..request
            };
            let token = context.meta.get_progress_token();
            let has_progress = token.is_some();
            let call = self.client.ask_human_blocking(request);
            let ask = race_blocking(call, ct, server_timeout, has_progress, {
                let peer = peer.clone();
                move |step| emit_peer_progress(peer.clone(), token.clone(), step)
            })
            .await
            .map_err(|error| format_sdk_error(&error))?;
            if let Some(resolution) = crate::ask::resolution_of(&ask) {
                json_result(&serde_json::json!({
                    "status": "resolved",
                    "ask": ask,
                    "resolution": resolution,
                }))
            } else {
                json_result(&serde_json::json!({
                    "status": "still_pending",
                    "ask_id": ask.ask_id,
                    "ask": ask,
                    "next_hint": crate::commands::STILL_PENDING_HINT,
                }))
            }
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

    /// Report progress, a blocker or completion.
    #[tool]
    async fn soramux_report_task_status(
        &self,
        Parameters(params): Parameters<ReportTaskStatusParams>,
    ) -> Result<CallToolResult, String> {
        let state = crate::cli::parse_task_state(params.state.trim())
            .ok_or_else(|| {
                format!(
                    "unknown state `{}`; expected progress, done, blocked or failed",
                    params.state
                )
            })?
            .as_str();
        let report = self
            .client
            .report_task_status(report_status_request(
                self.session_id.clone(),
                state,
                params.summary,
                params.artifact_paths,
            ))
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&report)
    }

    /// List providers, profiles, models and limits.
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

    /// Delegate a sub-task to a child session. `mode = "async"` wakes the parent automatically.
    #[tool]
    async fn soramux_delegate_task(
        &self,
        Parameters(params): Parameters<DelegateTaskParams>,
        peer: Peer<RoleServer>,
        context: RequestContext<RoleServer>,
        ct: CancellationToken,
    ) -> Result<CallToolResult, String> {
        let mode = parse_delegate_mode_slug(params.mode.as_deref().unwrap_or(""))
            .ok_or_else(|| "mode must be `async` or `wait`".to_owned())?;
        let wait_cap = if mode == soramux_sdk::v1::DelegateMode::Wait {
            Some(self.block_timeout)
        } else {
            None
        };
        let request = prepare_delegate_request(self.session_id.clone(), params, wait_cap)?;
        let response = if mode == soramux_sdk::v1::DelegateMode::Wait {
            let token = context.meta.get_progress_token();
            let has_progress = token.is_some();
            race_blocking(
                self.client.delegate_task(request),
                ct,
                self.block_timeout,
                has_progress,
                {
                    let peer = peer.clone();
                    move |step| emit_peer_progress(peer.clone(), token.clone(), step)
                },
            )
            .await
            .map_err(|error| format_sdk_error(&error))?
        } else {
            self.client
                .delegate_task(request)
                .await
                .map_err(|error| format_sdk_error(&error))?
        };
        json_result(&response)
    }

    /// Read one delegated task; marks a result delivered.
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

    /// Cancel a delegated task.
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

    /// Search the full tool catalog for a tool to invoke through `soramux_tool_call`.
    #[tool]
    async fn soramux_tool_search(
        &self,
        Parameters(params): Parameters<ToolSearchParams>,
    ) -> Result<CallToolResult, String> {
        let tools = search_tools(
            &self.full_router,
            &self.allowed_secondary,
            &params.query,
            params.category.as_deref(),
        )?;
        json_result(&serde_json::json!({ "tools": tools }))
    }

    /// Invoke an exact tool from the tier/depth-allowed secondary catalog.
    #[tool]
    async fn soramux_tool_call(
        &self,
        Parameters(params): Parameters<ToolCallParams>,
        _peer: Peer<RoleServer>,
        context: RequestContext<RoleServer>,
        ct: CancellationToken,
    ) -> Result<CallToolResult, String> {
        validate_secondary_call(&self.full_router, &self.allowed_secondary, &params.name)?;
        let call_context = ToolCallContext::new(
            self,
            CallToolRequestParams::new(params.name).with_arguments(params.arguments),
            context,
        );
        let result = match self.full_router.call(call_context).await {
            Ok(CallToolResponse::Complete(result)) => Ok(result),
            Ok(_) => Err("secondary tool returned an unsupported response".to_owned()),
            Err(error) => Err(error.to_string()),
        };
        drop(ct);
        result
    }
}

/// Rejects `soramux_tool_call` names outside the tier/depth-allowed secondary catalog.
fn validate_secondary_call(
    full_router: &ToolRouter<SoramuxMcpServer>,
    allowed: &HashSet<&'static str>,
    name: &str,
) -> Result<(), String> {
    if !allowed.contains(name) {
        return Err(format!(
            "tool `{name}` is not available on this deferred surface"
        ));
    }
    if !full_router.has_route(name) {
        return Err(format!("unknown tool `{name}`"));
    }
    Ok(())
}

#[allow(
    clippy::unused_async_trait_impl,
    reason = "rmcp's #[tool_handler] generates async trait methods without awaits"
)]
#[tool_handler(router = self.tool_router)]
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

/// Validates delegate parameters and builds the typed SDK request.
///
/// `wait_cap` is `Some(server_timeout)` only for `mode = "wait"`; the requested
/// timeout is clamped to the server budget so the daemon responds before the
/// client backstop.
fn prepare_delegate_request(
    session_id: String,
    params: DelegateTaskParams,
    wait_cap: Option<Duration>,
) -> Result<DelegateTaskRequest, String> {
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
    let timeout_ms = match wait_cap {
        Some(cap) => {
            let cap_ms = u32::try_from(cap.as_millis()).unwrap_or(u32::MAX);
            params
                .timeout_ms
                .filter(|timeout| *timeout > 0)
                .map_or(cap_ms, |timeout| timeout.min(cap_ms))
        }
        None => params.timeout_ms.unwrap_or(0),
    };
    Ok(DelegateTaskRequest {
        model_id: params.model_id.unwrap_or_default(),
        reasoning_effort: params.reasoning_effort.unwrap_or_default(),
        role: role.trim().to_owned(),
        isolation: isolation.into(),
        mode: mode.into(),
        timeout_ms,
        runtime_mode: runtime_mode.into(),
        interaction_mode,
        title: params.title.unwrap_or_default(),
        client_request_id: params.client_request_id.unwrap_or_default(),
        ..delegate_request(
            session_id,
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
}

/// The complete agent-facing catalog: 19 eager tools plus the 2 deferred dispatchers.
pub const TOOL_CATALOG: &[&str] = &[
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
    "soramux_tool_call",
    "soramux_tool_search",
];

const FULL_CORE: &[&str] = &[
    "soramux_orchestrator_capabilities",
    "soramux_delegate_task",
    "soramux_task_status",
    "soramux_task_cancel",
    "soramux_ask_human",
    "soramux_report_task_status",
];

const WORKER_BASE: &[&str] = &[
    "soramux_ask_human",
    "soramux_report_task_status",
    "soramux_send_message",
    "soramux_list_messages",
];

const WORKER_DELEGATION: &[&str] = &[
    "soramux_orchestrator_capabilities",
    "soramux_delegate_task",
    "soramux_task_status",
    "soramux_task_cancel",
    "soramux_list_subagents",
];

const WORKER_CORE: &[&str] = &[
    "soramux_ask_human",
    "soramux_report_task_status",
    "soramux_send_message",
];

const SECONDARY: &[&str] = &[
    "soramux_list_subagents",
    "soramux_send_message",
    "soramux_list_messages",
    "soramux_session_cancel",
    "soramux_session_launch",
    "soramux_session_list",
    "soramux_session_read",
    "soramux_session_send",
    "soramux_worktree_analyze",
    "soramux_worktree_list",
    "soramux_worktree_lock",
    "soramux_worktree_prune",
    "soramux_worktree_unlock",
];

fn contains(list: &[&'static str], name: &str) -> bool {
    list.contains(&name)
}

/// Eagerly exposed tool names for one `(tier, surface, depth)` combination.
#[must_use]
pub fn exposed_tools(options: McpOptions) -> HashSet<&'static str> {
    let mut exposed = HashSet::new();
    match (options.tier, options.surface) {
        (McpTierArg::Full, McpSurfaceArg::All) => {
            exposed.extend(
                TOOL_CATALOG
                    .iter()
                    .filter(|name| !contains(&["soramux_tool_call", "soramux_tool_search"], name))
                    .copied(),
            );
        }
        (McpTierArg::Full, McpSurfaceArg::Core) => exposed.extend(FULL_CORE.iter().copied()),
        (McpTierArg::Full, McpSurfaceArg::Deferred) => {
            exposed.extend(FULL_CORE.iter().copied());
            exposed.insert("soramux_tool_search");
            exposed.insert("soramux_tool_call");
        }
        (McpTierArg::Worker, McpSurfaceArg::Core) => exposed.extend(WORKER_CORE.iter().copied()),
        (McpTierArg::Worker, McpSurfaceArg::All) => {
            exposed.extend(WORKER_BASE.iter().copied());
            if options.caller_depth == 1 {
                exposed.extend(WORKER_DELEGATION.iter().copied());
            }
        }
        (McpTierArg::Worker, McpSurfaceArg::Deferred) => {
            exposed.extend(WORKER_BASE.iter().copied());
            if options.caller_depth == 1 {
                exposed.insert("soramux_tool_search");
                exposed.insert("soramux_tool_call");
            }
        }
    }
    exposed
}

/// Secondary tools reachable through `soramux_tool_call`.
#[must_use]
pub fn allowed_secondary(options: McpOptions) -> HashSet<&'static str> {
    let mut allowed = HashSet::new();
    if options.tier == McpTierArg::Full && options.surface == McpSurfaceArg::Deferred {
        allowed.extend(SECONDARY.iter().copied());
    } else if options.tier == McpTierArg::Worker
        && options.surface == McpSurfaceArg::Deferred
        && options.caller_depth == 1
    {
        allowed.extend(WORKER_DELEGATION.iter().copied());
    }
    allowed
}

fn search_tools(
    router: &ToolRouter<SoramuxMcpServer>,
    allowed: &HashSet<&'static str>,
    query: &str,
    category: Option<&str>,
) -> Result<Vec<serde_json::Value>, String> {
    let query = query.trim().to_ascii_lowercase();
    let category = category.map_or(Ok(Category::All), Category::parse)?;
    let results = router
        .list_all()
        .into_iter()
        .filter(|tool| allowed.contains(tool.name.as_ref()))
        .filter(|tool| category.matches(tool.name.as_ref()))
        .filter(|tool| {
            query.is_empty()
                || tool.name.to_ascii_lowercase().contains(&query)
                || tool
                    .description
                    .as_deref()
                    .is_some_and(|description| description.to_ascii_lowercase().contains(&query))
                || schema_names(&tool.input_schema)
                    .iter()
                    .any(|name| name.to_ascii_lowercase().contains(&query))
                || tool
                    .input_schema
                    .get("properties")
                    .is_some_and(|properties| {
                        properties.as_object().is_some_and(|props| {
                            props
                                .keys()
                                .any(|key| key.to_ascii_lowercase().contains(&query))
                        })
                    })
        })
        .map(|tool| {
            serde_json::json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.input_schema,
            })
        })
        .collect();
    Ok(results)
}

fn schema_names(schema: &JsonObject) -> Vec<String> {
    schema
        .get("properties")
        .and_then(|properties| properties.as_object())
        .map_or_default(|props| props.keys().cloned().collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Category {
    Coordination,
    Session,
    Worktree,
    All,
}

impl Category {
    fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Ok(Self::All),
            "coordination" => Ok(Self::Coordination),
            "session" => Ok(Self::Session),
            "worktree" => Ok(Self::Worktree),
            other => Err(format!(
                "unknown category `{other}`; expected coordination, session, worktree or all"
            )),
        }
    }

    fn matches(self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Coordination => {
                name.starts_with("soramux_orchestrator")
                    || name.starts_with("soramux_delegate")
                    || name.starts_with("soramux_task")
                    || name.starts_with("soramux_list_subagents")
                    || name.starts_with("soramux_ask_human")
                    || name.starts_with("soramux_report_task_status")
                    || name.starts_with("soramux_send_message")
                    || name.starts_with("soramux_list_messages")
            }
            Self::Session => name.starts_with("soramux_session"),
            Self::Worktree => name.starts_with("soramux_worktree"),
        }
    }
}

/// Races a blocking RPC against cancellation, a 15s heartbeat interval and the
/// `server_timeout + 5s` client backstop.
///
/// `emit` runs once per 15s beat, and only when the caller supplied a
/// progress token (`has_progress`). Production passes a `Peer::notify_progress`
/// closure; tests pass a counter/channel probe.
async fn race_blocking<F, T, E>(
    call: F,
    ct: CancellationToken,
    server_timeout: Duration,
    has_progress: bool,
    emit: impl Fn(u64) -> E,
) -> Result<T, SdkError>
where
    F: Future<Output = Result<T, SdkError>>,
    E: Future<Output = ()>,
{
    tokio::pin!(call);
    let backstop = tokio::time::sleep(server_timeout + Duration::from_secs(5));
    tokio::pin!(backstop);
    let mut interval = tokio::time::interval_at(
        Instant::now() + Duration::from_secs(15),
        Duration::from_secs(15),
    );
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut step = 0_u64;
    loop {
        tokio::select! {
            result = &mut call => return result,
            () = ct.cancelled() => {
                return Err(SdkError::Unavailable("MCP request cancelled".to_owned()));
            }
            () = &mut backstop => {
                return Err(SdkError::Unavailable(
                    "MCP blocking call exceeded the client backstop".to_owned(),
                ));
            }
            _ = interval.tick() => {
                if has_progress {
                    step += 1;
                    emit(step).await;
                }
            }
        }
    }
}

/// Sends one `notifications/progress` beat when a token is present.
#[expect(
    clippy::cast_precision_loss,
    reason = "MCP progress values are consecutive integer steps"
)]
async fn emit_peer_progress(peer: Peer<RoleServer>, token: Option<ProgressToken>, step: u64) {
    let Some(token) = token else {
        return;
    };
    let _ = peer
        .notify_progress(
            ProgressNotificationParam::new(token, step as f64)
                .with_message("still waiting for the human or child task"),
        )
        .await;
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};

    use rmcp::model::Tool;
    use soramux_sdk::{SoramuxClient, SoramuxClientConfig};

    use super::*;

    fn unmocked_server(options: McpOptions) -> SoramuxMcpServer {
        let socket = std::env::temp_dir().join(format!(
            "soramux-cli-mcp-test-{}-missing.sock",
            std::process::id()
        ));
        let client = SoramuxClient::new(SoramuxClientConfig::from_socket_arg(
            socket.to_string_lossy().into_owned(),
        ))
        .expect("client");
        SoramuxMcpServer::with_options(client, "session-test".to_owned(), options)
    }

    fn tools() -> Vec<Tool> {
        SoramuxMcpServer::full_tool_router().list_all()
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

    fn exposed_names(options: McpOptions) -> BTreeSet<&'static str> {
        exposed_tools(options).into_iter().collect()
    }

    #[test]
    fn exposes_exactly_the_agent_tools() {
        let tools = unmocked_server(McpOptions::default())
            .tool_router
            .list_all();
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
    #[expect(
        clippy::too_many_lines,
        reason = "one explicit expectation per tier/surface/depth combination"
    )]
    fn exposure_matrix_matches_adr_0015() {
        use McpSurfaceArg::{All, Core, Deferred};
        use McpTierArg::{Full, Worker};

        let core_tools = BTreeSet::from([
            "soramux_ask_human",
            "soramux_delegate_task",
            "soramux_orchestrator_capabilities",
            "soramux_report_task_status",
            "soramux_task_cancel",
            "soramux_task_status",
        ]);
        let worker_base = BTreeSet::from([
            "soramux_ask_human",
            "soramux_list_messages",
            "soramux_report_task_status",
            "soramux_send_message",
        ]);
        let delegation = BTreeSet::from([
            "soramux_delegate_task",
            "soramux_list_subagents",
            "soramux_orchestrator_capabilities",
            "soramux_task_cancel",
            "soramux_task_status",
        ]);

        let matrix = [
            (Full, All, 0, {
                let mut expected = core_tools.clone();
                expected.extend([
                    "soramux_list_messages",
                    "soramux_list_subagents",
                    "soramux_send_message",
                    "soramux_session_cancel",
                    "soramux_session_launch",
                    "soramux_session_list",
                    "soramux_session_read",
                    "soramux_session_send",
                    "soramux_worktree_analyze",
                    "soramux_worktree_list",
                    "soramux_worktree_lock",
                    "soramux_worktree_prune",
                    "soramux_worktree_unlock",
                ]);
                expected
            }),
            (Full, All, 1, {
                let mut expected = core_tools.clone();
                expected.extend([
                    "soramux_list_messages",
                    "soramux_list_subagents",
                    "soramux_send_message",
                    "soramux_session_cancel",
                    "soramux_session_launch",
                    "soramux_session_list",
                    "soramux_session_read",
                    "soramux_session_send",
                    "soramux_worktree_analyze",
                    "soramux_worktree_list",
                    "soramux_worktree_lock",
                    "soramux_worktree_prune",
                    "soramux_worktree_unlock",
                ]);
                expected
            }),
            (Full, All, 2, {
                let mut expected = core_tools.clone();
                expected.extend([
                    "soramux_list_messages",
                    "soramux_list_subagents",
                    "soramux_send_message",
                    "soramux_session_cancel",
                    "soramux_session_launch",
                    "soramux_session_list",
                    "soramux_session_read",
                    "soramux_session_send",
                    "soramux_worktree_analyze",
                    "soramux_worktree_list",
                    "soramux_worktree_lock",
                    "soramux_worktree_prune",
                    "soramux_worktree_unlock",
                ]);
                expected
            }),
            (Full, Core, 0, core_tools.clone()),
            (Full, Core, 1, core_tools.clone()),
            (Full, Core, 2, core_tools.clone()),
            (Full, Deferred, 0, {
                let mut expected = core_tools.clone();
                expected.extend(["soramux_tool_call", "soramux_tool_search"]);
                expected
            }),
            (Full, Deferred, 1, {
                let mut expected = core_tools.clone();
                expected.extend(["soramux_tool_call", "soramux_tool_search"]);
                expected
            }),
            (Full, Deferred, 2, {
                let mut expected = core_tools.clone();
                expected.extend(["soramux_tool_call", "soramux_tool_search"]);
                expected
            }),
            (Worker, Core, 0, {
                let mut expected = worker_base.clone();
                expected.remove("soramux_list_messages");
                expected
            }),
            (Worker, Core, 1, {
                let mut expected = worker_base.clone();
                expected.remove("soramux_list_messages");
                expected
            }),
            (Worker, Core, 2, {
                let mut expected = worker_base.clone();
                expected.remove("soramux_list_messages");
                expected
            }),
            (Worker, All, 0, worker_base.clone()),
            (Worker, All, 1, {
                let mut expected = worker_base.clone();
                expected.extend(delegation.clone());
                expected
            }),
            (Worker, All, 2, worker_base.clone()),
            (Worker, Deferred, 0, worker_base.clone()),
            (Worker, Deferred, 1, {
                let mut expected = worker_base.clone();
                expected.extend(["soramux_tool_call", "soramux_tool_search"]);
                expected
            }),
            (Worker, Deferred, 2, worker_base.clone()),
        ];

        for (tier, surface, caller_depth, expected) in matrix {
            let options = McpOptions {
                tier,
                surface,
                caller_depth,
            };
            assert_eq!(
                exposed_names(options),
                expected,
                "{tier:?}/{surface:?}/depth {caller_depth}"
            );
        }
    }

    #[test]
    fn secondary_catalog_is_limited_by_tier_and_depth() {
        let full = allowed_secondary(McpOptions {
            tier: McpTierArg::Full,
            surface: McpSurfaceArg::Deferred,
            caller_depth: 0,
        });
        assert_eq!(full.len(), 13);
        assert!(full.contains("soramux_session_launch"));
        assert!(!full.contains("soramux_delegate_task"));

        let worker_depth1 = allowed_secondary(McpOptions {
            tier: McpTierArg::Worker,
            surface: McpSurfaceArg::Deferred,
            caller_depth: 1,
        });
        assert_eq!(worker_depth1.len(), 5);
        assert!(worker_depth1.contains("soramux_delegate_task"));
        assert!(!worker_depth1.contains("soramux_session_launch"));

        let worker_depth2 = allowed_secondary(McpOptions {
            tier: McpTierArg::Worker,
            surface: McpSurfaceArg::Deferred,
            caller_depth: 2,
        });
        assert!(worker_depth2.is_empty());
    }

    #[test]
    fn schema_payloads_stay_within_budget() {
        let cases = [
            (McpTierArg::Full, McpSurfaceArg::Core, 3 * 1024, "full/core"),
            (
                McpTierArg::Full,
                McpSurfaceArg::Deferred,
                4 * 1024,
                "full/deferred",
            ),
            (McpTierArg::Worker, McpSurfaceArg::Core, 1536, "worker/core"),
        ];
        for (tier, surface, budget, label) in cases {
            let options = McpOptions {
                tier,
                surface,
                caller_depth: 1,
            };
            let server = unmocked_server(options);
            let tools = server.tool_router.list_all();
            let encoded = serde_json::to_string(&tools).expect("serialize tools/list");
            assert!(
                encoded.len() <= budget,
                "{label} serialized to {} bytes, over the {budget}-byte budget",
                encoded.len()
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

    #[test]
    fn delegate_validation_runs_before_rpc() {
        let base = DelegateTaskParams {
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
        };

        let error = prepare_delegate_request(
            "session-test".to_owned(),
            DelegateTaskParams {
                provider: Some("not-a-provider".to_owned()),
                ..base
            },
            None,
        )
        .expect_err("invalid provider");
        assert!(error.contains("unknown provider"), "{error}");

        let error = prepare_delegate_request(
            "session-test".to_owned(),
            DelegateTaskParams {
                provider: None,
                target_cluster_id: Some("bad cluster".to_owned()),
                ..DelegateTaskParams {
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
                }
            },
            None,
        )
        .expect_err("invalid target cluster");
        assert!(error.contains("invalid target cluster"), "{error}");

        let error = prepare_delegate_request(
            "session-test".to_owned(),
            DelegateTaskParams {
                provider_id: Some("Registry:Goose".to_owned()),
                ..DelegateTaskParams {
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
                }
            },
            None,
        )
        .expect_err("invalid provider_id");
        assert!(error.contains("invalid provider_id"), "{error}");
    }

    #[test]
    fn tool_search_matches_name_description_and_parameter_names() {
        let server = unmocked_server(McpOptions {
            tier: McpTierArg::Full,
            surface: McpSurfaceArg::Deferred,
            caller_depth: 0,
        });
        let search = |query: &str, category: Option<&str>| {
            search_tools(
                &server.full_router,
                &server.allowed_secondary,
                query,
                category,
            )
            .expect("search")
        };

        let name = search("SESSION_LAUNCH", None);
        assert_eq!(name.len(), 1);
        assert_eq!(name[0]["name"], "soramux_session_launch");
        assert!(name[0]["description"].is_string());
        assert!(name[0]["input_schema"].get("properties").is_some());

        let description = search("UNLOCK", None);
        let names: BTreeSet<&str> = description
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(names, BTreeSet::from(["soramux_worktree_unlock"]));

        let parameter = search("project_id", None);
        let names: BTreeSet<&str> = parameter
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(names.contains("soramux_worktree_list"));
        assert!(names.contains("soramux_session_list"));
        assert!(!names.contains("soramux_list_subagents"));

        let session = search("", Some("session"));
        let names: BTreeSet<&str> = session
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(
            names,
            BTreeSet::from([
                "soramux_session_cancel",
                "soramux_session_launch",
                "soramux_session_list",
                "soramux_session_read",
                "soramux_session_send",
            ])
        );

        let coordination = search("worktree", Some("coordination"));
        assert_eq!(coordination, Vec::<serde_json::Value>::new());

        let all = search("", Some("all"));
        assert_eq!(all.len(), 13);
    }

    #[test]
    fn tool_search_rejects_unknown_categories() {
        let error = search_tools(
            &SoramuxMcpServer::full_tool_router(),
            &HashSet::new(),
            "",
            Some("networking"),
        )
        .expect_err("invalid category");
        assert!(error.contains("unknown category"), "{error}");
    }

    #[test]
    fn tool_search_never_leaks_eager_tools() {
        let server = unmocked_server(McpOptions {
            tier: McpTierArg::Full,
            surface: McpSurfaceArg::Deferred,
            caller_depth: 0,
        });
        let results = search_tools(&server.full_router, &server.allowed_secondary, "ask", None)
            .expect("search");
        assert!(
            results.is_empty(),
            "soramux_ask_human is eager and must not be discoverable as secondary"
        );
    }

    #[test]
    fn tool_call_guard_rejects_eager_unknown_and_out_of_depth_names() {
        let full_router = SoramuxMcpServer::full_tool_router();
        let full_deferred = allowed_secondary(McpOptions {
            tier: McpTierArg::Full,
            surface: McpSurfaceArg::Deferred,
            caller_depth: 0,
        });
        let worker_depth2 = allowed_secondary(McpOptions {
            tier: McpTierArg::Worker,
            surface: McpSurfaceArg::Deferred,
            caller_depth: 2,
        });

        validate_secondary_call(&full_router, &full_deferred, "soramux_session_launch")
            .expect("secondary tool");
        validate_secondary_call(&full_router, &full_deferred, "soramux_worktree_prune")
            .expect("secondary tool");

        let eager = validate_secondary_call(&full_router, &full_deferred, "soramux_ask_human")
            .expect_err("eager tool");
        assert!(eager.contains("not available on this deferred surface"));

        let unknown = validate_secondary_call(&full_router, &full_deferred, "soramux_nope")
            .expect_err("unknown tool");
        assert!(unknown.contains("not available on this deferred surface"));

        let depth = validate_secondary_call(&full_router, &worker_depth2, "soramux_delegate_task")
            .expect_err("depth-2 worker");
        assert!(depth.contains("not available on this deferred surface"));
    }

    #[test]
    fn secondary_allowlist_names_all_exist_in_the_full_router() {
        let full_router = SoramuxMcpServer::full_tool_router();
        for name in SECONDARY.iter().chain(WORKER_DELEGATION.iter()) {
            assert!(
                full_router.has_route(name),
                "secondary catalog references unknown route {name}"
            );
        }
    }

    mod blocking {
        use std::sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        };

        use super::*;

        fn pending_call() -> impl Future<Output = Result<u8, SdkError>> {
            std::future::pending()
        }

        /// A call that resolves immediately; race must return it unchanged.
        fn immediate_call() -> impl Future<Output = Result<u8, SdkError>> {
            std::future::ready(Ok(7))
        }

        struct DropProbe(Arc<std::sync::atomic::AtomicBool>);

        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        fn counter() -> Arc<AtomicU64> {
            Arc::new(AtomicU64::new(0))
        }

        #[tokio::test(start_paused = true)]
        async fn resolved_call_returns_without_heartbeats() {
            let beats = counter();
            let probe = Arc::clone(&beats);
            let result = race_blocking(
                immediate_call(),
                CancellationToken::new(),
                Duration::from_secs(45),
                true,
                move |_| {
                    let probe = Arc::clone(&probe);
                    async move {
                        probe.fetch_add(1, Ordering::SeqCst);
                    }
                },
            )
            .await;
            assert_eq!(result.expect("resolved"), 7);
            assert_eq!(beats.load(Ordering::SeqCst), 0);
        }

        #[tokio::test(start_paused = true)]
        async fn heartbeats_fire_every_15s_only_with_a_progress_token() {
            let beats = counter();
            let probe = Arc::clone(&beats);
            let ct = CancellationToken::new();
            let call = race_blocking(
                pending_call(),
                ct.clone(),
                Duration::from_secs(45),
                true,
                move |_| {
                    let probe = Arc::clone(&probe);
                    async move {
                        probe.fetch_add(1, Ordering::SeqCst);
                    }
                },
            );
            tokio::pin!(call);
            assert!(matches!(
                futures::poll!(&mut call),
                std::task::Poll::Pending
            ));
            // Beats at 15s and 30s; the next tick would race the 50s backstop.
            tokio::time::advance(Duration::from_secs(16)).await;
            assert!(matches!(
                futures::poll!(&mut call),
                std::task::Poll::Pending
            ));
            tokio::time::advance(Duration::from_secs(15)).await;
            assert!(matches!(
                futures::poll!(&mut call),
                std::task::Poll::Pending
            ));
            assert_eq!(beats.load(Ordering::SeqCst), 2);
            ct.cancel();
            let error = call.await.expect_err("cancelled");
            assert!(matches!(error, SdkError::Unavailable(_)));
        }

        #[tokio::test(start_paused = true)]
        async fn no_heartbeats_without_a_progress_token() {
            let beats = counter();
            let probe = Arc::clone(&beats);
            let ct = CancellationToken::new();
            let call = race_blocking(
                pending_call(),
                ct.clone(),
                Duration::from_secs(45),
                false,
                move |_| {
                    let probe = Arc::clone(&probe);
                    async move {
                        probe.fetch_add(1, Ordering::SeqCst);
                    }
                },
            );
            tokio::pin!(call);
            assert!(matches!(
                futures::poll!(&mut call),
                std::task::Poll::Pending
            ));
            tokio::time::advance(Duration::from_secs(47)).await;
            assert!(matches!(
                futures::poll!(&mut call),
                std::task::Poll::Pending
            ));
            assert_eq!(beats.load(Ordering::SeqCst), 0);
            ct.cancel();
            let error = call.await.expect_err("cancelled");
            assert!(matches!(error, SdkError::Unavailable(_)));
        }

        #[tokio::test(start_paused = true)]
        async fn backstop_fires_at_server_timeout_plus_five_seconds() {
            let beats = counter();
            let probe = Arc::clone(&beats);
            let call = race_blocking(
                pending_call(),
                CancellationToken::new(),
                Duration::from_secs(45),
                true,
                move |_| {
                    let probe = Arc::clone(&probe);
                    async move {
                        probe.fetch_add(1, Ordering::SeqCst);
                    }
                },
            );
            tokio::pin!(call);
            tokio::time::advance(Duration::from_secs(49)).await;
            assert!(matches!(
                futures::poll!(&mut call),
                std::task::Poll::Pending
            ));
            tokio::time::advance(Duration::from_secs(2)).await;
            let error = call.await.expect_err("backstop");
            assert!(
                matches!(error, SdkError::Unavailable(message) if message.contains("backstop"))
            );
        }

        #[tokio::test(start_paused = true)]
        async fn cancellation_drops_the_call_future() {
            let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let probe = DropProbe(Arc::clone(&dropped));
            let call = async move {
                let _probe = probe;
                std::future::pending::<Result<u8, SdkError>>().await
            };
            let ct = CancellationToken::new();
            let ct_for_race = ct.clone();
            let mut race = std::pin::pin!(race_blocking(
                call,
                ct_for_race,
                Duration::from_secs(45),
                false,
                |_| async {},
            ));
            // Ensure the race has polled the call at least once, then cancel it.
            assert!(matches!(
                futures::poll!(&mut race),
                std::task::Poll::Pending
            ));
            ct.cancel();
            let error = race.await.expect_err("cancelled");
            assert!(matches!(error, SdkError::Unavailable(_)));
            assert!(
                dropped.load(Ordering::SeqCst),
                "cancelling must drop the RPC future"
            );
        }
    }
}
