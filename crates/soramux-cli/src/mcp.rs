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

use crate::cli::{parse_provider, parse_runtime};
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

    /// Delegate a sub-task to a new child session.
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
        let response = self
            .client
            .delegate_task(delegate_request(
                self.session_id.clone(),
                params.prompt,
                provider,
                provider_id,
                params.profile_id,
                runtime,
                params.project_id,
                params.target_cluster_id,
                params.create_worktree,
            ))
            .await
            .map_err(|error| format_sdk_error(&error))?;
        json_result(&response)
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
    fn exposes_exactly_the_ten_agent_tools() {
        let tools = tools();
        assert_eq!(tools.len(), 10);
        let names: BTreeSet<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        assert_eq!(
            names,
            BTreeSet::from([
                "soramux_ask_human",
                "soramux_delegate_task",
                "soramux_list_messages",
                "soramux_report_task_status",
                "soramux_send_message",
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
        assert_eq!(
            required(&tool_by_name("soramux_list_messages")),
            BTreeSet::new()
        );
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
            }))
            .await
            .expect_err("invalid provider_id");
        assert!(error.contains("invalid provider_id"), "{error}");
    }
}
