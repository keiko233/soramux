//! Phase 1 ACP E2E gate (docs/SPEC.md §8, docs/protocols/acp-integration.md §3).
//!
//! This test binary has a custom `main` (`harness = false`): invoked with `--mock-acp-agent`
//! it *is* a mock ACP agent built from the official `agent-client-protocol` SDK, speaking real
//! ACP over its stdin/stdout. The daemon spawns it as a custom-command ACP session, so the
//! whole path is exercised: `HostDriver` spawn with a sanitized env → `initialize` →
//! `session/new` (with the injected `soramux mcp` server) → `session/prompt` →
//! streamed `session/update`s → `session/request_permission` → Ask → `ResolveAsk` →
//! the agent observes the chosen option → `fs/write_text_file` inside the worktree succeeds
//! and outside is rejected → `turn_ended`.
#![cfg_attr(not(unix), allow(unused, reason = "the E2E runs on Unix only"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "test binary: panics and prints are the reporting mechanism"
)]
#![allow(clippy::assert_is_empty, reason = "readable scenario assertions")]

mod common;

use std::process::ExitCode;

const TESTS: [&str; 9] = [
    "acp_prompt_permission_ask_resolve_and_fs_sandbox",
    "acp_prompt_attachments_and_inline_references",
    "delegate_child_turn_end_wakes_parent",
    "delegate_wait_returns_early_and_times_out",
    "managed_session_launch_read_send_cancel",
    "operator_terminal_lifecycle_and_ws_pty_auth_matrix",
    "parent_wakeup_queued_while_running",
    "runtime_mode_auto_approves_permission",
    "workspace_invalidated_on_turn_and_tool_completion",
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--mock-acp-agent") {
        return mock_agent::run();
    }
    if args.iter().any(|a| a == "--list") {
        for test in TESTS {
            println!("{test}: test");
        }
        return ExitCode::SUCCESS;
    }
    #[cfg(unix)]
    {
        let filter: Vec<&String> = args
            .iter()
            .skip(1)
            .filter(|a| !a.starts_with('-'))
            .collect();
        if std::env::var_os("RUST_LOG").is_some() {
            tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
                .with_test_writer()
                .init();
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let selected: Vec<&str> = TESTS
            .into_iter()
            .filter(|t| filter.is_empty() || filter.iter().any(|f| t.contains(f.as_str())))
            .collect();
        println!("running {} tests", selected.len());
        let mut failed = 0;
        for test in &selected {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                runtime.block_on(async {
                    match *test {
                        "operator_terminal_lifecycle_and_ws_pty_auth_matrix" => {
                            e2e::operator_terminal_lifecycle_and_ws_pty_auth_matrix().await;
                        }
                        "acp_prompt_attachments_and_inline_references" => {
                            e2e::acp_prompt_attachments_and_inline_references().await;
                        }
                        "delegate_child_turn_end_wakes_parent" => {
                            e2e::delegate_child_turn_end_wakes_parent().await;
                        }
                        "delegate_wait_returns_early_and_times_out" => {
                            e2e::delegate_wait_returns_early_and_times_out().await;
                        }
                        "runtime_mode_auto_approves_permission" => {
                            e2e::runtime_mode_auto_approves_permission().await;
                        }
                        "managed_session_launch_read_send_cancel" => {
                            e2e::managed_session_launch_read_send_cancel().await;
                        }
                        "parent_wakeup_queued_while_running" => {
                            e2e::parent_wakeup_queued_while_running().await;
                        }
                        "workspace_invalidated_on_turn_and_tool_completion" => {
                            e2e::workspace_invalidated_on_turn_and_tool_completion().await;
                        }
                        _ => e2e::acp_prompt_permission_ask_resolve_and_fs_sandbox().await,
                    }
                });
            }));
            if outcome.is_ok() {
                println!("test {test} ... ok");
            } else {
                println!("test {test} ... FAILED");
                failed += 1;
            }
        }
        if failed > 0 {
            println!(
                "\ntest result: FAILED. {} passed; {failed} failed",
                selected.len() - failed
            );
            return ExitCode::FAILURE;
        }
        println!("\ntest result: ok. {} passed; 0 failed", selected.len());
    }
    ExitCode::SUCCESS
}

/// The mock ACP agent (runs in a child process spawned by the daemon).
mod mock_agent {
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::{Arc, Mutex};

    use agent_client_protocol::v1::schema::{
        AgentCapabilities, ContentBlock, ContentChunk, Implementation, InitializeRequest,
        InitializeResponse, McpServer, NewSessionRequest, NewSessionResponse, PermissionOption,
        PermissionOptionKind, PromptCapabilities, PromptRequest, PromptResponse,
        RequestPermissionOutcome, RequestPermissionRequest, SessionConfigOption,
        SessionConfigOptionCategory, SessionConfigSelectOption, SessionMode, SessionModeState,
        SessionNotification, SessionUpdate, SetSessionConfigOptionRequest,
        SetSessionConfigOptionResponse, SetSessionModeRequest, SetSessionModeResponse, StopReason,
        TextContent, ToolCallLocation, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
        ToolKind, WriteTextFileRequest,
    };
    use agent_client_protocol::{Agent, ByteStreams, ErrorCode};
    use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};

    pub const ACP_SESSION: &str = "mock-acp-1";

    #[derive(Debug)]
    struct Observed {
        cwd: Option<PathBuf>,
        mcp: Vec<String>,
        mcp_has_token: bool,
        model: String,
        effort: String,
        prompt_report: String,
    }

    impl Default for Observed {
        fn default() -> Self {
            Self {
                cwd: None,
                mcp: Vec::new(),
                mcp_has_token: false,
                model: "sonnet".to_owned(),
                effort: "high".to_owned(),
                prompt_report: String::new(),
            }
        }
    }

    /// A compact, assertion-friendly description of one `session/prompt` payload.
    fn prompt_report(blocks: &[ContentBlock]) -> String {
        use std::fmt::Write as _;

        let mut text_blocks = 0usize;
        let mut image_blocks = 0usize;
        let mut resource_links = 0usize;
        let mut report = String::new();
        for block in blocks {
            match block {
                ContentBlock::Text(text) => {
                    text_blocks += 1;
                    let has_context = text.text.contains("<soramux_context version=\"1\">");
                    let has_image_meta = text.text.contains("kind=\"image\"");
                    let has_file_meta = text.text.contains("kind=\"file\"");
                    let has_attached_image = text.text.contains("[Attached image ");
                    let has_attached_file = text.text.contains("[Attached file ");
                    let has_inline_token = text.text.contains("[Image: photo.png; ref=att_");
                    let _ = write!(
                        report,
                        "text[context={has_context} imageMeta={has_image_meta} fileMeta={has_file_meta} attachedImage={has_attached_image} attachedFile={has_attached_file} inlineToken={has_inline_token}] "
                    );
                }
                ContentBlock::Image(image) => {
                    image_blocks += 1;
                    let _ = write!(
                        report,
                        "image[mime={} uri={} dataLen={}] ",
                        image.mime_type,
                        image.uri.clone().unwrap_or_default(),
                        image.data.len()
                    );
                }
                ContentBlock::ResourceLink(link) => {
                    resource_links += 1;
                    let _ = write!(
                        report,
                        "link[name={} uri={} mime={}] ",
                        link.name,
                        link.uri,
                        link.mime_type.clone().unwrap_or_default()
                    );
                }
                other => {
                    let _ = write!(report, "other[{other:?}] ");
                }
            }
        }
        let summary = format!(
            "textBlocks={text_blocks} imageBlocks={image_blocks} resourceLinks={resource_links} "
        );
        format!("{summary}{report}")
    }

    fn config_options(model: &str, effort: &str) -> Vec<SessionConfigOption> {
        vec![
            SessionConfigOption::select(
                "model",
                "Model",
                model.to_owned(),
                vec![
                    SessionConfigSelectOption::new("opus", "Opus").description("Most capable"),
                    SessionConfigSelectOption::new("sonnet", "Sonnet").description("Balanced"),
                ],
            )
            .category(SessionConfigOptionCategory::Model),
            SessionConfigOption::select(
                "thought_level",
                "Reasoning Effort",
                effort.to_owned(),
                vec![
                    SessionConfigSelectOption::new("low", "Low"),
                    SessionConfigSelectOption::new("medium", "Medium"),
                    SessionConfigSelectOption::new("high", "High"),
                    SessionConfigSelectOption::new("max", "Max"),
                ],
            )
            .category(SessionConfigOptionCategory::ThoughtLevel),
        ]
    }

    fn chunk(text: &str) -> SessionNotification {
        SessionNotification::new(
            ACP_SESSION,
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new(text),
            ))),
        )
    }

    fn completed_tool_call() -> SessionNotification {
        SessionNotification::new(
            ACP_SESSION,
            SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                "call-completed",
                ToolCallUpdateFields::new()
                    .title("refresh workspace")
                    .kind(ToolKind::Edit)
                    .status(ToolCallStatus::Completed),
            )),
        )
    }

    /// `--slow-on-prompt=<ms>` keeps a prompt turn open for that many milliseconds.
    fn slow_prompt_ms() -> Option<u64> {
        std::env::args().find_map(|arg| {
            let value = arg.strip_prefix("--slow-on-prompt=")?;
            value.parse().ok()
        })
    }

    /// What the agent can see of its own environment (never prints secrets).
    fn env_report() -> String {
        let has = |k: &str| std::env::var(k).is_ok_and(|v| !v.is_empty());
        format!(
            "token={} session_env={} leak={} profile={}",
            has("SORAMUX_SESSION_TOKEN"),
            has("SORAMUX_SESSION_ID") && has("SORAMUX_SOCKET"),
            // Set by cargo for the test process; must not reach a sanitized agent.
            has("CARGO_MANIFEST_DIR"),
            std::env::var("MOCK_PROFILE_VAR").unwrap_or_default(),
        )
    }

    pub fn run() -> ExitCode {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        runtime.block_on(serve());
        ExitCode::SUCCESS
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the mock agent's whole script in one place"
    )]
    async fn serve() {
        let observed: Arc<Mutex<Observed>> = Arc::default();
        let (o1, o2, o3) = (
            Arc::clone(&observed),
            Arc::clone(&observed),
            Arc::clone(&observed),
        );
        let result = Agent
            .v1()
            .name("mock-agent")
            .on_receive_request(
                async |req: InitializeRequest, responder, _cx| {
                    responder.respond(
                        InitializeResponse::new(req.protocol_version)
                            .agent_capabilities(
                                AgentCapabilities::new().prompt_capabilities(
                                    PromptCapabilities::new()
                                        .image(true)
                                        .audio(false)
                                        .embedded_context(true),
                                ),
                            )
                            .agent_info(Implementation::new("mock-agent", "0.1.0")),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: NewSessionRequest, responder, _cx| {
                    let (model, effort) = {
                        let mut seen = o1.lock().unwrap();
                        seen.cwd = Some(req.cwd.clone());
                        for server in &req.mcp_servers {
                            if let McpServer::Stdio(stdio) = server {
                                seen.mcp.push(format!("{}:{}", stdio.name, stdio.args.join(" ")));
                                seen.mcp_has_token |= stdio
                                    .env
                                    .iter()
                                    .any(|v| v.name == "SORAMUX_SESSION_TOKEN" && !v.value.is_empty());
                            }
                        }
                        (seen.model.clone(), seen.effort.clone())
                    };
                    responder.respond(
                        NewSessionResponse::new(ACP_SESSION)
                            .modes(SessionModeState::new(
                                "ask",
                                vec![SessionMode::new("ask", "Ask"), SessionMode::new("code", "Code")],
                            ))
                            .config_options(config_options(&model, &effort)),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async |_req: SetSessionModeRequest, responder, _cx| {
                    responder.respond(SetSessionModeResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: SetSessionConfigOptionRequest, responder, _cx| {
                    let Some(value) = req.value.as_value_id().map(|v| v.0.as_ref()) else {
                        return responder.respond_with_error(agent_client_protocol::Error::new(
                            ErrorCode::INVALID_PARAMS,
                            "expected value_id",
                        ));
                    };
                    let mut seen = o3.lock().unwrap();
                    match req.config_id.0.as_ref() {
                        "model" if matches!(value, "opus" | "sonnet") => {
                            value.clone_into(&mut seen.model);
                        }
                        "thought_level" if matches!(value, "low" | "medium" | "high" | "max") => {
                            value.clone_into(&mut seen.effort);
                        }
                        other => {
                            return responder.respond_with_error(agent_client_protocol::Error::new(
                                ErrorCode::INVALID_PARAMS,
                                format!("unsupported config option `{other}` = `{value}`"),
                            ));
                        }
                    }
                    let opts = config_options(&seen.model, &seen.effort);
                    drop(seen);
                    responder.respond(SetSessionConfigOptionResponse::new(opts))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |req: PromptRequest, responder, cx| {
                    if std::env::args().any(|a| a == "--crash-on-prompt") {
                        // Simulates an agent crash mid-turn (failure isolation gate).
                        std::process::exit(3);
                    }
                    if let Ok(mut seen) = o2.lock() {
                        seen.prompt_report = prompt_report(&req.prompt);
                    }
                    if std::env::args().any(|a| a == "--report-task-on-prompt") {
                        // Delegation fixture: no permission prompt, one result turn.
                        let cx2 = cx.clone();
                        return cx.spawn(async move {
                            let cx = cx2;
                            cx.send_notification(chunk("child result: all checks passed"))?;
                            responder.respond(PromptResponse::new(StopReason::EndTurn))
                        });
                    }
                    if let Some(delay_ms) = slow_prompt_ms() {
                        // Fixture: keep the turn in flight for a deterministic window.
                        let cx2 = cx.clone();
                        return cx.spawn(async move {
                            let cx = cx2;
                            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                            cx.send_notification(chunk("slow result"))?;
                            responder.respond(PromptResponse::new(StopReason::EndTurn))
                        });
                    }
                    let observed = Arc::clone(&o2);
                    let cx2 = cx.clone();
                    // Talking back to the client must happen off the dispatch loop.
                    cx.spawn(async move {
                        let cx = cx2;
                        if std::env::args().any(|a| a == "--completed-tool-on-prompt") {
                            cx.send_notification(completed_tool_call())?;
                        }
                        cx.send_notification(chunk("Hello "))?;
                        cx.send_notification(chunk("world"))?;
                        let permission = cx
                            .send_request(RequestPermissionRequest::new(
                                ACP_SESSION,
                                ToolCallUpdate::new(
                                    "call-1",
                                    ToolCallUpdateFields::new()
                                        .title("Write notes/out.txt")
                                        .kind(ToolKind::Edit)
                                        .locations(vec![ToolCallLocation::new("notes/out.txt")]),
                                ),
                                vec![
                                    PermissionOption::new(
                                        "allow",
                                        "Allow once",
                                        PermissionOptionKind::AllowOnce,
                                    ),
                                    PermissionOption::new(
                                        "reject",
                                        "Reject",
                                        PermissionOptionKind::RejectOnce,
                                    ),
                                ],
                            ))
                            .block_task()
                            .await?;
                        let outcome = match permission.outcome {
                            RequestPermissionOutcome::Selected(s) => s.option_id.0.to_string(),
                            _ => "cancelled".to_owned(),
                        };
                        if outcome == "cancelled" {
                            return responder.respond(PromptResponse::new(StopReason::Cancelled));
                        }

                        let (cwd, mcp, mcp_has_token, model, effort, prompt) = {
                            let seen = observed.lock().unwrap();
                            (
                                seen.cwd.clone().unwrap(),
                                seen.mcp.join(","),
                                seen.mcp_has_token,
                                seen.model.clone(),
                                seen.effort.clone(),
                                seen.prompt_report.clone(),
                            )
                        };
                        let inside = cx
                            .send_request(WriteTextFileRequest::new(
                                ACP_SESSION,
                                cwd.join("notes/out.txt"),
                                "inside",
                            ))
                            .block_task()
                            .await
                            .is_ok();
                        let escape = cx
                            .send_request(WriteTextFileRequest::new(
                                ACP_SESSION,
                                cwd.join("../../outside.txt"),
                                "pwned",
                            ))
                            .block_task()
                            .await;
                        let escape_code = escape.err().map_or(0, |e| i32::from(e.code));
                        cx.send_notification(chunk(&format!(
                            "RESULT outcome={outcome} inside={inside} escape_code={escape_code} mcp={mcp} mcp_token={mcp_has_token} model={model} effort={effort} prompt[{prompt}] {}",
                            env_report()
                        )))?;
                        responder.respond(PromptResponse::new(StopReason::EndTurn))
                    })
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(ByteStreams::new(
                tokio::io::stdout().compat_write(),
                tokio::io::stdin().compat(),
            ))
            .await;
        if let Err(error) = result {
            // The daemon closing our stdin at session stop is expected.
            eprintln!("mock agent finished: {error}");
        }
    }
}

#[cfg(unix)]
mod e2e {
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::Duration;

    use buffa::Message as _;
    use connectrpc::ErrorCode;
    use futures::{SinkExt as _, StreamExt as _};
    use soramux_core::ids::SessionId;
    use soramux_core::storage::{ScrollbackStore as _, SessionStore as _};
    use soramux_proto::v1::__buffa::oneof::daemon_event::Payload;
    use soramux_proto::v1::__buffa::oneof::ws_client_frame::Payload as ClientPayload;
    use soramux_proto::v1::__buffa::oneof::ws_server_frame::Payload as ServerPayload;
    use soramux_proto::v1::{
        AgentProvider, AgentTransport, AskKind, AuthHandshake, CancelManagedSessionRequest,
        CancelPromptRequest, CreateAccountProfileRequest, CreateSessionRequest, DaemonEvent,
        DelegateMode, DelegateTaskRequest, Empty, GetSessionRequest, GetTaskStatusRequest,
        GetTranscriptRequest, LaunchSessionRequest, ListManagedSessionsRequest,
        PermissionOptionKind, PromptStopReason, PtyKind, ReadSessionRequest,
        RegisterProjectRequest, ResolveAskRequest, RuntimeKind, RuntimeMode, SendPromptRequest,
        SendToSessionRequest, Session, SessionStatus, SetSessionModeRequest,
        SetSessionModelRequest, SetSessionRuntimeModeRequest, StopSessionRequest, TaskIsolation,
        TaskWorkState, UploadAttachmentRequest, UpsertCustomAgentRequest, WatchEventsRequest,
        WorkspaceInvalidationKind, WsClientFrame, WsServerFrame,
    };
    use soramux_storage::{HOT_FILE, HotStore, SQLITE_FILE, SqliteStore};
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    use crate::common::{EventStream, TestDaemon, assert_code, git_repo, next_event, wait_for};
    use crate::mock_agent::ACP_SESSION;

    fn is_status(event: &DaemonEvent, session_id: &str, status: SessionStatus) -> bool {
        matches!(&event.payload, Some(Payload::SessionUpserted(s))
            if s.session_id == session_id && s.status == status)
    }

    /// Registers this test binary as an ACP custom agent (the delegation fixtures' launch spec).
    async fn register_mock_agent(daemon: &TestDaemon, slug: &str, extra_args: &str) {
        let exe = std::env::current_exe().unwrap();
        daemon
            .cluster(None)
            .upsert_custom_agent(UpsertCustomAgentRequest {
                slug: slug.to_owned(),
                display_name: "Mock ACP Agent".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                command: vec![
                    exe.display().to_string(),
                    "--mock-acp-agent".to_owned(),
                    extra_args.to_owned(),
                ],
                ..Default::default()
            })
            .await
            .expect("UpsertCustomAgent");
    }

    /// Operator-created ACP mock session (the delegation fixtures' parent).
    async fn create_mock_session(
        daemon: &TestDaemon,
        slug: &str,
        project_id: &str,
        profile_id: &str,
        extra_args: &str,
        runtime_mode: RuntimeMode,
    ) -> Session {
        register_mock_agent(daemon, slug, extra_args).await;
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "delegation fixture".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                provider_id: format!("custom:{slug}"),
                profile_id: profile_id.to_owned(),
                project_id: project_id.to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                runtime_mode: runtime_mode.into(),
                ..Default::default()
            })
            .await
            .expect("CreateSession (mock ACP)")
            .into_owned()
    }

    fn update_text(event: &DaemonEvent) -> Option<String> {
        let Some(Payload::AcpUpdate(update)) = &event.payload else {
            return None;
        };
        let json: serde_json::Value = serde_json::from_str(&update.update_json).ok()?;
        json["content"]["text"].as_str().map(str::to_owned)
    }

    async fn wait_turn_end(
        events: &mut EventStream,
        session_id: &str,
    ) -> (DaemonEvent, Vec<DaemonEvent>) {
        wait_for(
            events,
            |e| matches!(&e.payload, Some(Payload::TurnEnded(t)) if t.session_id == session_id),
        )
        .await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one end-to-end scenario, asserted step by step"
    )]
    pub async fn workspace_invalidated_on_turn_and_tool_completion() {
        let daemon = TestDaemon::start().await;
        let repo = git_repo(daemon.dir.path(), "repo-invalidate");
        let project = daemon
            .workspace(None)
            .register_project(RegisterProjectRequest {
                repo_root: repo.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .await
            .expect("RegisterProject")
            .into_owned();
        let profile = daemon
            .account(None)
            .create_account_profile(CreateAccountProfileRequest {
                name: "invalidate-mock".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let session = create_mock_session(
            &daemon,
            "mock-invalidate",
            &project.project_id,
            &profile.profile_id,
            "--completed-tool-on-prompt",
            RuntimeMode::RUNTIME_MODE_AUTO,
        )
        .await;
        let mut events = daemon
            .session(None)
            .watch_events(WatchEventsRequest::default())
            .await
            .expect("WatchEvents");
        let sid = session.session_id.clone();
        daemon
            .session(None)
            .send_prompt(SendPromptRequest {
                session_id: sid.clone(),
                text: "hello".to_owned(),
                ..Default::default()
            })
            .await
            .expect("SendPrompt");
        let (ended, during) = wait_turn_end(&mut events, &sid).await;
        let Some(Payload::TurnEnded(turn)) = ended.payload else {
            unreachable!()
        };
        assert_eq!(
            turn.stop_reason,
            PromptStopReason::PROMPT_STOP_REASON_END_TURN
        );
        let mut turn_invalidations = Vec::new();
        let mut tool_invalidations = Vec::new();
        for event in &during {
            if let Some(Payload::WorkspaceInvalidated(invalidated)) = &event.payload
                && invalidated.session_id == sid
            {
                match invalidated.reason.as_str() {
                    "turn_ended" => turn_invalidations.push(invalidated.clone()),
                    "tool_completed" => tool_invalidations.push(invalidated.clone()),
                    _ => {}
                }
            }
        }
        // Invalidation events are published after `TurnEnded`; read until both arrive.
        while turn_invalidations.is_empty() || tool_invalidations.is_empty() {
            let event = next_event(&mut events).await;
            if let Some(Payload::WorkspaceInvalidated(invalidated)) = event.payload {
                if invalidated.session_id != sid {
                    continue;
                }
                match invalidated.reason.as_str() {
                    "turn_ended" => turn_invalidations.push(invalidated),
                    "tool_completed" => tool_invalidations.push(invalidated),
                    _ => {}
                }
            }
        }
        let Some(turn_invalidation) = turn_invalidations.first() else {
            unreachable!()
        };
        assert_eq!(
            turn_invalidation.kinds,
            vec![
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_GIT_STATUS,
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_FILES,
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_PR_STATUS,
            ]
        );
        let Some(tool_invalidation) = tool_invalidations.first() else {
            unreachable!()
        };
        assert_eq!(tool_invalidation.kinds, turn_invalidation.kinds);

        daemon
            .session(None)
            .stop_session(StopSessionRequest {
                session_id: sid,
                ..Default::default()
            })
            .await
            .expect("StopSession");
        daemon.stop().await;
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one end-to-end scenario, asserted step by step"
    )]
    pub async fn delegate_child_turn_end_wakes_parent() {
        let daemon = TestDaemon::start().await;
        let repo = git_repo(daemon.dir.path(), "repo-delegate");
        let project = daemon
            .workspace(None)
            .register_project(RegisterProjectRequest {
                repo_root: repo.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let profile = daemon
            .account(None)
            .create_account_profile(CreateAccountProfileRequest {
                name: "mock".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let parent = create_mock_session(
            &daemon,
            "mock-delegate-parent",
            &project.project_id,
            &profile.profile_id,
            "--report-task-on-prompt",
            RuntimeMode::RUNTIME_MODE_AUTO,
        )
        .await;
        let mut events = daemon
            .session(None)
            .watch_events(WatchEventsRequest::default())
            .await
            .expect("WatchEvents");
        let agent_token = daemon.handle().mint_session_token(&parent.session_id, None);

        // A child may never exceed the parent's runtime mode.
        assert_code(
            daemon
                .coordination(Some(&agent_token))
                .delegate_task(DelegateTaskRequest {
                    parent_session_id: parent.session_id.clone(),
                    prompt: "escalate".to_owned(),
                    runtime_mode: RuntimeMode::RUNTIME_MODE_FULL_ACCESS.into(),
                    ..Default::default()
                })
                .await,
            ErrorCode::PermissionDenied,
        );

        // Delegate as the parent agent; the child shares the parent's working directory.
        let delegated = daemon
            .coordination(Some(&agent_token))
            .delegate_task(DelegateTaskRequest {
                parent_session_id: parent.session_id.clone(),
                prompt: "run the checks".to_owned(),
                mode: DelegateMode::DELEGATE_MODE_ASYNC.into(),
                isolation: TaskIsolation::TASK_ISOLATION_SHARED.into(),
                role: "test".to_owned(),
                title: "checks".to_owned(),
                client_request_id: "delegate-e2e-1".to_owned(),
                ..Default::default()
            })
            .await
            .expect("DelegateTask")
            .into_owned();
        assert!(!delegated.task_id.is_empty());
        assert!(!delegated.child_session_id.is_empty());
        assert_eq!(delegated.work_state, TaskWorkState::TASK_WORK_STATE_WORKING);
        assert!(
            delegated.next_hint.contains("do not poll"),
            "{}",
            delegated.next_hint
        );

        // The child's first turn ends without ReportTaskStatus → RESULT_AVAILABLE with the
        // transcript excerpt as the summary.
        let (update, _) = wait_for(&mut events, |e| {
            matches!(&e.payload, Some(Payload::DelegatedTaskUpdated(t))
                if t.task_id == delegated.task_id
                    && t.work_state == TaskWorkState::TASK_WORK_STATE_RESULT_AVAILABLE)
        })
        .await;
        let Some(Payload::DelegatedTaskUpdated(task)) = update.payload else {
            unreachable!()
        };
        assert!(
            task.summary.contains("child result"),
            "summary: {}",
            task.summary
        );

        // `delegated_task_updated` is persisted: replaying from seq 1 sees it again.
        let mut replay = daemon
            .session(None)
            .watch_events(WatchEventsRequest {
                after_seq: 1,
                ..Default::default()
            })
            .await
            .expect("WatchEvents replay");
        wait_for(&mut replay, |e| {
            matches!(&e.payload, Some(Payload::DelegatedTaskUpdated(t))
                if t.task_id == delegated.task_id
                    && t.work_state == TaskWorkState::TASK_WORK_STATE_RESULT_AVAILABLE)
        })
        .await;

        // The parent (idle) is woken with a synthetic prompt turn: the mock agent's reply is
        // streamed back on the parent session.
        wait_for(&mut events, |e| {
            matches!(&e.payload, Some(Payload::AcpUpdate(u))
                if u.session_id == parent.session_id
                    && serde_json::from_str::<serde_json::Value>(&u.update_json)
                        .ok()
                        .and_then(|v| v["content"]["text"].as_str().map(str::to_owned))
                        .is_some_and(|t| t.contains("child result")))
        })
        .await;

        // Status marks the terminal result delivered; retries return the same task.
        let status = daemon
            .coordination(Some(&agent_token))
            .get_task_status(GetTaskStatusRequest {
                session_id: parent.session_id.clone(),
                task_id: delegated.task_id.clone(),
                ..Default::default()
            })
            .await
            .expect("GetTaskStatus")
            .into_owned();
        assert!(status.delivered);
        let retry = daemon
            .coordination(Some(&agent_token))
            .delegate_task(DelegateTaskRequest {
                parent_session_id: parent.session_id.clone(),
                prompt: "run the checks".to_owned(),
                mode: DelegateMode::DELEGATE_MODE_ASYNC.into(),
                client_request_id: "delegate-e2e-1".to_owned(),
                ..Default::default()
            })
            .await
            .expect("idempotent DelegateTask")
            .into_owned();
        assert_eq!(retry.task_id, delegated.task_id);
        assert_eq!(retry.child_session_id, delegated.child_session_id);
    }

    /// `DELEGATE_MODE_WAIT` returns as soon as the child's first turn ends (well before the
    /// timeout) and, when the child never answers, returns `WORKING` after the timeout without
    /// cancelling the task.
    pub async fn delegate_wait_returns_early_and_times_out() {
        let daemon = TestDaemon::start().await;
        let repo = git_repo(daemon.dir.path(), "repo-delegate-wait");
        let project = daemon
            .workspace(None)
            .register_project(RegisterProjectRequest {
                repo_root: repo.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let profile = daemon
            .account(None)
            .create_account_profile(CreateAccountProfileRequest {
                name: "mock-wait".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let parent = create_mock_session(
            &daemon,
            "mock-delegate-wait-parent",
            &project.project_id,
            &profile.profile_id,
            "--report-task-on-prompt",
            RuntimeMode::RUNTIME_MODE_AUTO,
        )
        .await;
        register_mock_agent(
            &daemon,
            "mock-delegate-wait-child",
            "--slow-on-prompt=30000",
        )
        .await;
        let agent_token = daemon.handle().mint_session_token(&parent.session_id, None);

        // Early return: the child answers its first prompt almost immediately.
        let started = std::time::Instant::now();
        let early = daemon
            .coordination(Some(&agent_token))
            .delegate_task(DelegateTaskRequest {
                parent_session_id: parent.session_id.clone(),
                prompt: "finish quickly".to_owned(),
                mode: DelegateMode::DELEGATE_MODE_WAIT.into(),
                timeout_ms: 30_000,
                isolation: TaskIsolation::TASK_ISOLATION_SHARED.into(),
                ..Default::default()
            })
            .await
            .expect("WAIT DelegateTask")
            .into_owned();
        assert_eq!(
            early.work_state,
            TaskWorkState::TASK_WORK_STATE_RESULT_AVAILABLE
        );
        assert!(early.summary.contains("child result"), "{}", early.summary);
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "WAIT returned only after {:?}",
            started.elapsed()
        );

        // Timeout: a child that never answers keeps the task WORKING and is not cancelled.
        let hung = daemon
            .coordination(Some(&agent_token))
            .delegate_task(DelegateTaskRequest {
                parent_session_id: parent.session_id.clone(),
                prompt: "run slowly".to_owned(),
                provider_id: "custom:mock-delegate-wait-child".to_owned(),
                mode: DelegateMode::DELEGATE_MODE_WAIT.into(),
                timeout_ms: 250,
                isolation: TaskIsolation::TASK_ISOLATION_SHARED.into(),
                ..Default::default()
            })
            .await
            .expect("timed-out WAIT DelegateTask")
            .into_owned();
        assert_eq!(
            hung.work_state,
            TaskWorkState::TASK_WORK_STATE_WORKING,
            "WAIT timeout must leave the task running"
        );
        assert!(hung.next_hint.contains("do not poll"), "{}", hung.next_hint);
    }

    /// `RuntimeMode::AUTO` auto-approves an in-worktree `edit` permission request without
    /// asking the human; the request is still recorded, already resolved.
    #[expect(
        clippy::too_many_lines,
        reason = "one end-to-end scenario, asserted step by step"
    )]
    pub async fn runtime_mode_auto_approves_permission() {
        let daemon = TestDaemon::start().await;
        let repo = git_repo(daemon.dir.path(), "repo-runtime-mode");
        let project = daemon
            .workspace(None)
            .register_project(RegisterProjectRequest {
                repo_root: repo.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let profile = daemon
            .account(None)
            .create_account_profile(CreateAccountProfileRequest {
                name: "mock-mode".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let session = create_mock_session(
            &daemon,
            "mock-runtime-mode",
            &project.project_id,
            &profile.profile_id,
            "",
            RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
        )
        .await;
        let mut events = daemon
            .session(None)
            .watch_events(WatchEventsRequest::default())
            .await
            .expect("WatchEvents");

        // Switch the live session to AUTO; the persisted row follows immediately.
        let updated = daemon
            .session(None)
            .set_session_runtime_mode(SetSessionRuntimeModeRequest {
                session_id: session.session_id.clone(),
                runtime_mode: RuntimeMode::RUNTIME_MODE_AUTO.into(),
                ..Default::default()
            })
            .await
            .expect("SetSessionRuntimeMode")
            .into_owned();
        assert_eq!(updated.runtime_mode, RuntimeMode::RUNTIME_MODE_AUTO);
        let reloaded = daemon
            .session(None)
            .get_session(GetSessionRequest {
                session_id: session.session_id.clone(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        assert_eq!(reloaded.runtime_mode, RuntimeMode::RUNTIME_MODE_AUTO);
        wait_for(&mut events, |e| {
            matches!(&e.payload, Some(Payload::SessionUpserted(s))
                if s.session_id == session.session_id
                    && s.runtime_mode == RuntimeMode::RUNTIME_MODE_AUTO)
        })
        .await;

        daemon
            .session(None)
            .send_prompt(SendPromptRequest {
                session_id: session.session_id.clone(),
                text: "write the file".to_owned(),
                ..Default::default()
            })
            .await
            .expect("SendPrompt");
        // No human ask: the mock's follow-up `fs/write_text_file` only runs when the daemon
        // answered the permission request itself. The request is still recorded, already
        // resolved by the runtime-mode policy.
        let (turn, seen) = wait_turn_end(&mut events, &session.session_id).await;
        let ask = seen
            .iter()
            .find_map(|e| match &e.payload {
                Some(Payload::AskCreated(a)) => Some(a.clone()),
                _ => None,
            })
            .expect("auto-approved permission is recorded as a resolved ask");
        assert!(ask.resolved);
        let Some(resolution) = ask.resolution.as_option() else {
            panic!("auto-approved ask carries its resolution");
        };
        assert_eq!(resolution.selected_option_id, "allow");
        assert_eq!(ask.options[0].option_id, "allow");
        assert!(
            seen.iter()
                .any(|e| matches!(&e.payload, Some(Payload::AskResolved(r))
                    if r.ask_id == ask.ask_id && r.selected_option_id == "allow")),
            "the permission ask is auto-resolved"
        );
        assert!(
            !seen.iter().any(|e| is_status(
                e,
                &session.session_id,
                SessionStatus::SESSION_STATUS_WAITING_ASK
            )),
            "AUTO mode never parks the session in WAITING_ASK"
        );
        let Some(Payload::TurnEnded(turn)) = turn.payload else {
            unreachable!()
        };
        assert_eq!(
            turn.stop_reason,
            PromptStopReason::PROMPT_STOP_REASON_END_TURN
        );
        let texts: Vec<String> = seen.iter().filter_map(update_text).collect();
        assert!(
            texts
                .iter()
                .any(|text| text.contains("RESULT outcome=allow inside=true")),
            "{texts:?}"
        );
    }

    /// `LaunchSession` creates a top-level session the caller can list, read, prompt and stop.
    #[expect(
        clippy::too_many_lines,
        reason = "one end-to-end scenario, asserted step by step"
    )]
    pub async fn managed_session_launch_read_send_cancel() {
        let daemon = TestDaemon::start().await;
        let repo = git_repo(daemon.dir.path(), "repo-managed");
        let project = daemon
            .workspace(None)
            .register_project(RegisterProjectRequest {
                repo_root: repo.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let profile = daemon
            .account(None)
            .create_account_profile(CreateAccountProfileRequest {
                name: "mock-managed".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let caller = create_mock_session(
            &daemon,
            "mock-managed-caller",
            &project.project_id,
            &profile.profile_id,
            "--report-task-on-prompt",
            RuntimeMode::RUNTIME_MODE_AUTO,
        )
        .await;
        register_mock_agent(&daemon, "mock-managed-child", "--report-task-on-prompt").await;
        let agent_token = daemon
            .handle()
            .mint_session_token(&caller.session_id, Some(&project.project_id));

        // Launch is idempotent per (caller, client_request_id) and inherits the caller's ceiling.
        let launched = daemon
            .coordination(Some(&agent_token))
            .launch_session(LaunchSessionRequest {
                project_id: project.project_id.clone(),
                provider_id: "custom:mock-managed-child".to_owned(),
                runtime_mode: RuntimeMode::RUNTIME_MODE_AUTO.into(),
                prompt: "work on the repo".to_owned(),
                title: "managed worker".to_owned(),
                client_request_id: "launch-e2e-1".to_owned(),
                ..Default::default()
            })
            .await
            .expect("LaunchSession")
            .into_owned();
        assert!(launched.parent_session_id.is_empty());
        assert_eq!(
            launched.launched_by_session_id, caller.session_id,
            "launch attribution is tracked"
        );
        assert_eq!(launched.runtime_mode, RuntimeMode::RUNTIME_MODE_AUTO);
        let retried = daemon
            .coordination(Some(&agent_token))
            .launch_session(LaunchSessionRequest {
                project_id: project.project_id.clone(),
                provider_id: "custom:mock-managed-child".to_owned(),
                runtime_mode: RuntimeMode::RUNTIME_MODE_AUTO.into(),
                prompt: "work on the repo".to_owned(),
                title: "managed worker".to_owned(),
                client_request_id: "launch-e2e-1".to_owned(),
                ..Default::default()
            })
            .await
            .expect("idempotent LaunchSession")
            .into_owned();
        assert_eq!(retried.session_id, launched.session_id);

        // A ceiling above the caller's is rejected.
        assert_code(
            daemon
                .coordination(Some(&agent_token))
                .launch_session(LaunchSessionRequest {
                    project_id: project.project_id.clone(),
                    provider_id: "custom:mock-managed-child".to_owned(),
                    runtime_mode: RuntimeMode::RUNTIME_MODE_FULL_ACCESS.into(),
                    prompt: "too privileged".to_owned(),
                    ..Default::default()
                })
                .await,
            ErrorCode::PermissionDenied,
        );

        let listed = daemon
            .coordination(Some(&agent_token))
            .list_managed_sessions(ListManagedSessionsRequest {
                caller_session_id: caller.session_id.clone(),
                project_id: project.project_id.clone(),
                ..Default::default()
            })
            .await
            .expect("ListManagedSessions")
            .into_owned();
        assert!(
            listed
                .sessions
                .iter()
                .any(|s| s.session_id == launched.session_id),
            "{:?}",
            listed
                .sessions
                .iter()
                .map(|s| &s.session_id)
                .collect::<Vec<_>>()
        );

        let read = daemon
            .coordination(Some(&agent_token))
            .read_session(ReadSessionRequest {
                caller_session_id: caller.session_id.clone(),
                session_id: launched.session_id.clone(),
                max_transcript_chars: 64,
                ..Default::default()
            })
            .await
            .expect("ReadSession")
            .into_owned();
        assert!(read.last_assistant_text.contains("child result"));
        assert!(read.last_assistant_text.chars().count() <= 64);
        assert_eq!(
            read.session.as_option().map(|s| s.session_id.as_str()),
            Some(launched.session_id.as_str())
        );

        // Send a follow-up prompt, then cancel the active turn and stop the session.
        daemon
            .coordination(Some(&agent_token))
            .send_to_session(SendToSessionRequest {
                caller_session_id: caller.session_id.clone(),
                session_id: launched.session_id.clone(),
                text: "one more turn".to_owned(),
                ..Default::default()
            })
            .await
            .expect("SendToSession");
        let stopped = daemon
            .coordination(Some(&agent_token))
            .cancel_managed_session(CancelManagedSessionRequest {
                caller_session_id: caller.session_id.clone(),
                session_id: launched.session_id.clone(),
                stop: true,
                ..Default::default()
            })
            .await
            .expect("CancelManagedSession(stop)")
            .into_owned();
        assert_eq!(stopped.status, SessionStatus::SESSION_STATUS_STOPPED);
    }

    /// A wakeup produced while the parent's own turn is running is queued and delivered once
    /// that turn ends.
    pub async fn parent_wakeup_queued_while_running() {
        let daemon = TestDaemon::start().await;
        let repo = git_repo(daemon.dir.path(), "repo-queued-wakeup");
        let project = daemon
            .workspace(None)
            .register_project(RegisterProjectRequest {
                repo_root: repo.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let profile = daemon
            .account(None)
            .create_account_profile(CreateAccountProfileRequest {
                name: "mock-queued".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let parent = create_mock_session(
            &daemon,
            "mock-queued-parent",
            &project.project_id,
            &profile.profile_id,
            "--slow-on-prompt=3000",
            RuntimeMode::RUNTIME_MODE_AUTO,
        )
        .await;
        register_mock_agent(&daemon, "mock-queued-child", "--report-task-on-prompt").await;
        let mut events = daemon
            .session(None)
            .watch_events(WatchEventsRequest::default())
            .await
            .expect("WatchEvents");
        let agent_token = daemon.handle().mint_session_token(&parent.session_id, None);

        // Put the parent in a (busy) turn, then delegate: the child finishes while the parent runs.
        daemon
            .session(None)
            .send_prompt(SendPromptRequest {
                session_id: parent.session_id.clone(),
                text: "busy work".to_owned(),
                ..Default::default()
            })
            .await
            .expect("parent SendPrompt");
        let delegated = daemon
            .coordination(Some(&agent_token))
            .delegate_task(DelegateTaskRequest {
                parent_session_id: parent.session_id.clone(),
                prompt: "quick child".to_owned(),
                provider_id: "custom:mock-queued-child".to_owned(),
                mode: DelegateMode::DELEGATE_MODE_ASYNC.into(),
                isolation: TaskIsolation::TASK_ISOLATION_SHARED.into(),
                ..Default::default()
            })
            .await
            .expect("DelegateTask")
            .into_owned();

        wait_for(&mut events, |e| {
            matches!(&e.payload, Some(Payload::DelegatedTaskUpdated(t))
                if t.task_id == delegated.task_id
                    && t.work_state == TaskWorkState::TASK_WORK_STATE_RESULT_AVAILABLE)
        })
        .await;
        // While the parent is still running, the wakeup must not start another turn.
        assert_code(
            daemon
                .session(None)
                .send_prompt(SendPromptRequest {
                    session_id: parent.session_id.clone(),
                    text: "still running".to_owned(),
                    ..Default::default()
                })
                .await,
            ErrorCode::FailedPrecondition,
        );
        // The busy turn ends; the queued wakeup then runs as its own turn (observable as a
        // second `turn_ended` on the parent).
        wait_turn_end(&mut events, &parent.session_id).await;
        let (second_turn, _) = wait_for(&mut events, |e| {
            matches!(&e.payload, Some(Payload::TurnEnded(t))
                if t.session_id == parent.session_id)
        })
        .await;
        assert!(matches!(second_turn.payload, Some(Payload::TurnEnded(_))));
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one end-to-end scenario, asserted step by step"
    )]
    pub async fn acp_prompt_permission_ask_resolve_and_fs_sandbox() {
        let daemon = TestDaemon::start_with(|config| {
            // Any path works: the mock agent records the injected server, it never runs it.
            config.mcp_command = Some("/usr/local/bin/soramux".into());
        })
        .await;
        let repo = git_repo(daemon.dir.path(), "repo");
        let project = daemon
            .workspace(None)
            .register_project(RegisterProjectRequest {
                repo_root: repo.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let profile = daemon
            .account(None)
            .create_account_profile(CreateAccountProfileRequest {
                name: "mock".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                extra_env: HashMap::from([(
                    "MOCK_PROFILE_VAR".to_owned(),
                    "profile-ok".to_owned(),
                )])
                .into_iter()
                .collect(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();

        let mut events = daemon
            .session(None)
            .watch_events(WatchEventsRequest::default())
            .await
            .expect("WatchEvents");

        let exe = std::env::current_exe().unwrap();
        let session = daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "acp e2e".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                profile_id: profile.profile_id.clone(),
                project_id: project.project_id.clone(),
                create_worktree: true,
                custom_command: format!("{} --mock-acp-agent", exe.display()),
                transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                model_id: "opus".to_owned(),
                reasoning_effort: "max".to_owned(),
                ..Default::default()
            })
            .await
            .expect("CreateSession (ACP)")
            .into_owned();
        let sid = session.session_id.clone();
        assert_eq!(session.status, SessionStatus::SESSION_STATUS_IDLE);
        assert_eq!(session.transport, AgentTransport::AGENT_TRANSPORT_ACP);
        assert_eq!(session.acp_session_id, ACP_SESSION);
        assert_eq!(session.current_mode_id, "ask");
        assert_eq!(session.model_id, "opus");
        assert_eq!(session.reasoning_effort, "max");
        assert!(
            session.acp_init_json.contains("mock-agent"),
            "{}",
            session.acp_init_json
        );
        assert!(
            session.acp_init_json.contains("configOptions"),
            "{}",
            session.acp_init_json
        );
        assert!(session.is_worktree);
        let worktree = Path::new(&session.working_dir).to_path_buf();
        assert_eq!(worktree.parent().unwrap(), repo.join(".worktree"));
        wait_for(&mut events, |e| {
            is_status(e, &sid, SessionStatus::SESSION_STATUS_IDLE)
        })
        .await;

        let moded = daemon
            .session(None)
            .set_session_mode(SetSessionModeRequest {
                session_id: sid.clone(),
                mode_id: "code".to_owned(),
                ..Default::default()
            })
            .await
            .expect("SetSessionMode")
            .into_owned();
        assert_eq!(moded.current_mode_id, "code");

        // Live ACP model + effort change via `session/set_config_option`.
        assert_code(
            daemon
                .session(None)
                .set_session_model(SetSessionModelRequest {
                    session_id: sid.clone(),
                    ..Default::default()
                })
                .await,
            ErrorCode::InvalidArgument,
        );
        assert_code(
            daemon
                .session(None)
                .set_session_model(SetSessionModelRequest {
                    session_id: sid.clone(),
                    model_id: "nonexistent-model".to_owned(),
                    ..Default::default()
                })
                .await,
            ErrorCode::FailedPrecondition,
        );
        let switched = daemon
            .session(None)
            .set_session_model(SetSessionModelRequest {
                session_id: sid.clone(),
                model_id: "sonnet".to_owned(),
                reasoning_effort: "medium".to_owned(),
                ..Default::default()
            })
            .await
            .expect("SetSessionModel")
            .into_owned();
        assert_eq!(switched.model_id, "sonnet");
        assert_eq!(switched.reasoning_effort, "medium");
        let reloaded = daemon
            .session(None)
            .get_session(GetSessionRequest {
                session_id: sid.clone(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        assert_eq!(reloaded.model_id, "sonnet");
        assert_eq!(reloaded.reasoning_effort, "medium");

        // Turn 1: prompt → streamed updates → permission ask → WAITING_ASK.
        daemon
            .session(None)
            .send_prompt(SendPromptRequest {
                session_id: sid.clone(),
                text: "do it".to_owned(),
                ..Default::default()
            })
            .await
            .expect("SendPrompt");
        assert_code(
            daemon
                .session(None)
                .send_prompt(SendPromptRequest {
                    session_id: sid.clone(),
                    text: "again".to_owned(),
                    ..Default::default()
                })
                .await,
            ErrorCode::FailedPrecondition,
        );
        let (ask_event, before) = wait_for(
            &mut events,
            |e| matches!(&e.payload, Some(Payload::AskCreated(a)) if a.session_id == sid),
        )
        .await;
        assert!(
            before
                .iter()
                .any(|e| is_status(e, &sid, SessionStatus::SESSION_STATUS_RUNNING))
        );
        let texts: Vec<String> = before.iter().filter_map(update_text).collect();
        assert_eq!(
            texts,
            ["do it", "Hello ", "world"],
            "the daemon echoes the user prompt before streaming agent updates"
        );
        let Some(Payload::AskCreated(ask)) = ask_event.payload else {
            unreachable!()
        };
        assert_eq!(ask.kind, AskKind::ASK_KIND_PERMISSION);
        let option_ids: Vec<&str> = ask.options.iter().map(|o| o.option_id.as_str()).collect();
        assert_eq!(option_ids, ["allow", "reject"]);
        assert_eq!(
            ask.options[0].permission_kind,
            PermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ONCE
        );
        assert!(ask.acp_tool_call_json.contains("call-1"));
        assert!(
            ask.question.contains("Write notes/out.txt"),
            "{}",
            ask.question
        );
        // `ask_created` (CoordinationActor) and `WAITING_ASK` (SessionActor) come from
        // different publishers, so either may be first.
        let waiting =
            |e: &DaemonEvent| is_status(e, &sid, SessionStatus::SESSION_STATUS_WAITING_ASK);
        if !before.iter().any(waiting) {
            wait_for(&mut events, waiting).await;
        }
        let current = daemon
            .session(None)
            .get_session(GetSessionRequest {
                session_id: sid.clone(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        assert_eq!(current.status, SessionStatus::SESSION_STATUS_WAITING_ASK);
        let pending = daemon
            .coordination(None)
            .list_pending_asks(Empty::default())
            .await
            .unwrap()
            .into_owned();
        assert!(pending.asks.iter().any(|a| a.ask_id == ask.ask_id));

        // Only offered options are accepted; then the human allows it.
        assert_code(
            daemon
                .coordination(None)
                .resolve_ask(ResolveAskRequest {
                    ask_id: ask.ask_id.clone(),
                    selected_option_id: "bogus".to_owned(),
                    ..Default::default()
                })
                .await,
            ErrorCode::InvalidArgument,
        );
        daemon
            .coordination(None)
            .resolve_ask(ResolveAskRequest {
                ask_id: ask.ask_id.clone(),
                selected_option_id: "allow".to_owned(),
                resolved_by_client: "e2e".to_owned(),
                ..Default::default()
            })
            .await
            .expect("ResolveAsk");

        let (ended, during) = wait_turn_end(&mut events, &sid).await;
        assert!(during.iter().any(|e| {
            matches!(&e.payload, Some(Payload::AskResolved(r)) if r.ask_id == ask.ask_id && r.selected_option_id == "allow")
        }));
        let result = during
            .iter()
            .filter_map(update_text)
            .find(|t| t.starts_with("RESULT"))
            .expect("the agent reports what it observed before the turn ends");
        for expected in [
            "outcome=allow",
            "inside=true",
            "escape_code=-32602",
            "mcp=soramux:mcp",
            "mcp_token=true",
            "model=sonnet",
            "effort=medium",
            "token=true",
            "session_env=true",
            "leak=false",
            "profile=profile-ok",
        ] {
            assert!(
                result.contains(expected),
                "missing `{expected}` in {result}"
            );
        }
        let Some(Payload::TurnEnded(turn)) = ended.payload else {
            unreachable!()
        };
        assert_eq!(
            turn.stop_reason,
            PromptStopReason::PROMPT_STOP_REASON_END_TURN
        );
        wait_for(&mut events, |e| {
            is_status(e, &sid, SessionStatus::SESSION_STATUS_IDLE)
        })
        .await;
        assert_eq!(
            std::fs::read_to_string(worktree.join("notes/out.txt")).unwrap(),
            "inside"
        );
        assert!(!repo.join("outside.txt").exists(), "fs escape was rejected");

        // The transcript is persisted verbatim with monotonic indices from 1. The daemon's
        // user_message_chunk shares the same counter as agent updates, so they never collide.
        let transcript = daemon
            .session(None)
            .get_transcript(GetTranscriptRequest {
                session_id: sid.clone(),
                ..Default::default()
            })
            .await
            .expect("GetTranscript")
            .into_owned();
        let indices: Vec<u64> = transcript.updates.iter().map(|u| u.index).collect();
        assert_eq!(indices, [1, 2, 3, 4]);
        assert_eq!(transcript.updates[0].kind, "user_message_chunk");
        assert!(transcript.updates[0].update_json.contains("do it"));
        assert!(
            transcript
                .updates
                .iter()
                .skip(1)
                .all(|u| u.kind == "agent_message_chunk")
        );
        assert!(transcript.updates[3].update_json.contains("outcome=allow"));
        assert!(!transcript.has_more);

        // Turn 2: cancelling while the permission is pending answers it `cancelled`.
        daemon
            .session(None)
            .send_prompt(SendPromptRequest {
                session_id: sid.clone(),
                text: "and again".to_owned(),
                ..Default::default()
            })
            .await
            .unwrap();
        let (ask_event, before) = wait_for(
            &mut events,
            |e| matches!(&e.payload, Some(Payload::AskCreated(a)) if a.session_id == sid),
        )
        .await;
        let Some(Payload::AskCreated(second)) = ask_event.payload else {
            unreachable!()
        };
        if !before.iter().any(waiting) {
            wait_for(&mut events, waiting).await;
        }
        daemon
            .session(None)
            .cancel_prompt(CancelPromptRequest {
                session_id: sid.clone(),
                ..Default::default()
            })
            .await
            .expect("CancelPrompt");
        let (ended, during) = wait_turn_end(&mut events, &sid).await;
        let Some(Payload::TurnEnded(turn)) = ended.payload else {
            unreachable!()
        };
        assert_eq!(
            turn.stop_reason,
            PromptStopReason::PROMPT_STOP_REASON_CANCELLED
        );
        let resolved_cancelled = |e: &DaemonEvent| matches!(&e.payload, Some(Payload::AskResolved(r)) if r.ask_id == second.ask_id && r.cancelled);
        if !during.iter().any(resolved_cancelled) {
            wait_for(&mut events, resolved_cancelled).await;
        }
        assert!(
            daemon
                .coordination(None)
                .list_pending_asks(Empty::default())
                .await
                .unwrap()
                .into_owned()
                .asks
                .is_empty()
        );

        // Failure isolation: an agent crashing mid-turn fails only its own session.
        let crashing = daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "crashy".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                profile_id: profile.profile_id.clone(),
                custom_command: format!("{} --mock-acp-agent --crash-on-prompt", exe.display()),
                transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                ..Default::default()
            })
            .await
            .expect("CreateSession (crashing agent)")
            .into_owned();
        daemon
            .session(None)
            .send_prompt(SendPromptRequest {
                session_id: crashing.session_id.clone(),
                text: "boom".to_owned(),
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mut events, |e| {
            is_status(
                e,
                &crashing.session_id,
                SessionStatus::SESSION_STATUS_FAILED,
            )
        })
        .await;
        let survivor = daemon
            .session(None)
            .get_session(GetSessionRequest {
                session_id: sid.clone(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        assert_eq!(survivor.status, SessionStatus::SESSION_STATUS_IDLE);

        daemon
            .session(None)
            .stop_session(StopSessionRequest {
                session_id: sid.clone(),
                ..Default::default()
            })
            .await
            .expect("StopSession");
        let stopped = daemon
            .session(None)
            .get_session(GetSessionRequest {
                session_id: sid.clone(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        assert_eq!(stopped.status, SessionStatus::SESSION_STATUS_STOPPED);
        assert_code(
            daemon
                .session(None)
                .send_prompt(SendPromptRequest {
                    session_id: sid.clone(),
                    text: "too late".to_owned(),
                    ..Default::default()
                })
                .await,
            ErrorCode::FailedPrecondition,
        );
        daemon.stop().await;
    }

    /// Attachments delivered over ACP: image inlining, resource links, enriched text, the
    /// daemon's own `user_message_chunk` rows, and `.soramux-attachments` git exclusion.
    #[expect(
        clippy::too_many_lines,
        reason = "one end-to-end scenario, asserted step by step"
    )]
    pub async fn acp_prompt_attachments_and_inline_references() {
        let daemon = TestDaemon::start_with(|config| {
            config.mcp_command = Some("/usr/local/bin/soramux".into());
        })
        .await;
        let repo = git_repo(daemon.dir.path(), "repo");
        std::fs::write(repo.join("README.md"), "# attach\n").unwrap();
        std::fs::write(repo.join("spec.txt"), "workspace context\n").unwrap();
        let project = daemon
            .workspace(None)
            .register_project(RegisterProjectRequest {
                repo_root: repo.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        let profile = daemon
            .account(None)
            .create_account_profile(CreateAccountProfileRequest {
                name: "attach-mock".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();

        let png: &[u8] = b"\x89PNG\r\n\x1a\nattach-body";
        let image = daemon
            .session(None)
            .upload_attachment(UploadAttachmentRequest {
                name: "photo.png".to_owned(),
                mime_type: "image/png".to_owned(),
                data: png.to_vec(),
                ..Default::default()
            })
            .await
            .expect("upload image")
            .into_owned();
        let pdf: &[u8] = b"%PDF-1.7 attach";
        let document = daemon
            .session(None)
            .upload_attachment(UploadAttachmentRequest {
                name: "spec.pdf".to_owned(),
                mime_type: "application/pdf".to_owned(),
                data: pdf.to_vec(),
                ..Default::default()
            })
            .await
            .expect("upload document")
            .into_owned();
        assert!(image.is_image);
        assert!(!document.is_image);

        let mut events = daemon
            .session(None)
            .watch_events(WatchEventsRequest::default())
            .await
            .expect("WatchEvents");
        let exe = std::env::current_exe().unwrap();
        let session = daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "attachments".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                profile_id: profile.profile_id.clone(),
                project_id: project.project_id.clone(),
                custom_command: format!("{} --mock-acp-agent", exe.display()),
                transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                ..Default::default()
            })
            .await
            .expect("CreateSession (ACP)")
            .into_owned();
        let sid = session.session_id.clone();
        let init: serde_json::Value = serde_json::from_str(&session.acp_init_json).unwrap();
        assert_eq!(init["promptCapabilities"]["image"], true);
        assert_eq!(init["promptCapabilities"]["audio"], false);
        assert_eq!(init["promptCapabilities"]["embeddedContext"], true);
        wait_for(&mut events, |e| {
            is_status(e, &sid, SessionStatus::SESSION_STATUS_IDLE)
        })
        .await;

        let prompt = format!(
            "describe [Image: photo.png; ref={}] and [File: spec.pdf; ref={}] with @spec.txt",
            image.attachment_id, document.attachment_id
        );
        daemon
            .session(None)
            .send_prompt(SendPromptRequest {
                session_id: sid.clone(),
                text: prompt.clone(),
                attachment_ids: vec![image.attachment_id.clone(), document.attachment_id.clone()],
                resource_paths: vec!["spec.txt".to_owned()],
                ..Default::default()
            })
            .await
            .expect("SendPrompt with attachments");

        // The mock agent requests permission before reporting its prompt blocks.
        let (ask_event, _before) = wait_for(
            &mut events,
            |e| matches!(&e.payload, Some(Payload::AskCreated(a)) if a.session_id == sid),
        )
        .await;
        let Some(Payload::AskCreated(ask)) = ask_event.payload else {
            unreachable!()
        };
        daemon
            .coordination(None)
            .resolve_ask(ResolveAskRequest {
                ask_id: ask.ask_id.clone(),
                selected_option_id: "allow".to_owned(),
                resolved_by_client: "e2e".to_owned(),
                ..Default::default()
            })
            .await
            .expect("ResolveAsk");

        let (ended, during) = wait_turn_end(&mut events, &sid).await;
        let Some(Payload::TurnEnded(turn)) = ended.payload else {
            unreachable!()
        };
        assert_eq!(
            turn.stop_reason,
            PromptStopReason::PROMPT_STOP_REASON_END_TURN
        );

        let result = during
            .iter()
            .filter_map(update_text)
            .find(|text| text.starts_with("RESULT"))
            .expect("agent reports its prompt blocks");
        for expected in [
            "textBlocks=1",
            "imageBlocks=1",
            "resourceLinks=2",
            "context=true",
            "imageMeta=true",
            "fileMeta=true",
            "attachedImage=true",
            "attachedFile=true",
            "inlineToken=true",
            "image[mime=image/png",
            "dataLen=",
            "link[name=spec.pdf",
            "mime=application/pdf",
            "link[name=spec.txt",
        ] {
            assert!(
                result.contains(expected),
                "missing `{expected}` in {result}"
            );
        }
        assert!(
            result.contains("context=true"),
            "context block is XML-like and versioned: {result}"
        );

        // Daemon-emitted user updates precede agent output and share one messageId.
        let transcript = daemon
            .session(None)
            .get_transcript(GetTranscriptRequest {
                session_id: sid.clone(),
                ..Default::default()
            })
            .await
            .expect("GetTranscript")
            .into_owned();
        let indices: Vec<u64> = transcript.updates.iter().map(|u| u.index).collect();
        let mut sorted = indices.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(
            sorted, indices,
            "transcript indices stay strictly monotonic"
        );
        let user_updates: Vec<_> = transcript
            .updates
            .iter()
            .filter(|update| update.kind == "user_message_chunk")
            .collect();
        assert_eq!(
            user_updates.len(),
            4,
            "text + 2 attachments + 1 resource path"
        );
        let user_indices: Vec<u64> = user_updates.iter().map(|update| update.index).collect();
        assert_eq!(
            user_indices,
            (1..=4).collect::<Vec<u64>>(),
            "user rows are reserved before the agent's updates"
        );
        let mut message_ids = std::collections::HashSet::new();
        for update in &user_updates {
            let json: serde_json::Value = serde_json::from_str(&update.update_json).unwrap();
            assert_eq!(json["sessionUpdate"], "user_message_chunk");
            let message_id = json["messageId"].as_str().expect("messageId");
            assert!(message_id.starts_with("usr_"), "{message_id}");
            message_ids.insert(message_id.to_owned());
        }
        assert_eq!(message_ids.len(), 1, "all user chunks share one messageId");
        let first: serde_json::Value =
            serde_json::from_str(&transcript.updates[0].update_json).unwrap();
        assert_eq!(first["content"]["type"], "text");
        assert_eq!(first["content"]["text"], prompt);
        let attachment_links: Vec<serde_json::Value> = user_updates
            .iter()
            .map(|update| serde_json::from_str(&update.update_json).unwrap())
            .filter(|json: &serde_json::Value| {
                json["content"]["uri"]
                    .as_str()
                    .is_some_and(|uri| uri.starts_with("soramux-attachment://"))
            })
            .collect();
        assert_eq!(attachment_links.len(), 2);
        assert!(attachment_links.iter().any(|json| json["content"]["uri"]
            == format!("soramux-attachment://{}", image.attachment_id)));
        assert!(attachment_links.iter().any(|json| json["content"]["uri"]
            == format!("soramux-attachment://{}", document.attachment_id)));
        assert!(
            user_updates
                .iter()
                .any(|update| { update.update_json.contains("soramux-workspace://spec.txt") })
        );

        // The session working tree excludes staged attachments from git status.
        let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        assert!(
            exclude
                .lines()
                .any(|line| line.trim() == "/.soramux-attachments/"),
            "{exclude}"
        );

        // Missing attachments fail with NOT_FOUND before any turn starts.
        assert_code(
            daemon
                .session(None)
                .send_prompt(SendPromptRequest {
                    session_id: sid.clone(),
                    text: "dangling".to_owned(),
                    attachment_ids: vec!["att_00000000-0000-7000-8000-000000000000".to_owned()],
                    ..Default::default()
                })
                .await,
            ErrorCode::NotFound,
        );
        // Bare attachment-only prompts are valid ACP turns.
        daemon
            .session(None)
            .send_prompt(SendPromptRequest {
                session_id: sid.clone(),
                attachment_ids: vec![image.attachment_id.clone()],
                ..Default::default()
            })
            .await
            .expect("attachment-only prompt");
        let (ask_event, _before) = wait_for(
            &mut events,
            |e| matches!(&e.payload, Some(Payload::AskCreated(a)) if a.session_id == sid),
        )
        .await;
        let Some(Payload::AskCreated(ask)) = ask_event.payload else {
            unreachable!()
        };
        daemon
            .coordination(None)
            .resolve_ask(ResolveAskRequest {
                ask_id: ask.ask_id.clone(),
                selected_option_id: "allow".to_owned(),
                resolved_by_client: "e2e".to_owned(),
                ..Default::default()
            })
            .await
            .expect("ResolveAsk");
        let (ended, during) = wait_turn_end(&mut events, &sid).await;
        let Some(Payload::TurnEnded(turn)) = ended.payload else {
            unreachable!()
        };
        assert_eq!(
            turn.stop_reason,
            PromptStopReason::PROMPT_STOP_REASON_END_TURN
        );
        let result = during
            .iter()
            .filter_map(update_text)
            .find(|text| text.starts_with("RESULT"))
            .expect("second agent report");
        assert!(result.contains("imageBlocks=1"), "{result}");
        assert!(result.contains("textBlocks=1"), "{result}");

        daemon
            .session(None)
            .stop_session(StopSessionRequest {
                session_id: sid,
                ..Default::default()
            })
            .await
            .expect("StopSession");
        daemon.stop().await;
    }

    type Ws = tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>;

    async fn ws_connect(daemon: &TestDaemon, session_id: &str) -> Ws {
        let soramux_daemon::LocalEndpoint::Unix(path) = &daemon.endpoint else {
            unreachable!()
        };
        let stream = tokio::net::UnixStream::connect(path).await.unwrap();
        let url = format!("ws://localhost/ws/pty?session_id={session_id}&cluster_id=local");
        let (ws, _) = tokio_tungstenite::client_async(url, stream)
            .await
            .expect("WebSocket upgrade over UDS");
        ws
    }

    async fn ws_send(ws: &mut Ws, payload: ClientPayload) {
        let frame = WsClientFrame {
            payload: Some(payload),
            ..Default::default()
        };
        ws.send(WsMessage::Binary(frame.encode_to_vec().into()))
            .await
            .unwrap();
    }

    async fn ws_next(ws: &mut Ws) -> Result<WsServerFrame, Option<CloseCode>> {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(20), ws.next())
                .await
                .expect("ws frame timed out");
            match message {
                Some(Ok(WsMessage::Binary(bytes))) => {
                    return Ok(WsServerFrame::decode_from_slice(&bytes).unwrap());
                }
                Some(Ok(WsMessage::Close(frame))) => return Err(frame.map(|f| f.code)),
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return Err(None),
            }
        }
    }

    async fn ws_auth_raw(
        ws: &mut Ws,
        token: &str,
        replay: bool,
        kind: buffa::EnumValue<PtyKind>,
    ) -> (bool, String) {
        ws_send(
            ws,
            ClientPayload::Auth(Box::new(AuthHandshake {
                bearer_token: token.to_owned(),
                replay_scrollback: replay,
                kind,
                ..Default::default()
            })),
        )
        .await;
        match ws_next(ws).await.expect("auth_ack").payload {
            Some(ServerPayload::AuthAck(ack)) => (ack.ok, ack.message),
            other => panic!("expected auth_ack, got {other:?}"),
        }
    }

    async fn ws_read_until(ws: &mut Ws, needle: &str) -> String {
        let mut out = String::new();
        while !out.contains(needle) {
            match ws_next(ws).await {
                Ok(WsServerFrame {
                    payload: Some(ServerPayload::StdoutData(bytes)),
                    ..
                }) => out.push_str(&String::from_utf8_lossy(&bytes)),
                Ok(_) => {}
                Err(code) => panic!("socket closed ({code:?}) before `{needle}`; got {out:?}"),
            }
        }
        out
    }

    async fn assert_ws_rejected(
        daemon: &TestDaemon,
        session_id: &str,
        token: &str,
        kind: buffa::EnumValue<PtyKind>,
    ) -> String {
        let mut ws = ws_connect(daemon, session_id).await;
        let (ok, message) = ws_auth_raw(&mut ws, token, false, kind).await;
        assert!(!ok, "expected rejection, got ok=true");
        assert_eq!(ws_next(&mut ws).await.unwrap_err(), Some(CloseCode::Policy));
        message
    }

    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end operator terminal and auth matrix scenario"
    )]
    pub async fn operator_terminal_lifecycle_and_ws_pty_auth_matrix() {
        let daemon = TestDaemon::start_with(|config| {
            config.mcp_command = Some("/usr/local/bin/soramux".into());
        })
        .await;
        let profile = daemon
            .account(None)
            .create_account_profile(CreateAccountProfileRequest {
                name: "opterm".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                extra_env: HashMap::from([(
                    "MOCK_PROFILE_VAR".to_owned(),
                    "opterm-profile-ok".to_owned(),
                )])
                .into_iter()
                .collect(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();

        let mut events = daemon
            .session(None)
            .watch_events(WatchEventsRequest::default())
            .await
            .expect("WatchEvents");

        let exe = std::env::current_exe().unwrap();
        let acp_session = daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "acp opterm".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                profile_id: profile.profile_id.clone(),
                custom_command: format!("{} --mock-acp-agent", exe.display()),
                transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                ..Default::default()
            })
            .await
            .expect("CreateSession (ACP)")
            .into_owned();
        let sid = acp_session.session_id.clone();
        assert_eq!(acp_session.status, SessionStatus::SESSION_STATUS_IDLE);

        // --- 1. /ws/pty auth matrix on live ACP session ---
        let agent_token = daemon.handle().mint_session_token(&sid, None);
        // Agent token rejected for explicit PTY_KIND_TERMINAL.
        assert_ws_rejected(
            &daemon,
            &sid,
            &agent_token,
            PtyKind::PTY_KIND_TERMINAL.into(),
        )
        .await;
        // Agent token rejected for UNSPECIFIED on ACP.
        assert_ws_rejected(
            &daemon,
            &sid,
            &agent_token,
            PtyKind::PTY_KIND_UNSPECIFIED.into(),
        )
        .await;
        // Operator rejected for UNSPECIFIED on ACP (must explicitly request TERMINAL).
        let msg = assert_ws_rejected(&daemon, &sid, "", PtyKind::PTY_KIND_UNSPECIFIED.into()).await;
        assert!(msg.contains("PTY_KIND_TERMINAL"), "{msg}");
        // Operator rejected for PTY_KIND_AGENT on ACP.
        assert_ws_rejected(&daemon, &sid, "", PtyKind::PTY_KIND_AGENT.into()).await;
        // Unknown PtyKind rejected.
        assert_ws_rejected(&daemon, &sid, "", buffa::EnumValue::Unknown(99)).await;

        // --- 2. Operator terminal on IDLE ACP session ---
        let mut ws1 = ws_connect(&daemon, &sid).await;
        let (ok, why) = ws_auth_raw(&mut ws1, "", false, PtyKind::PTY_KIND_TERMINAL.into()).await;
        assert!(ok, "operator terminal on IDLE ACP failed: {why}");

        // Not counted in ActiveCount (only the 1 live ACP session is counted).
        let info = daemon
            .cluster(None)
            .get_cluster_info(Empty::default())
            .await
            .unwrap()
            .into_owned();
        assert_eq!(info.active_sessions, 1);

        // Verify env: no SORAMUX_SESSION_TOKEN, profile extra_env present, cwd = working_dir.
        ws_send(
            &mut ws1,
            ClientPayload::StdinData(
                b"echo \"TOK=${SORAMUX_SESSION_TOKEN:-NONE} PROF=${MOCK_PROFILE_VAR:-NONE} CWD=$(pwd)\"\n"
                    .to_vec(),
            ),
        )
        .await;
        let out = ws_read_until(&mut ws1, "PROF=opterm-profile-ok").await;
        assert!(out.contains("TOK=NONE"), "session token leaked: {out}");
        let out_cwd = if out.contains(&acp_session.working_dir) {
            out
        } else {
            ws_read_until(&mut ws1, &acp_session.working_dir).await
        };
        assert!(
            out_cwd.contains(&acp_session.working_dir),
            "expected cwd {} in {out_cwd}",
            acp_session.working_dir
        );

        // Second attach reuses the same OperatorTerminalActor and replays in-memory ring.
        let mut ws_replay = ws_connect(&daemon, &sid).await;
        let (ok, why) =
            ws_auth_raw(&mut ws_replay, "", true, PtyKind::PTY_KIND_TERMINAL.into()).await;
        assert!(ok, "replay attach failed: {why}");
        ws_read_until(&mut ws_replay, "PROF=opterm-profile-ok").await;
        drop(ws_replay);

        // Shell exits cleanly -> ws gets exited{0} + close 1000, ACP session stays IDLE and works.
        ws_send(&mut ws1, ClientPayload::StdinData(b"exit 0\n".to_vec())).await;
        loop {
            match ws_next(&mut ws1).await {
                Ok(WsServerFrame {
                    payload: Some(ServerPayload::Exited(exit)),
                    ..
                }) => {
                    assert_eq!(exit.exit_code, 0);
                    break;
                }
                Ok(_) => {}
                Err(code) => panic!("closed ({code:?}) before exited frame"),
            }
        }
        assert_eq!(
            ws_next(&mut ws1).await.unwrap_err(),
            Some(CloseCode::Normal)
        );

        let still_idle = daemon
            .session(None)
            .get_session(GetSessionRequest {
                session_id: sid.clone(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        assert_eq!(still_idle.status, SessionStatus::SESSION_STATUS_IDLE);

        // --- 3. Operator terminal on RUNNING ACP session (concurrent with in-flight prompt) ---
        daemon
            .session(None)
            .send_prompt(SendPromptRequest {
                session_id: sid.clone(),
                text: "ask".to_owned(),
                ..Default::default()
            })
            .await
            .expect("SendPrompt after operator shell exit");
        let (ask_event, _) = wait_for(
            &mut events,
            |e| matches!(&e.payload, Some(Payload::AskCreated(a)) if a.session_id == sid),
        )
        .await;
        let Some(Payload::AskCreated(ask)) = ask_event.payload else {
            unreachable!()
        };

        // Open a fresh operator terminal while the ACP turn is active.
        let mut ws_running = ws_connect(&daemon, &sid).await;
        let (ok, why) = ws_auth_raw(
            &mut ws_running,
            "",
            false,
            PtyKind::PTY_KIND_TERMINAL.into(),
        )
        .await;
        assert!(ok, "operator terminal on active ACP session failed: {why}");
        ws_send(
            &mut ws_running,
            ClientPayload::StdinData(b"echo running-shell-ok\n".to_vec()),
        )
        .await;
        ws_read_until(&mut ws_running, "running-shell-ok").await;

        // Finish the ACP turn cleanly.
        daemon
            .coordination(None)
            .resolve_ask(ResolveAskRequest {
                ask_id: ask.ask_id,
                selected_option_id: ask.options[0].option_id.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        wait_turn_end(&mut events, &sid).await;
        drop(ws_running);

        // --- 4. Operator terminal on FAILED host ACP session + StopSession teardown ---
        let crashing = daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "crashy opterm".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                profile_id: profile.profile_id.clone(),
                custom_command: format!("{} --mock-acp-agent --crash-on-prompt", exe.display()),
                transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned();
        daemon
            .session(None)
            .send_prompt(SendPromptRequest {
                session_id: crashing.session_id.clone(),
                text: "boom".to_owned(),
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for(&mut events, |e| {
            is_status(
                e,
                &crashing.session_id,
                SessionStatus::SESSION_STATUS_FAILED,
            )
        })
        .await;

        let mut ws_failed = ws_connect(&daemon, &crashing.session_id).await;
        let (ok, why) =
            ws_auth_raw(&mut ws_failed, "", false, PtyKind::PTY_KIND_TERMINAL.into()).await;
        assert!(ok, "operator terminal on FAILED host ACP failed: {why}");
        ws_send(
            &mut ws_failed,
            ClientPayload::StdinData(b"echo failed-session-shell-ok\n".to_vec()),
        )
        .await;
        ws_read_until(&mut ws_failed, "failed-session-shell-ok").await;

        // ActiveCount still reflects only the 1 live ACP session, not the FAILED session's shell.
        let info = daemon
            .cluster(None)
            .get_cluster_info(Empty::default())
            .await
            .unwrap()
            .into_owned();
        assert_eq!(info.active_sessions, 1);

        // StopSession on an already-FAILED session tears down its open OperatorTerminalActor!
        daemon
            .session(None)
            .stop_session(StopSessionRequest {
                session_id: crashing.session_id.clone(),
                ..Default::default()
            })
            .await
            .expect("StopSession on FAILED session");
        loop {
            match ws_next(&mut ws_failed).await {
                Ok(_) => {}
                Err(code) => {
                    assert!(
                        code.is_some(),
                        "expected server close frame when StopSession kills operator terminal"
                    );
                    break;
                }
            }
        }

        // --- 5. No redb scrollback written + works after restart + released container + TERMINAL auth ---
        let data_dir = daemon.data_dir();
        let dir = daemon.stop().await;

        // Confirm zero bytes were persisted to redb scrollback for PTY_KIND_TERMINAL.
        {
            let hot = HotStore::open(&data_dir.join(HOT_FILE)).unwrap();
            assert_eq!(hot.read_scrollback(&sid).await.unwrap(), None);
            assert_eq!(
                hot.read_scrollback(&crashing.session_id).await.unwrap(),
                None
            );
        }

        // Seed a stopped Podman session (released runtime) and a stopped standalone Terminal
        // session directly in SQLite before restarting the daemon.
        let podman_sid = SessionId::new().to_string();
        let term_sid = SessionId::new().to_string();
        {
            let sqlite = SqliteStore::open(&data_dir.join(SQLITE_FILE))
                .await
                .unwrap();
            sqlite
                .upsert_session(
                    &Session {
                        session_id: podman_sid.clone(),
                        cluster_id: "local".to_owned(),
                        title: "released podman".to_owned(),
                        provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                        profile_id: profile.profile_id.clone(),
                        runtime_kind: RuntimeKind::RUNTIME_KIND_PODMAN.into(),
                        container_id: String::new(),
                        working_dir: acp_session.working_dir.clone(),
                        status: SessionStatus::SESSION_STATUS_STOPPED.into(),
                        transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                        created_unix_ms: 1,
                        updated_unix_ms: 1,
                        ..Default::default()
                    },
                    None,
                    Some(1),
                )
                .await
                .unwrap();
            sqlite
                .upsert_session(
                    &Session {
                        session_id: term_sid.clone(),
                        cluster_id: "local".to_owned(),
                        title: "stopped standalone terminal".to_owned(),
                        provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                        provider_id: "terminal".to_owned(),
                        profile_id: String::new(),
                        runtime_kind: RuntimeKind::RUNTIME_KIND_HOST.into(),
                        working_dir: acp_session.working_dir.clone(),
                        status: SessionStatus::SESSION_STATUS_STOPPED.into(),
                        transport: AgentTransport::AGENT_TRANSPORT_TERMINAL.into(),
                        created_unix_ms: 1,
                        updated_unix_ms: 1,
                        ..Default::default()
                    },
                    None,
                    Some(1),
                )
                .await
                .unwrap();
            sqlite.close().await.unwrap();
        }

        // Restart daemon on the same data_dir.
        let restarted = TestDaemon::start_in(dir, |_| {}).await;

        // Operator terminal on the recovered STOPPED host ACP session works after restart.
        let mut ws_post = ws_connect(&restarted, &sid).await;
        let (ok, why) =
            ws_auth_raw(&mut ws_post, "", false, PtyKind::PTY_KIND_TERMINAL.into()).await;
        assert!(ok, "operator terminal after restart failed: {why}");
        ws_send(
            &mut ws_post,
            ClientPayload::StdinData(b"echo after-restart-ok\n".to_vec()),
        )
        .await;
        ws_read_until(&mut ws_post, "after-restart-ok").await;
        drop(ws_post);

        // Container session with released runtime fails with FAILED_PRECONDITION message.
        let podman_msg = assert_ws_rejected(
            &restarted,
            &podman_sid,
            "",
            PtyKind::PTY_KIND_TERMINAL.into(),
        )
        .await;
        assert!(
            podman_msg.contains("runtime released"),
            "unexpected message: {podman_msg}"
        );

        // Standalone TERMINAL session: agent token with UNSPECIFIED resolves to TERMINAL -> rejected!
        let term_agent_token = restarted.handle().mint_session_token(&term_sid, None);
        assert_ws_rejected(
            &restarted,
            &term_sid,
            &term_agent_token,
            PtyKind::PTY_KIND_UNSPECIFIED.into(),
        )
        .await;
        // Operator with PTY_KIND_AGENT on TERMINAL session -> rejected!
        assert_ws_rejected(&restarted, &term_sid, "", PtyKind::PTY_KIND_AGENT.into()).await;
        // Operator with PTY_KIND_TERMINAL on stopped standalone TERMINAL -> rejected!
        let stopped_term_msg =
            assert_ws_rejected(&restarted, &term_sid, "", PtyKind::PTY_KIND_TERMINAL.into()).await;
        assert!(
            stopped_term_msg.contains("stopped"),
            "unexpected message: {stopped_term_msg}"
        );

        restarted.stop().await;
    }
}
