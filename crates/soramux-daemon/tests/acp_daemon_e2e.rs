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

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--mock-acp-agent") {
        return mock_agent::run();
    }
    if args.iter().any(|a| a == "--list") {
        println!("acp_prompt_permission_ask_resolve_and_fs_sandbox: test");
        return ExitCode::SUCCESS;
    }
    #[cfg(unix)]
    {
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
        println!("running 1 test");
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            runtime.block_on(e2e::acp_prompt_permission_ask_resolve_and_fs_sandbox());
        }));
        if outcome.is_err() {
            println!("test acp_prompt_permission_ask_resolve_and_fs_sandbox ... FAILED");
            println!("\ntest result: FAILED. 0 passed; 1 failed");
            return ExitCode::FAILURE;
        }
        println!("test acp_prompt_permission_ask_resolve_and_fs_sandbox ... ok");
        println!("\ntest result: ok. 1 passed; 0 failed");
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
        PermissionOptionKind, PromptRequest, PromptResponse, RequestPermissionOutcome,
        RequestPermissionRequest, SessionConfigOption, SessionConfigOptionCategory,
        SessionConfigSelectOption, SessionMode, SessionModeState, SessionNotification,
        SessionUpdate, SetSessionConfigOptionRequest, SetSessionConfigOptionResponse,
        SetSessionModeRequest, SetSessionModeResponse, StopReason, TextContent, ToolCallUpdate,
        ToolCallUpdateFields, WriteTextFileRequest,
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
    }

    impl Default for Observed {
        fn default() -> Self {
            Self {
                cwd: None,
                mcp: Vec::new(),
                mcp_has_token: false,
                model: "sonnet".to_owned(),
                effort: "high".to_owned(),
            }
        }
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
                            .agent_capabilities(AgentCapabilities::new())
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
                async move |_req: PromptRequest, responder, cx| {
                    if std::env::args().any(|a| a == "--crash-on-prompt") {
                        // Simulates an agent crash mid-turn (failure isolation gate).
                        std::process::exit(3);
                    }
                    let observed = Arc::clone(&o2);
                    let cx2 = cx.clone();
                    // Talking back to the client must happen off the dispatch loop.
                    cx.spawn(async move {
                        let cx = cx2;
                        cx.send_notification(chunk("Hello "))?;
                        cx.send_notification(chunk("world"))?;
                        let permission = cx
                            .send_request(RequestPermissionRequest::new(
                                ACP_SESSION,
                                ToolCallUpdate::new(
                                    "call-1",
                                    ToolCallUpdateFields::new().title("Write notes/out.txt"),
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

                        let (cwd, mcp, mcp_has_token, model, effort) = {
                            let seen = observed.lock().unwrap();
                            (
                                seen.cwd.clone().unwrap(),
                                seen.mcp.join(","),
                                seen.mcp_has_token,
                                seen.model.clone(),
                                seen.effort.clone(),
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
                            "RESULT outcome={outcome} inside={inside} escape_code={escape_code} mcp={mcp} mcp_token={mcp_has_token} model={model} effort={effort} {}",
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

    use connectrpc::ErrorCode;
    use soramux_proto::v1::__buffa::oneof::daemon_event::Payload;
    use soramux_proto::v1::{
        AgentProvider, AgentTransport, AskKind, CancelPromptRequest, CreateAccountProfileRequest,
        CreateSessionRequest, DaemonEvent, Empty, GetSessionRequest, GetTranscriptRequest,
        PermissionOptionKind, PromptStopReason, RegisterProjectRequest, ResolveAskRequest,
        SendPromptRequest, SessionStatus, SetSessionModeRequest, SetSessionModelRequest,
        StopSessionRequest, WatchEventsRequest,
    };

    use crate::common::{EventStream, TestDaemon, assert_code, git_repo, wait_for};
    use crate::mock_agent::ACP_SESSION;

    fn is_status(event: &DaemonEvent, session_id: &str, status: SessionStatus) -> bool {
        matches!(&event.payload, Some(Payload::SessionUpserted(s))
            if s.session_id == session_id && s.status == status)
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
        assert_eq!(texts, ["Hello ", "world"], "updates stream before the ask");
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

        // The transcript is persisted verbatim with monotonic indices from 1.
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
        assert_eq!(indices, [1, 2, 3]);
        assert!(
            transcript
                .updates
                .iter()
                .all(|u| u.kind == "agent_message_chunk")
        );
        assert!(transcript.updates[2].update_json.contains("outcome=allow"));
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
}
