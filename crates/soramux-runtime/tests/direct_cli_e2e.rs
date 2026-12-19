//! End-to-end tests for the built-in direct CLI protocol bridges (ADR 0022)
//! over in-memory `tokio::io::duplex` pipes speaking real `codex app-server`
//! and `claude stream-json` NDJSON frames.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    reason = "end-to-end protocol assertions are clearer as linear scripts"
)]

use std::collections::BTreeMap;
use std::time::Duration;

use agent_client_protocol::v1::schema::{EnvVariable, McpServer, McpServerStdio};
use serde_json::{Value, json};
use soramux_core::agent::AcpTransportFlavor;
use soramux_core::proto::{PromptStopReason, SendPromptRequest};
use soramux_runtime::acp::{
    AcpClientEvent, AcpPermissionDecision, AcpSessionConfig, AcpSessionHandle,
};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::mpsc;

async fn write_frame<W: tokio::io::AsyncWrite + Unpin>(w: &mut W, value: &Value) {
    let mut line = serde_json::to_vec(value).unwrap();
    line.push(b'\n');
    w.write_all(&line).await.unwrap();
    w.flush().await.unwrap();
}

async fn read_frame<R: tokio::io::AsyncBufRead + Unpin>(r: &mut R) -> Value {
    let mut line = String::new();
    let n = tokio::time::timeout(Duration::from_secs(5), r.read_line(&mut line))
        .await
        .expect("timed out waiting for frame")
        .expect("read error");
    assert!(n > 0, "unexpected EOF");
    serde_json::from_str(&line).expect("valid json frame")
}

fn drain_events(rx: &mut mpsc::UnboundedReceiver<AcpClientEvent>) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let AcpClientEvent::Update(u) = ev {
            let val: Value = serde_json::from_str(&u.update_json).unwrap();
            out.push((u.kind, val));
        }
    }
    out
}

#[tokio::test]
async fn codex_app_server_full_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let (client_w, mock_r) = tokio::io::duplex(64 * 1024);
    let (mock_w, client_r) = tokio::io::duplex(64 * 1024);

    let mock_task = tokio::spawn(async move {
        let mut r = BufReader::new(mock_r);
        let mut w = mock_w;

        // 1. initialize + initialized
        let init_req = read_frame(&mut r).await;
        assert_eq!(init_req["method"], "initialize");
        write_frame(
            &mut w,
            &json!({
                "id": init_req["id"],
                "result": {
                    "userAgent": "codex-cli/0.178.0",
                    "platformOs": "linux",
                }
            }),
        )
        .await;
        let initialized = read_frame(&mut r).await;
        assert_eq!(initialized["method"], "initialized");

        // 2. thread/start with MCP injection & system prompt
        let thread_req = read_frame(&mut r).await;
        assert_eq!(thread_req["method"], "thread/start");
        assert_eq!(
            thread_req["params"]["developerInstructions"],
            "You are orchestrated."
        );
        assert_eq!(
            thread_req["params"]["config"]["mcp_servers"]["soramux"]["command"],
            "/bin/soramux"
        );
        assert_eq!(
            thread_req["params"]["config"]["mcp_servers"]["soramux"]["env"]["SORAMUX_SESSION_ID"],
            "s-codex"
        );
        write_frame(
            &mut w,
            &json!({
                "id": thread_req["id"],
                "result": { "thread": { "id": "thr-1" }, "model": "gpt-5.4" }
            }),
        )
        .await;

        // 3. model/list
        let model_req = read_frame(&mut r).await;
        assert_eq!(model_req["method"], "model/list");
        write_frame(
            &mut w,
            &json!({
                "id": model_req["id"],
                "result": {
                    "data": [{
                        "id": "gpt-5.4",
                        "displayName": "GPT-5.4",
                        "isDefault": true,
                        "defaultReasoningEffort": "medium",
                        "inputModalities": ["text", "image"],
                        "supportedReasoningEfforts": [
                            { "reasoningEffort": "low", "description": "Fast" },
                            { "reasoningEffort": "medium", "description": "Balanced" },
                            { "reasoningEffort": "high", "description": "Deep" }
                        ]
                    }]
                }
            }),
        )
        .await;

        // 4. First turn: stream thought, message, tool call, approval, usage, complete
        let turn_req = read_frame(&mut r).await;
        assert_eq!(turn_req["method"], "turn/start");
        assert_eq!(turn_req["params"]["threadId"], "thr-1");
        assert_eq!(turn_req["params"]["input"][0]["text"], "hello codex");
        write_frame(
            &mut w,
            &json!({
                "id": turn_req["id"],
                "result": { "turn": { "id": "turn-1", "status": "inProgress" } }
            }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({ "method": "item/reasoning/summaryTextDelta", "params": { "delta": "thinking..." } }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({ "method": "item/agentMessage/delta", "params": { "delta": "hi there" } }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({
                "method": "item/started",
                "params": {
                    "item": { "id": "cmd-1", "type": "commandExecution", "command": "cargo test" }
                }
            }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({
                "id": 900,
                "method": "item/commandExecution/requestApproval",
                "params": {
                    "threadId": "thr-1",
                    "turnId": "turn-1",
                    "itemId": "cmd-1",
                    "command": "cargo test",
                    "startedAtMs": 1
                }
            }),
        )
        .await;
        let approval_resp = read_frame(&mut r).await;
        assert_eq!(approval_resp["id"], 900);
        assert_eq!(approval_resp["result"]["decision"], "accept");

        write_frame(
            &mut w,
            &json!({
                "method": "item/commandExecution/outputDelta",
                "params": { "itemId": "cmd-1", "delta": "ok\n" }
            }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({
                "method": "item/completed",
                "params": {
                    "item": {
                        "id": "cmd-1",
                        "type": "commandExecution",
                        "command": "cargo test",
                        "status": "completed",
                        "aggregatedOutput": "ok\n"
                    }
                }
            }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({
                "method": "turn/plan/updated",
                "params": { "plan": [{ "step": "Run tests", "status": "completed" }] }
            }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({
                "method": "thread/tokenUsage/updated",
                "params": {
                    "threadId": "thr-1",
                    "turnId": "turn-1",
                    "tokenUsage": {
                        "modelContextWindow": 200_000,
                        "last": { "inputTokens": 100, "cachedInputTokens": 0, "outputTokens": 50, "reasoningOutputTokens": 10, "totalTokens": 150 },
                        "total": { "inputTokens": 100, "cachedInputTokens": 0, "outputTokens": 50, "reasoningOutputTokens": 10, "totalTokens": 150 }
                    }
                }
            }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({ "method": "turn/completed", "params": { "turn": { "id": "turn-1", "status": "completed" } } }),
        )
        .await;

        // 5. Second turn after mode + effort change
        let turn2 = read_frame(&mut r).await;
        assert_eq!(turn2["method"], "turn/start");
        assert_eq!(turn2["params"]["approvalPolicy"], "never");
        assert_eq!(turn2["params"]["sandboxPolicy"]["type"], "dangerFullAccess");
        assert_eq!(turn2["params"]["effort"], "high");
        write_frame(
            &mut w,
            &json!({ "id": turn2["id"], "result": { "turn": { "id": "turn-2", "status": "inProgress" } } }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({ "method": "turn/completed", "params": { "turn": { "id": "turn-2", "status": "completed" } } }),
        )
        .await;
    });

    let mut cfg = AcpSessionConfig::new("s-codex", tmp.path(), BTreeMap::new());
    cfg.flavor = AcpTransportFlavor::CodexAppServer;
    cfg.system_prompt = Some("You are orchestrated.".to_owned());
    cfg.mcp_servers = vec![McpServer::Stdio(
        McpServerStdio::new("soramux", "/bin/soramux")
            .args(vec!["mcp".to_owned()])
            .env(vec![EnvVariable::new("SORAMUX_SESSION_ID", "s-codex")]),
    )];

    let (handle, init, mut events) = AcpSessionHandle::connect(client_w, client_r, cfg)
        .await
        .unwrap();
    assert_eq!(init.acp_session_id, "thr-1");
    assert_eq!(init.current_mode_id.as_deref(), Some("ask"));
    assert_eq!(init.config_options.len(), 2);
    assert!(init.system_prompt_supported && init.system_prompt_applied);

    let prompt_req = SendPromptRequest {
        text: "hello codex".to_owned(),
        ..Default::default()
    };
    let turn_fut = tokio::spawn({
        let req = prompt_req;
        let handle_ref = std::sync::Arc::new(handle);
        let h2 = std::sync::Arc::clone(&handle_ref);
        async move { (h2.prompt(&req).await, handle_ref) }
    });

    // Approve the command execution request while keeping earlier streamed updates.
    let mut saw_permission = false;
    let mut updates = Vec::new();
    while !saw_permission {
        match tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("waiting for permission")
        {
            Some(AcpClientEvent::PermissionRequested(prompt)) => {
                assert!(prompt.has_option("allow_once"));
                prompt
                    .resolve(AcpPermissionDecision::Selected("allow_once".to_owned()))
                    .unwrap();
                saw_permission = true;
            }
            Some(AcpClientEvent::Update(u)) => {
                let val: Value = serde_json::from_str(&u.update_json).unwrap();
                updates.push((u.kind, val));
            }
            Some(AcpClientEvent::Disconnected { error }) => {
                panic!("unexpected disconnect: {error:?}");
            }
            None => panic!("event stream ended before permission request"),
        }
    }

    let (turn_res, handle) = turn_fut.await.unwrap();
    let ended = turn_res.unwrap();
    assert_eq!(
        ended.stop_reason.as_known(),
        Some(PromptStopReason::PROMPT_STOP_REASON_END_TURN)
    );

    updates.extend(drain_events(&mut events));
    assert!(
        updates
            .iter()
            .any(|(k, v)| k == "agent_message_chunk" && v["content"]["text"] == "hi there")
    );
    assert!(updates.iter().any(|(k, _)| k == "tool_call_update"));
    assert!(
        updates
            .iter()
            .any(|(k, v)| k == "usage_update" && v["used"] == 150 && v["size"] == 200_000)
    );
    assert!(updates.iter().any(|(k, _)| k == "plan"));

    handle.set_mode("full_access").await.unwrap();
    let updated_opts = handle
        .set_config_option("thought_level", "high")
        .await
        .unwrap();
    assert_eq!(updated_opts.len(), 2);

    let ended2 = handle
        .prompt(&SendPromptRequest {
            text: "second turn".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        ended2.stop_reason.as_known(),
        Some(PromptStopReason::PROMPT_STOP_REASON_END_TURN)
    );

    handle.shutdown().await;
    mock_task.await.unwrap();
}

#[tokio::test]
async fn codex_app_server_resume_uses_thread_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let (client_w, mock_r) = tokio::io::duplex(16 * 1024);
    let (mock_w, client_r) = tokio::io::duplex(16 * 1024);

    let mock_task = tokio::spawn(async move {
        let mut r = BufReader::new(mock_r);
        let mut w = mock_w;
        let init_req = read_frame(&mut r).await;
        write_frame(&mut w, &json!({ "id": init_req["id"], "result": {} })).await;
        let _ = read_frame(&mut r).await; // initialized
        let resume_req = read_frame(&mut r).await;
        assert_eq!(resume_req["method"], "thread/resume");
        assert_eq!(resume_req["params"]["threadId"], "thr-existing");
        write_frame(
            &mut w,
            &json!({ "id": resume_req["id"], "result": { "thread": { "id": "thr-existing" } } }),
        )
        .await;
        let model_req = read_frame(&mut r).await;
        write_frame(
            &mut w,
            &json!({ "id": model_req["id"], "result": { "data": [] } }),
        )
        .await;
    });

    let mut cfg = AcpSessionConfig::new("s-resume", tmp.path(), BTreeMap::new());
    cfg.flavor = AcpTransportFlavor::CodexAppServer;
    cfg.resume_acp_session_id = Some("thr-existing".to_owned());

    let (handle, init, _) = AcpSessionHandle::connect(client_w, client_r, cfg)
        .await
        .unwrap();
    assert!(init.resumed);
    assert_eq!(init.acp_session_id, "thr-existing");
    handle.shutdown().await;
    mock_task.await.unwrap();
}

#[tokio::test]
async fn claude_stream_json_full_lifecycle_deduplicates_streamed_text() {
    let tmp = tempfile::tempdir().unwrap();
    let (client_w, mock_r) = tokio::io::duplex(64 * 1024);
    let (mock_w, client_r) = tokio::io::duplex(64 * 1024);

    let mock_task = tokio::spawn(async move {
        let mut r = BufReader::new(mock_r);
        let mut w = mock_w;

        let user_msg = read_frame(&mut r).await;
        assert_eq!(user_msg["type"], "user");
        assert_eq!(
            user_msg["session_id"],
            "11111111-1111-4111-8111-111111111111"
        );
        assert_eq!(user_msg["message"]["content"][0]["text"], "hello claude");

        write_frame(
            &mut w,
            &json!({
                "type": "system",
                "subtype": "init",
                "session_id": "11111111-1111-4111-8111-111111111111",
                "model": "claude-sonnet-4-5"
            }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({
                "type": "stream_event",
                "event": { "type": "message_start", "message": { "id": "msg_1" } }
            }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": { "type": "thinking_delta", "thinking": "pondering" }
                }
            }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "delta": { "type": "text_delta", "text": "streamed answer" }
                }
            }),
        )
        .await;
        // Full assistant frame repeats text (must be suppressed) and introduces tool_use.
        write_frame(
            &mut w,
            &json!({
                "type": "assistant",
                "message": {
                    "id": "msg_1",
                    "content": [
                        { "type": "text", "text": "streamed answer" },
                        { "type": "tool_use", "id": "tool_1", "name": "Bash", "input": { "command": "ls" } }
                    ]
                }
            }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({
                "type": "control_request",
                "request_id": "req_perm_1",
                "request": {
                    "subtype": "can_use_tool",
                    "tool_name": "Bash",
                    "tool_use_id": "tool_1",
                    "input": { "command": "ls" }
                }
            }),
        )
        .await;
        let perm_resp = read_frame(&mut r).await;
        assert_eq!(perm_resp["type"], "control_response");
        assert_eq!(perm_resp["response"]["request_id"], "req_perm_1");
        assert_eq!(perm_resp["response"]["response"]["behavior"], "allow");
        assert_eq!(
            perm_resp["response"]["response"]["updatedInput"]["command"],
            "ls"
        );

        write_frame(
            &mut w,
            &json!({
                "type": "user",
                "message": {
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "tool_1",
                        "is_error": false,
                        "content": "file.rs"
                    }]
                }
            }),
        )
        .await;
        write_frame(
            &mut w,
            &json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "total_cost_usd": 0.0125,
                "usage": { "input_tokens": 200, "output_tokens": 40 }
            }),
        )
        .await;

        let mode_req = read_frame(&mut r).await;
        assert_eq!(mode_req["type"], "control_request");
        assert_eq!(mode_req["request"]["subtype"], "set_permission_mode");
        assert_eq!(mode_req["request"]["mode"], "plan");

        let llm_req = read_frame(&mut r).await;
        assert_eq!(llm_req["type"], "control_request");
        assert_eq!(llm_req["request"]["subtype"], "set_model");
        assert_eq!(llm_req["request"]["model"], "opus");
    });

    let mut cfg = AcpSessionConfig::new("s-claude", tmp.path(), BTreeMap::new());
    cfg.flavor = AcpTransportFlavor::ClaudeStreamJson;
    cfg.preferred_session_id = Some("11111111-1111-4111-8111-111111111111".to_owned());

    let (handle, init, mut events) = AcpSessionHandle::connect(client_w, client_r, cfg)
        .await
        .unwrap();
    assert_eq!(init.acp_session_id, "11111111-1111-4111-8111-111111111111");

    let handle = std::sync::Arc::new(handle);
    let h2 = std::sync::Arc::clone(&handle);
    let turn_fut = tokio::spawn(async move {
        h2.prompt(&SendPromptRequest {
            text: "hello claude".to_owned(),
            ..Default::default()
        })
        .await
    });

    let mut saw_perm = false;
    let mut collected = Vec::new();
    while !saw_perm {
        match tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("waiting for claude permission")
        {
            Some(AcpClientEvent::PermissionRequested(prompt)) => {
                prompt
                    .resolve(AcpPermissionDecision::Selected("allow_once".to_owned()))
                    .unwrap();
                saw_perm = true;
            }
            Some(AcpClientEvent::Update(u)) => {
                let v: Value = serde_json::from_str(&u.update_json).unwrap();
                collected.push((u.kind, v));
            }
            Some(AcpClientEvent::Disconnected { error }) => {
                panic!("unexpected disconnect: {error:?}");
            }
            None => panic!("channel closed"),
        }
    }

    let ended = turn_fut.await.unwrap().unwrap();
    assert_eq!(
        ended.stop_reason.as_known(),
        Some(PromptStopReason::PROMPT_STOP_REASON_END_TURN)
    );
    collected.extend(drain_events(&mut events));

    let msg_chunks: Vec<&str> = collected
        .iter()
        .filter(|(k, _)| k == "agent_message_chunk")
        .filter_map(|(_, v)| v["content"]["text"].as_str())
        .collect();
    assert_eq!(msg_chunks, vec!["streamed answer"]);
    assert!(
        collected
            .iter()
            .any(|(k, v)| k == "agent_thought_chunk" && v["content"]["text"] == "pondering")
    );
    assert!(
        collected
            .iter()
            .any(|(k, v)| k == "tool_call" && v["kind"] == "execute")
    );
    assert!(
        collected
            .iter()
            .any(|(k, v)| k == "tool_call_update" && v["status"] == "completed")
    );
    assert!(
        collected
            .iter()
            .any(|(k, v)| k == "usage_update" && v["used"] == 240 && v["cost"]["amount"] == 0.0125)
    );

    handle.set_mode("plan").await.unwrap();
    handle.set_config_option("model", "opus").await.unwrap();
    assert!(
        handle
            .set_config_option("thought_level", "high")
            .await
            .is_err()
    );

    handle.shutdown().await;
    mock_task.await.unwrap();
}
