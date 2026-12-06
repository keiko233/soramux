//! ACP client E2E against an in-process mock agent built from the official SDK
//! (docs/protocols/acp-integration.md §3, Phase 1 gate).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test helpers outside #[test] fns panic on setup failure"
)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::v1::schema::{
    AgentCapabilities, AuthMethod, AuthMethodAgent, CloseSessionRequest, CloseSessionResponse,
    ContentBlock, ContentChunk, CreateTerminalRequest, Implementation, InitializeRequest,
    InitializeResponse, LoadSessionRequest, LoadSessionResponse, NewSessionRequest,
    NewSessionResponse, PermissionOption, PermissionOptionKind, PromptRequest, PromptResponse,
    ReadTextFileRequest, RequestPermissionOutcome, RequestPermissionRequest, SessionCapabilities,
    SessionCloseCapabilities, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigSelectOption, SessionMode, SessionModeState, SessionNotification,
    SessionSystemPromptCapabilities, SessionUpdate, SetSessionModeRequest, SetSessionModeResponse,
    StopReason, SystemPrompt, SystemPromptMode, TerminalOutputRequest, TextContent, ToolCallUpdate,
    ToolCallUpdateFields, WaitForTerminalExitRequest, WriteTextFileRequest,
};
use agent_client_protocol::{Agent, ByteStreams, ErrorCode};
use tokio::io::{DuplexStream, ReadHalf, WriteHalf};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};

use soramux_core::proto::{CapabilitySource, PromptStopReason, SendPromptRequest};
use soramux_runtime::acp::{
    AcpClientEvent, AcpPermissionDecision, AcpPermissionPrompt, AcpSessionConfig, AcpSessionHandle,
    config_options_to_probe_outcome,
};

const ACP_SESSION: &str = "acp-sess-1";
const TIMEOUT: Duration = Duration::from_secs(10);

/// What the mock agent observed from the client.
#[derive(Debug, Default)]
struct AgentLog {
    cwd: Option<PathBuf>,
    mode: Option<String>,
    prompt_kinds: Vec<String>,
    permission_outcomes: Vec<String>,
    inside_read: Option<String>,
    escape_error: Option<(i32, String)>,
    read_escape_error: Option<i32>,
    terminal_output: Option<String>,
}

type Log = Arc<Mutex<AgentLog>>;

fn chunk(text: &str) -> SessionNotification {
    SessionNotification::new(
        ACP_SESSION,
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
            text,
        )))),
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "the mock agent's whole script in one place"
)]
async fn run_mock_agent(
    reader: ReadHalf<DuplexStream>,
    writer: WriteHalf<DuplexStream>,
    outside: PathBuf,
    log: Log,
) {
    let (l1, l2, l3) = (Arc::clone(&log), Arc::clone(&log), Arc::clone(&log));
    let result = Agent
        .v1()
        .name("mock-agent")
        .on_receive_request(
            async |req: InitializeRequest, responder, _cx| {
                assert!(req.client_capabilities.fs.read_text_file);
                assert!(req.client_capabilities.fs.write_text_file);
                assert!(req.client_capabilities.terminal);
                responder.respond(
                    InitializeResponse::new(req.protocol_version)
                        .agent_capabilities(AgentCapabilities::new())
                        .agent_info(Implementation::new("mock-agent", "1.2.3")),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: NewSessionRequest, responder, _cx| {
                l1.lock().unwrap().cwd = Some(req.cwd.clone());
                responder.respond(NewSessionResponse::new(ACP_SESSION).modes(
                    SessionModeState::new(
                        "ask",
                        vec![
                            SessionMode::new("ask", "Ask"),
                            SessionMode::new("code", "Code"),
                        ],
                    ),
                ))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: SetSessionModeRequest, responder, _cx| {
                l2.lock().unwrap().mode = Some(req.mode_id.0.to_string());
                responder.respond(SetSessionModeResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: PromptRequest, responder, cx| {
                let log = Arc::clone(&l3);
                let outside = outside.clone();
                {
                    let mut log = log.lock().unwrap();
                    log.prompt_kinds = req
                        .prompt
                        .iter()
                        .map(|b| match b {
                            ContentBlock::Text(t) => format!("text:{}", t.text),
                            ContentBlock::ResourceLink(r) => format!("link:{}", r.uri),
                            _ => "other".to_owned(),
                        })
                        .collect();
                }
                // Talking back to the client must happen off the dispatch loop.
                let cx2 = cx.clone();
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
                    log.lock()
                        .unwrap()
                        .permission_outcomes
                        .push(outcome.clone());
                    if outcome == "cancelled" {
                        return responder.respond(PromptResponse::new(StopReason::Cancelled));
                    }

                    let cwd = log.lock().unwrap().cwd.clone().unwrap();
                    cx.send_request(WriteTextFileRequest::new(
                        ACP_SESSION,
                        cwd.join("notes/out.txt"),
                        "inside",
                    ))
                    .block_task()
                    .await?;
                    let read = cx
                        .send_request(ReadTextFileRequest::new(
                            ACP_SESSION,
                            cwd.join("notes/out.txt"),
                        ))
                        .block_task()
                        .await?;
                    log.lock().unwrap().inside_read = Some(read.content);

                    let escape = cx
                        .send_request(WriteTextFileRequest::new(
                            ACP_SESSION,
                            cwd.join("../outside.txt"),
                            "pwned",
                        ))
                        .block_task()
                        .await
                        .expect_err("escape must be rejected");
                    log.lock().unwrap().escape_error =
                        Some((i32::from(escape.code), escape.message));
                    let read_escape = cx
                        .send_request(ReadTextFileRequest::new(ACP_SESSION, outside.clone()))
                        .block_task()
                        .await
                        .expect_err("escape must be rejected");
                    log.lock().unwrap().read_escape_error = Some(i32::from(read_escape.code));

                    let term = cx
                        .send_request(
                            CreateTerminalRequest::new(ACP_SESSION, "sh")
                                .args(vec!["-c".to_owned(), "echo term-ok; pwd".to_owned()]),
                        )
                        .block_task()
                        .await?;
                    cx.send_request(WaitForTerminalExitRequest::new(
                        ACP_SESSION,
                        term.terminal_id.clone(),
                    ))
                    .block_task()
                    .await?;
                    let output = cx
                        .send_request(TerminalOutputRequest::new(ACP_SESSION, term.terminal_id))
                        .block_task()
                        .await?;
                    log.lock().unwrap().terminal_output = Some(output.output);

                    cx.send_notification(chunk(&format!("chose:{outcome}")))?;
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(ByteStreams::new(writer.compat_write(), reader.compat()))
        .await;
    if let Err(e) = result {
        // The client closing the pipe at shutdown is expected.
        eprintln!("mock agent finished: {e}");
    }
}

async fn next_event(events: &mut UnboundedReceiver<AcpClientEvent>) -> AcpClientEvent {
    tokio::time::timeout(TIMEOUT, events.recv())
        .await
        .expect("event timed out")
        .expect("event channel closed")
}

async fn next_permission(
    events: &mut UnboundedReceiver<AcpClientEvent>,
    texts: &mut Vec<String>,
) -> AcpPermissionPrompt {
    loop {
        match next_event(events).await {
            AcpClientEvent::Update(u) => texts.push(u.update_json),
            AcpClientEvent::PermissionRequested(p) => return p,
            AcpClientEvent::Disconnected { error } => panic!("disconnected: {error:?}"),
        }
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario, asserted step by step"
)]
async fn prompt_permission_fs_and_terminal_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let wt = tmp.path().join("repo/.worktree/feat");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join("README.md"), "readme").unwrap();
    let outside = tmp.path().join("repo/.worktree/secret.txt");
    std::fs::write(&outside, "secret").unwrap();
    let wt = wt.canonicalize().unwrap();

    let (client_io, agent_io) = tokio::io::duplex(64 * 1024);
    let (agent_r, agent_w) = tokio::io::split(agent_io);
    let log: Log = Arc::default();
    let agent = tokio::spawn(run_mock_agent(
        agent_r,
        agent_w,
        outside.clone(),
        Arc::clone(&log),
    ));

    let mut env = BTreeMap::new();
    env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
    let mut config = AcpSessionConfig::new("sess-1", &wt, env);
    config.first_index = 10;
    let (client_r, client_w) = tokio::io::split(client_io);
    let (handle, info, mut events) = tokio::time::timeout(
        TIMEOUT,
        AcpSessionHandle::connect(client_w, client_r, config),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(info.acp_session_id, ACP_SESSION);
    assert_eq!(handle.acp_session_id(), ACP_SESSION);
    assert_eq!(info.protocol_version, 1);
    assert_eq!(info.agent_name.as_deref(), Some("mock-agent"));
    assert_eq!(info.current_mode_id.as_deref(), Some("ask"));
    assert!(info.modes_json.as_deref().unwrap().contains("\"code\""));
    assert!(!info.resumed);
    assert_eq!(log.lock().unwrap().cwd.as_deref(), Some(wt.as_path()));

    handle.set_mode("code").await.unwrap();
    assert_eq!(log.lock().unwrap().mode.as_deref(), Some("code"));

    let handle = Arc::new(handle);
    let prompting = Arc::clone(&handle);
    let turn = tokio::spawn(async move {
        prompting
            .prompt(&SendPromptRequest {
                text: "do it".to_owned(),
                resource_paths: vec!["README.md".to_owned()],
                ..Default::default()
            })
            .await
    });

    // Streamed updates arrive verbatim with monotonic indices, then the permission ask.
    let first = match next_event(&mut events).await {
        AcpClientEvent::Update(u) => u,
        other => panic!("expected update, got {other:?}"),
    };
    assert_eq!(first.session_id, "sess-1");
    assert_eq!(first.index, 10);
    assert_eq!(first.kind, "agent_message_chunk");
    assert_eq!(first.acp_protocol_version, 1);
    assert!(first.unix_ms > 0);
    let raw: serde_json::Value = serde_json::from_str(&first.update_json).unwrap();
    assert_eq!(raw["sessionUpdate"], "agent_message_chunk");
    assert_eq!(raw["content"]["text"], "Hello ");

    let mut texts = Vec::new();
    let prompt = next_permission(&mut events, &mut texts).await;
    assert_eq!(texts.len(), 1, "second chunk precedes the permission ask");
    assert_eq!(prompt.session_id, "sess-1");
    assert_eq!(prompt.acp_session_id, ACP_SESSION);
    assert!(prompt.tool_call_json.contains("call-1"));
    let kinds: Vec<_> = prompt.options.iter().map(|o| o.kind.as_str()).collect();
    assert_eq!(kinds, ["allow_once", "reject_once"]);
    assert!(!prompt.has_option("bogus"));
    prompt
        .resolve(AcpPermissionDecision::Selected("allow".to_owned()))
        .unwrap();

    let ended = tokio::time::timeout(TIMEOUT, turn)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(ended.session_id, "sess-1");
    assert_eq!(
        ended.stop_reason.as_known(),
        Some(PromptStopReason::PROMPT_STOP_REASON_END_TURN)
    );
    assert_eq!(ended.error_message, "");

    match next_event(&mut events).await {
        AcpClientEvent::Update(u) => {
            assert_eq!(u.index, 12);
            assert!(u.update_json.contains("chose:allow"), "{}", u.update_json);
        }
        other => panic!("expected final update, got {other:?}"),
    }

    {
        let log = log.lock().unwrap();
        let readme_uri = format!("file://{}", wt.join("README.md").display());
        assert_eq!(
            log.prompt_kinds,
            ["text:do it".to_owned(), format!("link:{readme_uri}")]
        );
        assert_eq!(log.permission_outcomes, ["allow"]);
        assert_eq!(log.inside_read.as_deref(), Some("inside"));
        let (code, message) = log.escape_error.clone().unwrap();
        assert_eq!(code, -32602, "{message}");
        assert!(message.contains("escapes"), "{message}");
        assert_eq!(log.read_escape_error, Some(-32602));
        let term = log.terminal_output.clone().unwrap();
        assert!(term.contains("term-ok"), "{term}");
        assert!(term.contains(&*wt.to_string_lossy()), "{term}");
    }
    assert_eq!(
        std::fs::read_to_string(wt.join("notes/out.txt")).unwrap(),
        "inside"
    );
    assert!(!tmp.path().join("repo/.worktree/outside.txt").exists());

    // Second turn: cancelling answers the pending permission ask with `cancelled`.
    let prompting = Arc::clone(&handle);
    let turn = tokio::spawn(async move {
        prompting
            .prompt(&SendPromptRequest {
                text: "again".to_owned(),
                ..Default::default()
            })
            .await
    });
    let mut texts = Vec::new();
    let pending = next_permission(&mut events, &mut texts).await;
    handle.cancel().unwrap();
    let ended = tokio::time::timeout(TIMEOUT, turn)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        ended.stop_reason.as_known(),
        Some(PromptStopReason::PROMPT_STOP_REASON_CANCELLED)
    );
    assert!(pending.resolve(AcpPermissionDecision::Cancelled).is_err());
    assert_eq!(
        log.lock().unwrap().permission_outcomes,
        ["allow", "cancelled"]
    );

    // Invalid prompts are rejected locally.
    assert!(
        handle
            .prompt(&SendPromptRequest {
                resource_paths: vec!["../secret.txt".to_owned()],
                text: "x".to_owned(),
                ..Default::default()
            })
            .await
            .is_err()
    );
    assert!(handle.prompt(&SendPromptRequest::default()).await.is_err());

    handle.shutdown().await;
    handle.shutdown().await;
    loop {
        if let AcpClientEvent::Disconnected { .. } = next_event(&mut events).await {
            break;
        }
    }
    tokio::time::timeout(TIMEOUT, agent).await.unwrap().unwrap();
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "the probe mock advertises each capability independently"
)]
#[derive(Debug, Clone, Copy, Default)]
struct ProbeAgentOptions {
    advertise_close: bool,
    advertise_system_prompt: bool,
    advertise_load_session: bool,
    require_auth: bool,
}

/// Whether a lifecycle request carried a system prompt (distinguishes "not reached", "omitted",
/// and "attached" with the full payload).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum ObservedPrompt {
    #[default]
    NotReached,
    Omitted,
    Attached(Box<SystemPrompt>),
}

impl ObservedPrompt {
    fn from_request(prompt: Option<SystemPrompt>) -> Self {
        prompt.map_or(Self::Omitted, |prompt| Self::Attached(Box::new(prompt)))
    }
}

#[derive(Debug, Default)]
struct ProbeAgentLog {
    fs_read: Option<bool>,
    fs_write: Option<bool>,
    terminal: Option<bool>,
    cwd: Option<PathBuf>,
    mcp_servers_len: Option<usize>,
    init_calls: u32,
    new_session_calls: u32,
    close_session_calls: u32,
    prompt_calls: u32,
    system_prompt_on_new: ObservedPrompt,
    system_prompt_on_load: ObservedPrompt,
}

#[expect(
    clippy::too_many_lines,
    reason = "the probe mock agent's whole script in one place"
)]
async fn run_probe_mock_agent(
    reader: ReadHalf<DuplexStream>,
    writer: WriteHalf<DuplexStream>,
    options: ProbeAgentOptions,
    log: Arc<Mutex<ProbeAgentLog>>,
) {
    let ProbeAgentOptions {
        advertise_close,
        advertise_system_prompt,
        advertise_load_session,
        require_auth,
    } = options;
    let (l1, l2, l3, l4, l5) = (
        Arc::clone(&log),
        Arc::clone(&log),
        Arc::clone(&log),
        Arc::clone(&log),
        Arc::clone(&log),
    );
    let _ = Agent
        .v1()
        .name("mock-probe-agent")
        .on_receive_request(
            async move |req: InitializeRequest, responder, _cx| {
                {
                    let mut g = l1.lock().unwrap();
                    g.init_calls += 1;
                    g.fs_read = Some(req.client_capabilities.fs.read_text_file);
                    g.fs_write = Some(req.client_capabilities.fs.write_text_file);
                    g.terminal = Some(req.client_capabilities.terminal);
                }
                let mut session_caps = SessionCapabilities::new();
                if advertise_close {
                    session_caps = session_caps.close(SessionCloseCapabilities::new());
                }
                if advertise_system_prompt {
                    session_caps =
                        session_caps.system_prompt(SessionSystemPromptCapabilities::new());
                }
                let caps = AgentCapabilities::new()
                    .load_session(advertise_load_session)
                    .session_capabilities(session_caps);
                let mut resp = InitializeResponse::new(req.protocol_version)
                    .agent_capabilities(caps)
                    .agent_info(Implementation::new("mock-probe-agent", "0.9.0"));
                if require_auth {
                    resp = resp.auth_methods(vec![AuthMethod::Agent(AuthMethodAgent::new(
                        "oauth",
                        "Sign in with OAuth",
                    ))]);
                }
                responder.respond(resp)
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: NewSessionRequest, responder, _cx| {
                {
                    let mut g = l2.lock().unwrap();
                    g.new_session_calls += 1;
                    g.cwd = Some(req.cwd.clone());
                    g.mcp_servers_len = Some(req.mcp_servers.len());
                    g.system_prompt_on_new =
                        ObservedPrompt::from_request(req.system_prompt.clone());
                }
                if require_auth {
                    return responder.respond_with_error(agent_client_protocol::Error::new(
                        ErrorCode::AUTH_REQUIRED,
                        "login required before creating a session",
                    ));
                }
                let config_options = vec![
                    SessionConfigOption::select(
                        "model",
                        "Model",
                        "claude-sonnet-4",
                        vec![
                            SessionConfigSelectOption::new("claude-sonnet-4", "Claude Sonnet 4")
                                .description("Balanced coding model"),
                            SessionConfigSelectOption::new("claude-opus-4", "Claude Opus 4")
                                .description("Deep reasoning model"),
                        ],
                    )
                    .category(SessionConfigOptionCategory::Model),
                    SessionConfigOption::select(
                        "thought_level",
                        "Effort",
                        "medium",
                        vec![
                            SessionConfigSelectOption::new("low", "Low"),
                            SessionConfigSelectOption::new("medium", "Medium"),
                            SessionConfigSelectOption::new("high", "High"),
                        ],
                    )
                    .category(SessionConfigOptionCategory::ThoughtLevel),
                ];
                responder
                    .respond(NewSessionResponse::new(ACP_SESSION).config_options(config_options))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: LoadSessionRequest, responder, _cx| {
                l5.lock().unwrap().system_prompt_on_load =
                    ObservedPrompt::from_request(req.system_prompt.clone());
                responder.respond(LoadSessionResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |_req: CloseSessionRequest, responder, _cx| {
                l3.lock().unwrap().close_session_calls += 1;
                responder.respond(CloseSessionResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |_req: PromptRequest, responder, _cx| {
                l4.lock().unwrap().prompt_calls += 1;
                responder.respond(PromptResponse::new(StopReason::EndTurn))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(ByteStreams::new(writer.compat_write(), reader.compat()))
        .await;
}

#[tokio::test]
async fn probe_only_mode_advertises_disabled_capabilities_closes_when_supported_and_never_prompts()
{
    let tmp = tempfile::tempdir().unwrap();
    let scratch = tmp.path().canonicalize().unwrap();

    let (client_io, agent_io) = tokio::io::duplex(64 * 1024);
    let (agent_r, agent_w) = tokio::io::split(agent_io);
    let log = Arc::new(Mutex::new(ProbeAgentLog::default()));
    let agent = tokio::spawn(run_probe_mock_agent(
        agent_r,
        agent_w,
        ProbeAgentOptions {
            advertise_close: true,
            ..Default::default()
        },
        Arc::clone(&log),
    ));

    let (client_r, client_w) = tokio::io::split(client_io);
    let report = tokio::time::timeout(
        TIMEOUT,
        AcpSessionHandle::probe(client_w, client_r, &scratch),
    )
    .await
    .unwrap()
    .unwrap();

    assert!(!report.auth_required);
    assert!(report.session_closed);
    let info = report.init_info.as_ref().expect("init info present");
    assert!(info.close_session_supported);

    let outcome = config_options_to_probe_outcome(
        &info.config_options,
        CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE,
    )
    .expect("config options map to outcome");
    assert_eq!(
        outcome.source,
        CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE
    );
    assert_eq!(outcome.default_model_id, "claude-sonnet-4");
    assert_eq!(outcome.default_reasoning_effort, "medium");
    assert!(outcome.supports_live_model_switch);
    assert_eq!(outcome.models.len(), 2);
    assert_eq!(outcome.models[0].supported_efforts.len(), 3);
    assert_eq!(outcome.models[0].default_effort, "medium");
    assert_eq!(outcome.models[1].supported_efforts, Vec::new());

    tokio::time::timeout(TIMEOUT, agent).await.unwrap().unwrap();
    let observed = log.lock().unwrap();
    assert_eq!(observed.init_calls, 1);
    assert_eq!(observed.new_session_calls, 1);
    assert_eq!(observed.close_session_calls, 1);
    assert_eq!(observed.prompt_calls, 0);
    assert_eq!(observed.fs_read, Some(false));
    assert_eq!(observed.fs_write, Some(false));
    assert_eq!(observed.terminal, Some(false));
    assert_eq!(observed.mcp_servers_len, Some(0));
    assert_eq!(observed.cwd.as_deref(), Some(scratch.as_path()));
}

#[tokio::test]
async fn probe_only_mode_skips_session_close_when_unsupported() {
    let tmp = tempfile::tempdir().unwrap();
    let scratch = tmp.path().canonicalize().unwrap();

    let (client_io, agent_io) = tokio::io::duplex(64 * 1024);
    let (agent_r, agent_w) = tokio::io::split(agent_io);
    let log = Arc::new(Mutex::new(ProbeAgentLog::default()));
    let agent = tokio::spawn(run_probe_mock_agent(
        agent_r,
        agent_w,
        ProbeAgentOptions::default(),
        Arc::clone(&log),
    ));

    let (client_r, client_w) = tokio::io::split(client_io);
    let report = tokio::time::timeout(
        TIMEOUT,
        AcpSessionHandle::probe(client_w, client_r, &scratch),
    )
    .await
    .unwrap()
    .unwrap();

    assert!(!report.auth_required);
    assert!(!report.session_closed);
    assert!(
        !report
            .init_info
            .as_ref()
            .expect("init info")
            .close_session_supported
    );

    tokio::time::timeout(TIMEOUT, agent).await.unwrap().unwrap();
    let observed = log.lock().unwrap();
    assert_eq!(observed.init_calls, 1);
    assert_eq!(observed.new_session_calls, 1);
    assert_eq!(observed.close_session_calls, 0);
    assert_eq!(observed.prompt_calls, 0);
}

#[tokio::test]
async fn probe_only_mode_captures_auth_required_and_auth_methods() {
    let tmp = tempfile::tempdir().unwrap();
    let scratch = tmp.path().canonicalize().unwrap();

    let (client_io, agent_io) = tokio::io::duplex(64 * 1024);
    let (agent_r, agent_w) = tokio::io::split(agent_io);
    let log = Arc::new(Mutex::new(ProbeAgentLog::default()));
    let agent = tokio::spawn(run_probe_mock_agent(
        agent_r,
        agent_w,
        ProbeAgentOptions {
            advertise_close: true,
            require_auth: true,
            ..Default::default()
        },
        Arc::clone(&log),
    ));

    let (client_r, client_w) = tokio::io::split(client_io);
    let report = tokio::time::timeout(
        TIMEOUT,
        AcpSessionHandle::probe(client_w, client_r, &scratch),
    )
    .await
    .unwrap()
    .unwrap();

    assert!(report.auth_required);
    assert!(report.init_info.is_none());
    assert!(!report.session_closed);
    assert_eq!(report.auth_method_names(), ["Sign in with OAuth"]);
    assert!(
        report
            .auth_error
            .as_deref()
            .unwrap_or_default()
            .contains("login required")
    );

    tokio::time::timeout(TIMEOUT, agent).await.unwrap().unwrap();
    let observed = log.lock().unwrap();
    assert_eq!(observed.init_calls, 1);
    assert_eq!(observed.new_session_calls, 1);
    assert_eq!(observed.close_session_calls, 0);
    assert_eq!(observed.prompt_calls, 0);
}

#[tokio::test]
async fn probe_only_connect_refuses_session_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let scratch = tmp.path().canonicalize().unwrap();

    let (client_io, agent_io) = tokio::io::duplex(64 * 1024);
    let (agent_r, agent_w) = tokio::io::split(agent_io);
    let log = Arc::new(Mutex::new(ProbeAgentLog::default()));
    let agent = tokio::spawn(run_probe_mock_agent(
        agent_r,
        agent_w,
        ProbeAgentOptions::default(),
        Arc::clone(&log),
    ));

    let (client_r, client_w) = tokio::io::split(client_io);
    let (handle, _info, _events) = tokio::time::timeout(
        TIMEOUT,
        AcpSessionHandle::connect(
            client_w,
            client_r,
            AcpSessionConfig::probe_only("probe-direct", &scratch),
        ),
    )
    .await
    .unwrap()
    .unwrap();

    assert!(
        handle
            .prompt(&SendPromptRequest {
                text: "must be rejected".to_owned(),
                ..Default::default()
            })
            .await
            .is_err()
    );
    assert!(!handle.close_if_supported().await.unwrap());
    handle.shutdown().await;
    tokio::time::timeout(TIMEOUT, agent).await.unwrap().unwrap();
    assert_eq!(log.lock().unwrap().prompt_calls, 0);
}

async fn connect_with_system_prompt(
    scratch: &std::path::Path,
    advertise_system_prompt: bool,
    advertise_load_session: bool,
    resume: Option<String>,
    system_prompt: Option<String>,
) -> (Arc<Mutex<ProbeAgentLog>>, soramux_runtime::acp::AcpInitInfo) {
    let (client_io, agent_io) = tokio::io::duplex(64 * 1024);
    let (agent_r, agent_w) = tokio::io::split(agent_io);
    let log = Arc::new(Mutex::new(ProbeAgentLog::default()));
    let agent = tokio::spawn(run_probe_mock_agent(
        agent_r,
        agent_w,
        ProbeAgentOptions {
            advertise_system_prompt,
            advertise_load_session,
            ..Default::default()
        },
        Arc::clone(&log),
    ));

    let mut config = AcpSessionConfig::new("sys-sess", scratch, BTreeMap::new());
    config.resume_acp_session_id = resume;
    config.system_prompt = system_prompt;
    let (client_r, client_w) = tokio::io::split(client_io);
    let (handle, info, _events) = tokio::time::timeout(
        TIMEOUT,
        AcpSessionHandle::connect(client_w, client_r, config),
    )
    .await
    .unwrap()
    .unwrap();
    handle.shutdown().await;
    // The mock agent task exits when the client pipe closes; its `Result` is deliberately ignored
    // because a clean shutdown surfaces as a transport-closed error.
    let _ = tokio::time::timeout(TIMEOUT, agent).await;
    (log, info)
}

#[tokio::test]
async fn system_prompt_is_attached_to_new_and_load_when_supported() {
    let tmp = tempfile::tempdir().unwrap();
    let scratch = tmp.path().canonicalize().unwrap();

    // Fresh session/new.
    let (log, info) = connect_with_system_prompt(
        &scratch,
        true,
        false,
        None,
        Some("soramux primer".to_owned()),
    )
    .await;
    assert!(info.system_prompt_supported);
    assert!(info.system_prompt_applied);
    let attached = {
        let observed = log.lock().unwrap();
        match &observed.system_prompt_on_new {
            ObservedPrompt::Attached(prompt) => prompt.clone(),
            other => panic!("expected system prompt on session/new, got {other:?}"),
        }
    };
    assert_eq!(attached.mode, SystemPromptMode::Append);
    assert_eq!(attached.content.len(), 1);
    assert!(matches!(
        &attached.content[0],
        ContentBlock::Text(text) if text.text == "soramux primer"
    ));

    // Resume via session/load.
    let (log, info) = connect_with_system_prompt(
        &scratch,
        true,
        true,
        Some(ACP_SESSION.to_owned()),
        Some("soramux primer".to_owned()),
    )
    .await;
    assert!(info.resumed);
    assert!(info.system_prompt_supported);
    assert!(info.system_prompt_applied);
    let attached = {
        let observed = log.lock().unwrap();
        match &observed.system_prompt_on_load {
            ObservedPrompt::Attached(prompt) => prompt.clone(),
            other => panic!("expected system prompt on session/load, got {other:?}"),
        }
    };
    assert_eq!(attached.mode, SystemPromptMode::Append);
    assert_eq!(attached.content.len(), 1);
    assert!(matches!(
        &attached.content[0],
        ContentBlock::Text(text) if text.text == "soramux primer"
    ));
}

#[tokio::test]
async fn system_prompt_is_not_attached_when_unsupported() {
    let tmp = tempfile::tempdir().unwrap();
    let scratch = tmp.path().canonicalize().unwrap();
    let (log, info) = connect_with_system_prompt(
        &scratch,
        false,
        false,
        None,
        Some("must not leak".to_owned()),
    )
    .await;
    assert!(!info.system_prompt_supported);
    assert!(!info.system_prompt_applied);
    assert_eq!(
        log.lock().unwrap().system_prompt_on_new,
        ObservedPrompt::Omitted
    );
}

#[tokio::test]
async fn probe_only_never_attaches_system_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let scratch = tmp.path().canonicalize().unwrap();
    let (client_io, agent_io) = tokio::io::duplex(64 * 1024);
    let (agent_r, agent_w) = tokio::io::split(agent_io);
    let log = Arc::new(Mutex::new(ProbeAgentLog::default()));
    let agent = tokio::spawn(run_probe_mock_agent(
        agent_r,
        agent_w,
        ProbeAgentOptions {
            advertise_system_prompt: true,
            ..Default::default()
        },
        Arc::clone(&log),
    ));

    let mut config = AcpSessionConfig::probe_only("probe", &scratch);
    config.system_prompt = Some("must not leak".to_owned());
    let (client_r, client_w) = tokio::io::split(client_io);
    let (handle, info, _events) = tokio::time::timeout(
        TIMEOUT,
        AcpSessionHandle::connect(client_w, client_r, config),
    )
    .await
    .unwrap()
    .unwrap();
    // The agent advertises the capability, but probe-only never attaches a prompt.
    assert!(info.system_prompt_supported);
    assert!(!info.system_prompt_applied);
    handle.shutdown().await;
    let _ = tokio::time::timeout(TIMEOUT, agent).await;
    assert_eq!(
        log.lock().unwrap().system_prompt_on_new,
        ObservedPrompt::Omitted
    );
}
