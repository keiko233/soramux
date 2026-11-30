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
    AgentCapabilities, ContentBlock, ContentChunk, CreateTerminalRequest, Implementation,
    InitializeRequest, InitializeResponse, NewSessionRequest, NewSessionResponse, PermissionOption,
    PermissionOptionKind, PromptRequest, PromptResponse, ReadTextFileRequest,
    RequestPermissionOutcome, RequestPermissionRequest, SessionMode, SessionModeState,
    SessionNotification, SessionUpdate, SetSessionModeRequest, SetSessionModeResponse, StopReason,
    TerminalOutputRequest, TextContent, ToolCallUpdate, ToolCallUpdateFields,
    WaitForTerminalExitRequest, WriteTextFileRequest,
};
use agent_client_protocol::{Agent, ByteStreams};
use tokio::io::{DuplexStream, ReadHalf, WriteHalf};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};

use soramux_core::proto::{PromptStopReason, SendPromptRequest};
use soramux_runtime::acp::{
    AcpClientEvent, AcpPermissionDecision, AcpPermissionPrompt, AcpSessionConfig, AcpSessionHandle,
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
