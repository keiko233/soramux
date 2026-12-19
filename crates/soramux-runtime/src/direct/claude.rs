//! Built-in direct bridge for Claude Code CLI `stream-json` stdio protocol (ADR 0022).
//!
//! Launches `claude` with `-p --input-format stream-json --output-format stream-json --verbose
//! --include-partial-messages --permission-prompts host` and translates NDJSON events and
//! bidirectional `control_request` / `control_response` frames into soramux's standard ACP v1
//! types ([`AcpInitInfo`], [`AcpClientEvent`], [`PromptTurnEnded`]).
//!
//! Note: Claude Code's bidirectional `control_request` framing is private to the Agent SDK and
//! has no built-in schema generator. This bridge therefore parses frames defensively and replies
//! with structured errors for unrecognized control subtypes so the CLI never stalls.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::v1::schema::{McpServer, SessionConfigOption};
use base64::Engine as _;
use serde_json::{Map, Value, json};
use soramux_core::proto::{PromptStopReason, PromptTurnEnded, SendPromptRequest};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::acp::{
    AcpClientEvent, AcpInitInfo, AcpPermissionDecision, AcpSessionConfig, PromptCapabilities,
    ResolvedAttachment, enrich_prompt_text,
};
use crate::direct::{DirectSessionCore, NdjsonWriter, now_ms, standard_permission_options};
use crate::{ACP_PROTOCOL_VERSION, RuntimeError};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_MODE_ID: &str = "ask";

/// Per-launch CLI options serialized into `claude` argv before spawn.
#[derive(Debug, Clone, Default)]
pub struct ClaudeLaunchOptions {
    /// Existing Claude session id to resume via `--resume`.
    pub resume_session_id: Option<String>,
    /// Fresh UUIDv4/v7 session id passed via `--session-id` when not resuming.
    pub new_session_id: Option<String>,
    /// Optional initial `--model` value.
    pub model: Option<String>,
    /// Optional initial `--effort` value.
    pub effort: Option<String>,
    /// Optional initial ACP mode id (mapped to `--permission-mode`).
    pub mode_id: Option<String>,
    /// Optional primer appended via `--append-system-prompt`.
    pub append_system_prompt: Option<String>,
    /// MCP servers serialized into `--mcp-config <json>`.
    pub mcp_servers: Vec<McpServer>,
}

/// Maps an ACP mode id to Claude Code's `--permission-mode` CLI/control value.
///
/// # Errors
/// Returns [`RuntimeError::InvalidSpec`] for unrecognized mode ids.
pub fn map_claude_permission_mode(
    mode_id: &str,
) -> Result<(&'static str, &'static str), RuntimeError> {
    match mode_id {
        "ask" | "default" | "manual" => Ok(("ask", "manual")),
        "auto_edit" | "accept_edits" | "acceptEdits" => Ok(("auto_edit", "acceptEdits")),
        "auto" => Ok(("auto", "auto")),
        "plan" => Ok(("plan", "plan")),
        "dont_ask" | "dontAsk" => Ok(("dont_ask", "dontAsk")),
        "full_access" | "bypass" | "bypassPermissions" => Ok(("full_access", "bypassPermissions")),
        other => Err(RuntimeError::InvalidSpec(format!(
            "unsupported Claude mode `{other}` (expected ask, auto_edit, auto, plan, dont_ask, or full_access)"
        ))),
    }
}

fn available_modes_json(current_mode_id: &str) -> String {
    json!({
        "currentModeId": current_mode_id,
        "availableModes": [
            { "id": "ask", "name": "Ask", "description": "Prompt before sensitive actions" },
            { "id": "auto_edit", "name": "Accept edits", "description": "Auto-accept file edits" },
            { "id": "auto", "name": "Auto", "description": "Automatic permission policy" },
            { "id": "plan", "name": "Plan", "description": "Plan without executing changes" },
            { "id": "dont_ask", "name": "Don't ask", "description": "Deny actions that would prompt" },
            { "id": "full_access", "name": "Bypass permissions", "description": "Skip all permission checks" },
        ]
    })
    .to_string()
}

/// Builds a Claude Code `--mcp-config` JSON string from soramux's ACP `McpServer` list.
#[must_use]
pub fn build_claude_mcp_config_json(mcp_servers: &[McpServer]) -> Option<String> {
    let mut servers = Map::new();
    for server in mcp_servers {
        if let McpServer::Stdio(stdio) = server {
            let mut entry = Map::new();
            entry.insert(
                "command".to_owned(),
                Value::String(stdio.command.to_string_lossy().into_owned()),
            );
            entry.insert(
                "args".to_owned(),
                Value::Array(stdio.args.iter().cloned().map(Value::String).collect()),
            );
            if !stdio.env.is_empty() {
                let env_map: Map<String, Value> = stdio
                    .env
                    .iter()
                    .map(|v| (v.name.clone(), Value::String(v.value.clone())))
                    .collect();
                entry.insert("env".to_owned(), Value::Object(env_map));
            }
            servers.insert(stdio.name.clone(), Value::Object(entry));
        }
    }
    if servers.is_empty() {
        return None;
    }
    Some(json!({ "mcpServers": servers }).to_string())
}

/// Appends bidirectional `stream-json` flags and per-launch options to a bare `claude` argv.
///
/// The caller keeps `base_argv` unmutated so account switches and session resumes always rebuild
/// fresh flags cleanly.
#[must_use]
pub fn build_launch_args(base_argv: &[String], opts: &ClaudeLaunchOptions) -> Vec<String> {
    let mut argv = base_argv.to_vec();
    argv.extend(
        [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompts",
            "host",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    if let Some(resume) = opts.resume_session_id.as_deref().filter(|s| !s.is_empty()) {
        argv.push("--resume".to_owned());
        argv.push(resume.to_owned());
    } else if let Some(sid) = opts.new_session_id.as_deref().filter(|s| !s.is_empty()) {
        argv.push("--session-id".to_owned());
        argv.push(sid.to_owned());
    }
    if let Some(mode_id) = opts.mode_id.as_deref().filter(|s| !s.is_empty())
        && let Ok((_, claude_mode)) = map_claude_permission_mode(mode_id)
    {
        argv.push("--permission-mode".to_owned());
        argv.push(claude_mode.to_owned());
    }
    if let Some(model) = opts.model.as_deref().filter(|s| !s.is_empty()) {
        argv.push("--model".to_owned());
        argv.push(model.to_owned());
    }
    if let Some(effort) = opts.effort.as_deref().filter(|s| !s.is_empty()) {
        argv.push("--effort".to_owned());
        argv.push(effort.to_owned());
    }
    if let Some(primer) = opts
        .append_system_prompt
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        argv.push("--append-system-prompt".to_owned());
        argv.push(primer.to_owned());
    }
    if let Some(mcp_json) = build_claude_mcp_config_json(&opts.mcp_servers) {
        argv.push("--mcp-config".to_owned());
        argv.push(mcp_json);
    }
    argv
}

#[derive(Debug)]
struct ClaudeSharedState {
    next_req_id: AtomicU64,
    session_id: Mutex<String>,
    mode_id: Mutex<String>,
    current_model: Mutex<String>,
    active_turn: Mutex<Option<oneshot::Sender<PromptTurnEnded>>>,
    /// Tracks message ids that already emitted `stream_event` text/thinking deltas so the
    /// following full `assistant` message does not duplicate transcript text.
    streamed_message_ids: Mutex<HashSet<String>>,
    /// Tracks `tool_use` ids emitted to suppress duplicate `tool_call` updates.
    emitted_tool_ids: Mutex<VecDeque<String>>,
}

impl ClaudeSharedState {
    fn new(session_id: String, mode_id: String) -> Self {
        Self {
            next_req_id: AtomicU64::new(1),
            session_id: Mutex::new(session_id),
            mode_id: Mutex::new(mode_id),
            current_model: Mutex::new(String::new()),
            active_turn: Mutex::new(None),
            streamed_message_ids: Mutex::new(HashSet::new()),
            emitted_tool_ids: Mutex::new(VecDeque::new()),
        }
    }

    fn acp_session_id(&self) -> String {
        self.session_id.lock().ok().map_or_default(|g| g.clone())
    }

    fn next_request_id(&self) -> String {
        format!(
            "soramux_req_{}",
            self.next_req_id.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn mark_streamed_message(&self, msg_id: &str) {
        if !msg_id.is_empty()
            && let Ok(mut guard) = self.streamed_message_ids.lock()
        {
            guard.insert(msg_id.to_owned());
        }
    }

    fn was_streamed_message(&self, msg_id: &str) -> bool {
        !msg_id.is_empty()
            && self
                .streamed_message_ids
                .lock()
                .is_ok_and(|g| g.contains(msg_id))
    }

    fn remember_tool_id(&self, tool_id: &str) -> bool {
        let Ok(mut guard) = self.emitted_tool_ids.lock() else {
            return false;
        };
        if guard.iter().any(|existing| existing == tool_id) {
            return false;
        }
        if guard.len() >= 256 {
            guard.pop_front();
        }
        guard.push_back(tool_id.to_owned());
        true
    }

    fn fail_pending_turn(&self, reason: &str) {
        if let Ok(mut turn) = self.active_turn.lock()
            && let Some(tx) = turn.take()
        {
            let _ = tx.send(PromptTurnEnded {
                stop_reason: PromptStopReason::PROMPT_STOP_REASON_ERROR.into(),
                error_message: reason.to_owned(),
                unix_ms: now_ms(),
                ..Default::default()
            });
        }
    }
}

/// Live direct Claude Code `stream-json` session handle.
#[derive(Debug)]
pub(crate) struct ClaudeStreamJsonHandle {
    writer: NdjsonWriter,
    core: Arc<DirectSessionCore>,
    shared: Arc<ClaudeSharedState>,
    initial_session_id: String,
    shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
}

impl ClaudeStreamJsonHandle {
    pub(crate) fn connect<W, R>(
        writer: W,
        reader: R,
        config: &AcpSessionConfig,
    ) -> (Self, AcpInitInfo, mpsc::UnboundedReceiver<AcpClientEvent>)
    where
        W: AsyncWrite + Send + Unpin + 'static,
        R: AsyncRead + Send + Unpin + 'static,
    {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let core = Arc::new(DirectSessionCore::new(
            config.session_id.clone(),
            config.working_dir.clone(),
            config.agent_root.clone(),
            config.probe_only,
            config.first_index,
            events_tx,
        ));
        let resumed = config
            .resume_acp_session_id
            .as_deref()
            .is_some_and(|s| !s.is_empty());
        let acp_session_id = config
            .resume_acp_session_id
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                config
                    .preferred_session_id
                    .clone()
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let shared = Arc::new(ClaudeSharedState::new(
            acp_session_id.clone(),
            DEFAULT_MODE_ID.to_owned(),
        ));
        let ndjson_writer = NdjsonWriter::new(writer);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let task_core = Arc::clone(&core);
        let task_shared = Arc::clone(&shared);
        let task_writer = ndjson_writer.clone();
        let reader_task = tokio::spawn(async move {
            run_reader_loop(reader, task_writer, task_core, task_shared, shutdown_rx).await;
        });

        let system_prompt_applied = !config.probe_only
            && config
                .system_prompt
                .as_deref()
                .is_some_and(|s| !s.is_empty());
        let init = AcpInitInfo {
            protocol_version: ACP_PROTOCOL_VERSION,
            agent_name: Some("claude-code-stream-json".to_owned()),
            agent_version: None,
            load_session_supported: true,
            close_session_supported: false,
            auth_methods: Vec::new(),
            auth_methods_json: "[]".to_owned(),
            acp_session_id: acp_session_id.clone(),
            resumed,
            modes_json: Some(available_modes_json(DEFAULT_MODE_ID)),
            current_mode_id: Some(DEFAULT_MODE_ID.to_owned()),
            config_options: Vec::new(),
            config_options_json: None,
            prompt_capabilities: PromptCapabilities {
                image: true,
                audio: false,
                embedded_context: false,
            },
            session_meta_json: None,
            system_prompt_supported: true,
            system_prompt_applied,
        };

        let handle = Self {
            writer: ndjson_writer,
            core,
            shared,
            initial_session_id: acp_session_id,
            shutdown_tx: Mutex::new(Some(shutdown_tx)),
            reader_task: Mutex::new(Some(reader_task)),
        };
        (handle, init, events_rx)
    }

    pub(crate) fn acp_session_id(&self) -> &str {
        &self.initial_session_id
    }

    pub(crate) fn reserve_transcript_indices(&self, count: usize) -> u64 {
        self.core.reserve_indices(count)
    }

    pub(crate) async fn prompt_with_attachments(
        &self,
        request: &SendPromptRequest,
        attachments: &[ResolvedAttachment],
    ) -> Result<PromptTurnEnded, RuntimeError> {
        if self.core.probe_only {
            return Err(RuntimeError::InvalidSpec(
                "stream-json prompt is disabled in probe-only mode".to_owned(),
            ));
        }
        let content = build_user_content(request, attachments).await?;
        let (turn_tx, turn_rx) = oneshot::channel();
        {
            let mut active =
                self.shared.active_turn.lock().map_err(|_| {
                    RuntimeError::InvalidSpec("claude turn lock poisoned".to_owned())
                })?;
            if active.is_some() {
                return Err(RuntimeError::InvalidSpec(
                    "claude turn already in flight".to_owned(),
                ));
            }
            *active = Some(turn_tx);
        }

        let frame = json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": content,
            },
            "session_id": self.shared.acp_session_id(),
        });
        if let Err(err) = self.writer.write_json(&frame).await {
            if let Ok(mut active) = self.shared.active_turn.lock() {
                active.take();
            }
            return Err(err);
        }

        let mut ended = turn_rx.await.map_err(|_| RuntimeError::ConnectionClosed)?;
        ended.session_id.clone_from(&self.core.session_id);
        Ok(ended)
    }

    pub(crate) fn cancel(&self) {
        self.core.bump_cancel();
        let req_id = self.shared.next_request_id();
        let writer = self.writer.clone();
        tokio::spawn(async move {
            let frame = json!({
                "type": "control_request",
                "request_id": req_id,
                "request": {
                    "subtype": "interrupt",
                }
            });
            let _ = writer.write_json(&frame).await;
        });
    }

    pub(crate) async fn set_mode(&self, mode_id: &str) -> Result<(), RuntimeError> {
        let (canonical, claude_mode) = map_claude_permission_mode(mode_id)?;
        let frame = json!({
            "type": "control_request",
            "request_id": self.shared.next_request_id(),
            "request": {
                "subtype": "set_permission_mode",
                "mode": claude_mode,
            }
        });
        self.writer.write_json(&frame).await?;
        if let Ok(mut guard) = self.shared.mode_id.lock() {
            canonical.clone_into(&mut guard);
        }
        self.core.emit_current_mode(canonical);
        Ok(())
    }

    pub(crate) async fn set_config_option(
        &self,
        config_id: &str,
        value_id: &str,
    ) -> Result<Vec<SessionConfigOption>, RuntimeError> {
        match config_id {
            "model" => {
                let frame = json!({
                    "type": "control_request",
                    "request_id": self.shared.next_request_id(),
                    "request": {
                        "subtype": "set_model",
                        "model": value_id,
                    }
                });
                self.writer.write_json(&frame).await?;
                if let Ok(mut guard) = self.shared.current_model.lock() {
                    value_id.clone_into(&mut guard);
                }
                Ok(Vec::new())
            }
            "thought_level" | "reasoning_effort" | "effort" => Err(RuntimeError::InvalidSpec(
                "Claude CLI stream-json does not support live effort switching; set effort at session creation".to_owned(),
            )),
            other => Err(RuntimeError::InvalidSpec(format!(
                "unknown Claude config option `{other}`"
            ))),
        }
    }

    pub(crate) async fn shutdown(&self) {
        if let Some(tx) = self.shutdown_tx.lock().ok().and_then(|mut g| g.take()) {
            let _ = tx.send(());
        }
        let task = self.reader_task.lock().ok().and_then(|mut g| g.take());
        if let Some(mut task) = task
            && tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut task)
                .await
                .is_err()
        {
            tracing::warn!(session_id = %self.core.session_id, "claude stream-json reader did not stop; aborting");
            task.abort();
        }
    }
}

impl Drop for ClaudeStreamJsonHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.get_mut().ok().and_then(Option::take) {
            let _ = tx.send(());
        }
    }
}

async fn build_user_content(
    request: &SendPromptRequest,
    attachments: &[ResolvedAttachment],
) -> Result<Vec<Value>, RuntimeError> {
    let mut blocks = Vec::new();
    let text = if !request.text.is_empty() || !attachments.is_empty() {
        enrich_prompt_text(&request.text, attachments)
    } else if !request.content_json.is_empty() {
        extract_text_from_content_json(&request.content_json)?
    } else {
        String::new()
    };
    if !text.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    for attachment in attachments {
        if attachment.is_image {
            let path = attachment.host_path.clone();
            let data = crate::fs_sandbox::spawn_blocking(move || {
                std::fs::read(&path)
                    .map_err(|error| RuntimeError::io(format!("read `{}`", path.display()), error))
            })
            .await?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(data);
            blocks.push(json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": attachment.mime_type,
                    "data": encoded,
                }
            }));
        }
    }
    if blocks.is_empty() {
        return Err(RuntimeError::InvalidSpec("prompt is empty".to_owned()));
    }
    Ok(blocks)
}

async fn run_reader_loop<R>(
    reader: R,
    writer: NdjsonWriter,
    core: Arc<DirectSessionCore>,
    shared: Arc<ClaudeSharedState>,
    mut shutdown_rx: oneshot::Receiver<()>,
) where
    R: AsyncRead + Send + Unpin + 'static,
{
    let mut lines = BufReader::new(reader).lines();
    let disconnect_error = loop {
        let next = tokio::select! {
            _ = &mut shutdown_rx => break None,
            line = lines.next_line() => line,
        };
        match next {
            Ok(Some(line)) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(frame) => dispatch_frame(frame, &writer, &core, &shared),
                    Err(err) => {
                        tracing::debug!(
                            session_id = %core.session_id,
                            error = %err,
                            "ignoring non-JSON line from claude stream-json"
                        );
                    }
                }
            }
            Ok(None) => break None,
            Err(err) => break Some(err.to_string()),
        }
    };
    let reason = disconnect_error
        .clone()
        .unwrap_or_else(|| "claude stream-json disconnected".to_owned());
    shared.fail_pending_turn(&reason);
    let _ = core.events.send(AcpClientEvent::Disconnected {
        error: disconnect_error,
    });
}

fn dispatch_frame(
    frame: Value,
    writer: &NdjsonWriter,
    core: &Arc<DirectSessionCore>,
    shared: &Arc<ClaudeSharedState>,
) {
    let msg_type = frame
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match msg_type {
        "system" => handle_system(&frame, shared),
        "stream_event" => handle_stream_event(&frame, core, shared),
        "assistant" => handle_assistant(&frame, core, shared),
        "user" => handle_user(&frame, core),
        "result" => handle_result(&frame, core, shared),
        "control_request" => {
            let writer = writer.clone();
            let core = Arc::clone(core);
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                handle_control_request(frame, writer, core, shared).await;
            });
        }
        "control_response" => {
            if frame.pointer("/response/subtype").and_then(Value::as_str) == Some("error") {
                tracing::debug!(
                    session_id = %core.session_id,
                    response = %frame,
                    "claude control_request returned error"
                );
            }
        }
        other => {
            tracing::debug!(
                session_id = %core.session_id,
                frame_type = other,
                "ignoring unrecognized claude stream-json frame"
            );
        }
    }
}

fn handle_system(frame: &Value, shared: &ClaudeSharedState) {
    if frame.get("subtype").and_then(Value::as_str) != Some("init") {
        return;
    }
    if let Some(sid) = frame
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        && let Ok(mut guard) = shared.session_id.lock()
    {
        sid.clone_into(&mut guard);
    }
    if let Some(model) = frame
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        && let Ok(mut guard) = shared.current_model.lock()
    {
        model.clone_into(&mut guard);
    }
}

fn handle_stream_event(frame: &Value, core: &DirectSessionCore, shared: &ClaudeSharedState) {
    let event = frame.get("event").unwrap_or(frame);
    let event_type = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if event_type == "message_start" {
        if let Some(msg_id) = event.pointer("/message/id").and_then(Value::as_str) {
            shared.mark_streamed_message(msg_id);
        }
        return;
    }
    if event_type != "content_block_delta" {
        return;
    }
    let Some(delta) = event.get("delta") else {
        return;
    };
    match delta.get("type").and_then(Value::as_str) {
        Some("text_delta") => {
            if let Some(text) = delta.get("text").and_then(Value::as_str) {
                core.emit_message_chunk(text);
            }
        }
        Some("thinking_delta") => {
            if let Some(thinking) = delta.get("thinking").and_then(Value::as_str) {
                core.emit_thought_chunk(thinking);
            }
        }
        _ => {}
    }
}

fn handle_assistant(frame: &Value, core: &DirectSessionCore, shared: &ClaudeSharedState) {
    let msg_id = frame
        .pointer("/message/id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let already_streamed = shared.was_streamed_message(msg_id);
    let Some(content) = frame.pointer("/message/content").and_then(Value::as_array) else {
        return;
    };
    for block in content {
        match block.get("type").and_then(Value::as_str) {
            Some("text") if !already_streamed => {
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    core.emit_message_chunk(text);
                }
            }
            Some("thinking") if !already_streamed => {
                if let Some(thinking) = block.get("thinking").and_then(Value::as_str) {
                    core.emit_thought_chunk(thinking);
                }
            }
            Some("tool_use") => {
                let id = block.get("id").and_then(Value::as_str).unwrap_or("tool");
                if !shared.remember_tool_id(id) {
                    continue;
                }
                let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                let input = block.get("input").cloned();
                let kind = claude_tool_kind(name);
                let title = summarize_tool_title(name, input.as_ref());
                let locations = extract_claude_locations(input.as_ref());
                core.emit_tool_call(id, &title, kind, "in_progress", input, locations);
            }
            _ => {}
        }
    }
}

fn handle_user(frame: &Value, core: &DirectSessionCore) {
    let Some(content) = frame.pointer("/message/content").and_then(Value::as_array) else {
        return;
    };
    for block in content {
        if block.get("type").and_then(Value::as_str) != Some("tool_result") {
            continue;
        }
        let id = block
            .get("tool_use_id")
            .and_then(Value::as_str)
            .unwrap_or("tool");
        let is_error = block
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let status = if is_error { "failed" } else { "completed" };
        let output_text = extract_tool_result_text(block.get("content"));
        core.emit_tool_call_update(
            id,
            None,
            Some(status),
            output_text.as_deref(),
            block.get("content").cloned(),
        );
    }
}

fn handle_result(frame: &Value, core: &DirectSessionCore, shared: &ClaudeSharedState) {
    if let Some(usage) = frame.get("usage") {
        let input = usage
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = usage
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_write = usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = usage
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let used = input
            .saturating_add(cache_read)
            .saturating_add(cache_write)
            .saturating_add(output);
        let cost = frame.get("total_cost_usd").and_then(Value::as_f64);
        if used > 0 || cost.is_some() {
            core.emit_usage(used, None, cost);
        }
    }

    let subtype = frame
        .get("subtype")
        .and_then(Value::as_str)
        .unwrap_or("success");
    let is_error = frame
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (stop_reason, error_message) = if subtype == "interrupted" || subtype == "cancelled" {
        (
            PromptStopReason::PROMPT_STOP_REASON_CANCELLED,
            String::new(),
        )
    } else if is_error || subtype.starts_with("error") {
        let msg = frame
            .get("result")
            .and_then(Value::as_str)
            .unwrap_or("claude turn failed")
            .to_owned();
        (PromptStopReason::PROMPT_STOP_REASON_ERROR, msg)
    } else {
        (PromptStopReason::PROMPT_STOP_REASON_END_TURN, String::new())
    };

    if let Ok(mut active) = shared.active_turn.lock()
        && let Some(tx) = active.take()
    {
        let _ = tx.send(PromptTurnEnded {
            stop_reason: stop_reason.into(),
            error_message,
            unix_ms: now_ms(),
            ..Default::default()
        });
    }
}

async fn handle_control_request(
    frame: Value,
    writer: NdjsonWriter,
    core: Arc<DirectSessionCore>,
    shared: Arc<ClaudeSharedState>,
) {
    let request_id = frame
        .get("request_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let payload = frame.get("request").unwrap_or(&frame);
    let subtype = payload
        .get("subtype")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let response = match subtype {
        "can_use_tool" => {
            let tool_name = payload
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let input = payload.get("input").cloned().unwrap_or_else(|| json!({}));
            let tool_call = json!({
                "toolCallId": payload.get("tool_use_id").and_then(Value::as_str).unwrap_or(&request_id),
                "title": summarize_tool_title(tool_name, Some(&input)),
                "kind": claude_tool_kind(tool_name),
                "rawInput": input,
            });
            let decision = core
                .request_permission(
                    shared.acp_session_id(),
                    tool_call.to_string(),
                    standard_permission_options(),
                )
                .await;
            let perm_body = map_claude_permission_response(&decision, &input);
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": request_id,
                    "response": perm_body,
                }
            })
        }
        other => {
            tracing::warn!(
                session_id = %core.session_id,
                subtype = other,
                "unsupported claude control_request subtype"
            );
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "error",
                    "request_id": request_id,
                    "error": format!("unsupported control_request subtype `{other}`"),
                }
            })
        }
    };
    let _ = writer.write_json(&response).await;
}

fn map_claude_permission_response(decision: &AcpPermissionDecision, input: &Value) -> Value {
    match decision {
        AcpPermissionDecision::Selected(opt) if opt == "allow_once" || opt == "allow_always" => {
            json!({
                "behavior": "allow",
                "updatedInput": input,
            })
        }
        AcpPermissionDecision::Selected(opt) if opt == "reject_always" => json!({
            "behavior": "deny",
            "message": "Denied and cancelled by user",
            "interrupt": true,
        }),
        AcpPermissionDecision::Selected(_) => json!({
            "behavior": "deny",
            "message": "Denied by user",
            "interrupt": false,
        }),
        AcpPermissionDecision::Cancelled => json!({
            "behavior": "deny",
            "message": "Cancelled",
            "interrupt": true,
        }),
    }
}

fn claude_tool_kind(tool_name: &str) -> &'static str {
    match tool_name {
        "Bash" | "PowerShell" => "execute",
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => "edit",
        "Read" => "read",
        "Grep" | "Glob" | "LS" => "search",
        "WebFetch" | "WebSearch" => "fetch",
        _ => "other",
    }
}

fn summarize_tool_title(tool_name: &str, input: Option<&Value>) -> String {
    if let Some(obj) = input.and_then(Value::as_object) {
        if let Some(cmd) = obj.get("command").and_then(Value::as_str) {
            return format!("{tool_name}: {cmd}");
        }
        if let Some(path) = obj
            .get("file_path")
            .or_else(|| obj.get("path"))
            .and_then(Value::as_str)
        {
            return format!("{tool_name}: {path}");
        }
        if let Some(pattern) = obj.get("pattern").and_then(Value::as_str) {
            return format!("{tool_name}: {pattern}");
        }
    }
    tool_name.to_owned()
}

fn extract_claude_locations(input: Option<&Value>) -> Option<Vec<Value>> {
    let path = input
        .and_then(Value::as_object)
        .and_then(|o| o.get("file_path").or_else(|| o.get("path")))
        .and_then(Value::as_str)?;
    Some(vec![json!({ "path": path })])
}

fn extract_tool_result_text(content: Option<&Value>) -> Option<String> {
    match content? {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => {
            let parts: Vec<&str> = items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        _ => None,
    }
}

fn extract_text_from_content_json(content_json: &str) -> Result<String, RuntimeError> {
    let blocks: Vec<Value> = serde_json::from_str(content_json)
        .map_err(|e| RuntimeError::InvalidSpec(format!("content_json: {e}")))?;
    let mut parts = Vec::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text")
            && let Some(t) = block.get("text").and_then(Value::as_str)
        {
            parts.push(t.to_owned());
        }
    }
    Ok(parts.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{EnvVariable, McpServerStdio};

    #[test]
    fn builds_claude_launch_args_with_mcp_and_resume() {
        let base = vec!["/usr/local/bin/claude".to_owned()];
        let opts = ClaudeLaunchOptions {
            resume_session_id: Some("sess-123".to_owned()),
            new_session_id: Some("ignored-uuid".to_owned()),
            model: Some("sonnet".to_owned()),
            effort: Some("high".to_owned()),
            mode_id: Some("auto_edit".to_owned()),
            append_system_prompt: Some("primer".to_owned()),
            mcp_servers: vec![McpServer::Stdio(
                McpServerStdio::new("soramux", "/bin/soramux")
                    .args(vec!["mcp".to_owned()])
                    .env(vec![EnvVariable::new("SORAMUX_SESSION_ID", "s-1")]),
            )],
        };
        let argv = build_launch_args(&base, &opts);
        assert_eq!(argv[0], "/usr/local/bin/claude");
        assert!(argv.contains(&"--input-format".to_owned()));
        assert!(argv.contains(&"--output-format".to_owned()));
        assert!(argv.contains(&"--permission-prompts".to_owned()));
        assert!(argv.contains(&"host".to_owned()));
        assert!(argv.contains(&"--resume".to_owned()));
        assert!(argv.contains(&"sess-123".to_owned()));
        assert!(!argv.contains(&"--session-id".to_owned()));
        assert!(argv.contains(&"acceptEdits".to_owned()));
        assert!(argv.contains(&"sonnet".to_owned()));
        assert!(argv.contains(&"high".to_owned()));
        assert!(argv.contains(&"--append-system-prompt".to_owned()));
        let mcp_idx = argv.iter().position(|a| a == "--mcp-config").unwrap();
        let parsed: Value = serde_json::from_str(&argv[mcp_idx + 1]).unwrap();
        assert_eq!(parsed["mcpServers"]["soramux"]["command"], "/bin/soramux");
    }

    #[test]
    fn maps_claude_modes_and_permission_responses() {
        assert_eq!(
            map_claude_permission_mode("ask").unwrap(),
            ("ask", "manual")
        );
        assert_eq!(
            map_claude_permission_mode("full_access").unwrap(),
            ("full_access", "bypassPermissions")
        );
        assert!(map_claude_permission_mode("bogus").is_err());

        let allow = map_claude_permission_response(
            &AcpPermissionDecision::Selected("allow_once".to_owned()),
            &json!({ "command": "ls" }),
        );
        assert_eq!(allow["behavior"], "allow");
        assert_eq!(allow["updatedInput"]["command"], "ls");

        let deny = map_claude_permission_response(
            &AcpPermissionDecision::Selected("reject_once".to_owned()),
            &json!({}),
        );
        assert_eq!(deny["behavior"], "deny");
        assert_eq!(deny["interrupt"], false);

        let cancel = map_claude_permission_response(&AcpPermissionDecision::Cancelled, &json!({}));
        assert_eq!(cancel["behavior"], "deny");
        assert_eq!(cancel["interrupt"], true);
    }
}
