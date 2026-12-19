//! Built-in direct bridge for `codex app-server --listen stdio://` (ADR 0022).
//!
//! Speaks Codex's JSON-RPC 2.0 NDJSON protocol over piped stdio and translates handshake,
//! `model/list`, `thread/{start,resume}`, `turn/{start,interrupt}`, streaming `item/*`
//! notifications, approval server requests, and `thread/tokenUsage/updated` into soramux's
//! standard ACP v1 types ([`AcpInitInfo`], [`AcpClientEvent`], [`PromptTurnEnded`]).
//!
//! Schema verified against `codex-cli 0.178.0` (`codex app-server generate-json-schema`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::v1::schema::{
    McpServer, SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
};
use base64::Engine as _;
use serde_json::{Map, Value, json};
use soramux_core::proto::{PromptStopReason, PromptTurnEnded, SendPromptRequest};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::acp::{
    AcpClientEvent, AcpInitInfo, AcpPermissionDecision, AcpSessionConfig, PromptCapabilities,
    ResolvedAttachment, enrich_prompt_text,
};
use crate::direct::{DirectSessionCore, NdjsonWriter, now_ms, standard_permission_options};
use crate::fs_sandbox::{resolve_confined_path, spawn_blocking};
use crate::{ACP_PROTOCOL_VERSION, RuntimeError};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_MODE_ID: &str = "ask";

/// One model entry captured from `codex app-server`'s `model/list` response.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CodexModelEntry {
    id: String,
    name: String,
    description: String,
    default_effort: String,
    supported_efforts: Vec<(String, String)>,
    is_default: bool,
    supports_image: bool,
}

#[derive(Debug, Clone)]
struct CodexModeState {
    mode_id: String,
    approval_policy: &'static str,
    sandbox: &'static str,
    sandbox_policy: Value,
}

impl CodexModeState {
    fn from_mode_id(mode_id: &str) -> Result<Self, RuntimeError> {
        let (canonical, approval_policy, sandbox, sandbox_policy) = match mode_id {
            "ask" | "default" => (
                "ask",
                "on-request",
                "workspace-write",
                json!({ "type": "workspaceWrite" }),
            ),
            "auto_edit" | "accept_edits" => (
                "auto_edit",
                "on-request",
                "workspace-write",
                json!({ "type": "workspaceWrite" }),
            ),
            "untrusted" => (
                "untrusted",
                "untrusted",
                "read-only",
                json!({ "type": "readOnly" }),
            ),
            "read_only" | "plan" => (
                "read_only",
                "never",
                "read-only",
                json!({ "type": "readOnly" }),
            ),
            "full_access" | "bypass" => (
                "full_access",
                "never",
                "danger-full-access",
                json!({ "type": "dangerFullAccess" }),
            ),
            other => {
                return Err(RuntimeError::InvalidSpec(format!(
                    "unsupported Codex mode `{other}` (expected ask, auto_edit, untrusted, read_only, or full_access)"
                )));
            }
        };
        Ok(Self {
            mode_id: canonical.to_owned(),
            approval_policy,
            sandbox,
            sandbox_policy,
        })
    }
}

fn available_modes_json(current_mode_id: &str) -> String {
    json!({
        "currentModeId": current_mode_id,
        "availableModes": [
            { "id": "ask", "name": "Ask", "description": "Workspace write sandbox; asks on approval" },
            { "id": "untrusted", "name": "Untrusted", "description": "Read-only sandbox; asks before commands" },
            { "id": "read_only", "name": "Read only", "description": "Read-only sandbox; no edits" },
            { "id": "full_access", "name": "Full access", "description": "No sandbox and no approval prompts" },
        ]
    })
    .to_string()
}

/// Converts soramux's ACP `McpServer` list into a Codex `thread/start.config.mcp_servers` table
/// without ever writing to the user's `config.toml`.
#[must_use]
pub fn build_codex_mcp_config(mcp_servers: &[McpServer]) -> Option<Map<String, Value>> {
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
    let mut config = Map::new();
    config.insert("mcp_servers".to_owned(), Value::Object(servers));
    Some(config)
}

#[derive(Debug)]
struct ActiveTurn {
    turn_id: Option<String>,
    tx: oneshot::Sender<PromptTurnEnded>,
}

#[derive(Debug)]
struct CodexSharedState {
    next_id: AtomicI64,
    pending_rpc: Mutex<HashMap<i64, oneshot::Sender<Result<Value, RuntimeError>>>>,
    active_turn: Mutex<Option<ActiveTurn>>,
    mode: Mutex<CodexModeState>,
    models: Mutex<Vec<CodexModelEntry>>,
    selected_model: Mutex<String>,
    selected_effort: Mutex<String>,
    thread_id: Mutex<String>,
    last_error: Mutex<Option<String>>,
}

impl CodexSharedState {
    fn new() -> Result<Self, RuntimeError> {
        Ok(Self {
            next_id: AtomicI64::new(1),
            pending_rpc: Mutex::new(HashMap::new()),
            active_turn: Mutex::new(None),
            mode: Mutex::new(CodexModeState::from_mode_id(DEFAULT_MODE_ID)?),
            models: Mutex::new(Vec::new()),
            selected_model: Mutex::new(String::new()),
            selected_effort: Mutex::new(String::new()),
            thread_id: Mutex::new(String::new()),
            last_error: Mutex::new(None),
        })
    }

    fn thread_id(&self) -> String {
        self.thread_id.lock().ok().map_or_default(|g| g.clone())
    }

    fn build_config_options(&self) -> Vec<SessionConfigOption> {
        let models = self.models.lock().ok().map_or_default(|g| g.clone());
        if models.is_empty() {
            return Vec::new();
        }
        let selected_model = self
            .selected_model
            .lock()
            .ok()
            .map_or_default(|g| g.clone());
        let active = models
            .iter()
            .find(|m| m.id == selected_model)
            .or_else(|| models.iter().find(|m| m.is_default))
            .unwrap_or(&models[0]);
        let current_model_id = if selected_model.is_empty() {
            active.id.clone()
        } else {
            selected_model
        };
        let selected_effort = self
            .selected_effort
            .lock()
            .ok()
            .map_or_default(|g| g.clone());

        let model_choices: Vec<SessionConfigSelectOption> = models
            .iter()
            .map(|m| {
                let mut opt = SessionConfigSelectOption::new(m.id.clone(), m.name.clone());
                if !m.description.is_empty() {
                    opt = opt.description(m.description.clone());
                }
                opt
            })
            .collect();

        let mut options = vec![
            SessionConfigOption::select("model", "Model", current_model_id, model_choices)
                .category(SessionConfigOptionCategory::Model),
        ];

        if !active.supported_efforts.is_empty() {
            let current_effort = if !selected_effort.is_empty()
                && active
                    .supported_efforts
                    .iter()
                    .any(|(id, _)| id == &selected_effort)
            {
                selected_effort
            } else if !active.default_effort.is_empty() {
                active.default_effort.clone()
            } else {
                active.supported_efforts[0].0.clone()
            };
            let effort_choices: Vec<SessionConfigSelectOption> = active
                .supported_efforts
                .iter()
                .map(|(id, desc)| {
                    let mut opt = SessionConfigSelectOption::new(id.clone(), id.clone());
                    if !desc.is_empty() {
                        opt = opt.description(desc.clone());
                    }
                    opt
                })
                .collect();
            options.push(
                SessionConfigOption::select(
                    "thought_level",
                    "Reasoning effort",
                    current_effort,
                    effort_choices,
                )
                .category(SessionConfigOptionCategory::ThoughtLevel),
            );
        }
        options
    }

    fn fail_all_pending(&self, reason: &str) {
        if let Ok(mut pending) = self.pending_rpc.lock() {
            for (_, tx) in pending.drain() {
                let _ = tx.send(Err(RuntimeError::Acp {
                    code: -32001,
                    message: reason.to_owned(),
                }));
            }
        }
        if let Ok(mut turn) = self.active_turn.lock()
            && let Some(active) = turn.take()
        {
            let _ = active.tx.send(PromptTurnEnded {
                stop_reason: PromptStopReason::PROMPT_STOP_REASON_ERROR.into(),
                error_message: reason.to_owned(),
                unix_ms: now_ms(),
                ..Default::default()
            });
        }
    }
}

/// Live direct `codex app-server` session handle.
#[derive(Debug)]
pub(crate) struct CodexAppServerHandle {
    writer: NdjsonWriter,
    core: Arc<DirectSessionCore>,
    shared: Arc<CodexSharedState>,
    acp_session_id: String,
    prompt_capabilities: PromptCapabilities,
    shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
}

impl CodexAppServerHandle {
    pub(crate) async fn connect<W, R>(
        writer: W,
        reader: R,
        config: AcpSessionConfig,
    ) -> Result<(Self, AcpInitInfo, mpsc::UnboundedReceiver<AcpClientEvent>), RuntimeError>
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
        let shared = Arc::new(CodexSharedState::new()?);
        let ndjson_writer = NdjsonWriter::new(writer);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let task_core = Arc::clone(&core);
        let task_shared = Arc::clone(&shared);
        let task_writer = ndjson_writer.clone();
        let reader_task = tokio::spawn(async move {
            run_reader_loop(reader, task_writer, task_core, task_shared, shutdown_rx).await;
        });

        let mut handle = Self {
            writer: ndjson_writer,
            core,
            shared,
            acp_session_id: String::new(),
            prompt_capabilities: PromptCapabilities {
                image: true,
                audio: false,
                embedded_context: false,
            },
            shutdown_tx: Mutex::new(Some(shutdown_tx)),
            reader_task: Mutex::new(Some(reader_task)),
        };

        let init = match handle.handshake(&config).await {
            Ok(init) => init,
            Err(err) => {
                handle.shutdown().await;
                return Err(err);
            }
        };
        handle.acp_session_id.clone_from(&init.acp_session_id);
        handle.prompt_capabilities = init.prompt_capabilities;
        Ok((handle, init, events_rx))
    }

    async fn send_request(&self, method: &str, params: Value) -> Result<Value, RuntimeError> {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.shared
            .pending_rpc
            .lock()
            .map_err(|_| RuntimeError::InvalidSpec("codex rpc table poisoned".to_owned()))?
            .insert(id, tx);
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.writer.write_json(&frame).await {
            if let Ok(mut pending) = self.shared.pending_rpc.lock() {
                pending.remove(&id);
            }
            return Err(err);
        }
        rx.await.map_err(|_| RuntimeError::ConnectionClosed)?
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<(), RuntimeError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.writer.write_json(&frame).await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "linear initialize -> thread/start|resume -> model/list handshake"
    )]
    async fn handshake(&self, config: &AcpSessionConfig) -> Result<AcpInitInfo, RuntimeError> {
        let init_resp = self
            .send_request(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": config.client_name,
                        "version": config.client_version,
                    },
                    "capabilities": {
                        "experimentalApi": false,
                    }
                }),
            )
            .await?;

        self.send_notification("initialized", json!({})).await?;

        let agent_name = init_resp
            .get("userAgent")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| Some("codex-app-server".to_owned()));
        let agent_version = init_resp
            .get("platformOs")
            .and_then(Value::as_str)
            .map(str::to_owned);

        let cwd = config
            .agent_root
            .as_ref()
            .unwrap_or(&config.working_dir)
            .to_string_lossy()
            .into_owned();
        let mode_state = self
            .shared
            .mode
            .lock()
            .map(|g| g.clone())
            .map_err(|_| RuntimeError::InvalidSpec("codex mode lock poisoned".to_owned()))?;

        let mut thread_params = Map::new();
        thread_params.insert("cwd".to_owned(), Value::String(cwd));
        thread_params.insert(
            "approvalPolicy".to_owned(),
            Value::String(mode_state.approval_policy.to_owned()),
        );
        thread_params.insert(
            "sandbox".to_owned(),
            Value::String(mode_state.sandbox.to_owned()),
        );
        if !config.probe_only
            && let Some(primer) = config.system_prompt.as_deref().filter(|s| !s.is_empty())
        {
            thread_params.insert(
                "developerInstructions".to_owned(),
                Value::String(primer.to_owned()),
            );
        }
        if !config.probe_only
            && let Some(mcp_cfg) = build_codex_mcp_config(&config.mcp_servers)
        {
            thread_params.insert("config".to_owned(), Value::Object(mcp_cfg));
        }

        let (thread_resp, resumed) = if let Some(resume_id) = config
            .resume_acp_session_id
            .as_deref()
            .filter(|s| !s.is_empty())
            && !config.probe_only
        {
            thread_params.insert("threadId".to_owned(), Value::String(resume_id.to_owned()));
            let resp = self
                .send_request("thread/resume", Value::Object(thread_params))
                .await?;
            (resp, true)
        } else {
            if config.probe_only {
                thread_params.insert("ephemeral".to_owned(), Value::Bool(true));
            }
            let resp = self
                .send_request("thread/start", Value::Object(thread_params))
                .await?;
            (resp, false)
        };

        let thread_id = thread_resp
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RuntimeError::Acp {
                code: -32603,
                message: "codex thread/start response missing thread.id".to_owned(),
            })?
            .to_owned();

        if let Ok(mut guard) = self.shared.thread_id.lock() {
            guard.clone_from(&thread_id);
        }
        if let Some(model) = thread_resp.get("model").and_then(Value::as_str)
            && let Ok(mut guard) = self.shared.selected_model.lock()
        {
            guard.clone_from(&model.to_owned());
        }

        // Best-effort `model/list`; some mock or older app-server builds may omit it.
        let models = match self
            .send_request("model/list", json!({ "includeHidden": false }))
            .await
        {
            Ok(resp) => parse_model_list(&resp),
            Err(err) => {
                tracing::debug!(error = %err, "codex model/list failed; continuing without catalog");
                Vec::new()
            }
        };
        let supports_image = models.is_empty() || models.iter().any(|m| m.supports_image);
        if let Ok(mut guard) = self.shared.models.lock() {
            *guard = models;
        }
        let config_options = self.shared.build_config_options();
        let config_options_json = if config_options.is_empty() {
            None
        } else {
            serde_json::to_string(&config_options).ok()
        };

        let system_prompt_applied = !config.probe_only
            && config
                .system_prompt
                .as_deref()
                .is_some_and(|s| !s.is_empty());

        Ok(AcpInitInfo {
            protocol_version: ACP_PROTOCOL_VERSION,
            agent_name,
            agent_version,
            load_session_supported: true,
            close_session_supported: false,
            auth_methods: Vec::new(),
            auth_methods_json: "[]".to_owned(),
            acp_session_id: thread_id,
            resumed,
            modes_json: Some(available_modes_json(&mode_state.mode_id)),
            current_mode_id: Some(mode_state.mode_id),
            config_options,
            config_options_json,
            prompt_capabilities: PromptCapabilities {
                image: supports_image,
                audio: false,
                embedded_context: false,
            },
            session_meta_json: None,
            system_prompt_supported: true,
            system_prompt_applied,
        })
    }

    pub(crate) fn acp_session_id(&self) -> &str {
        &self.acp_session_id
    }

    pub(crate) const fn prompt_image_supported(&self) -> bool {
        self.prompt_capabilities.image
    }

    pub(crate) const fn prompt_audio_supported(&self) -> bool {
        self.prompt_capabilities.audio
    }

    pub(crate) const fn prompt_embedded_context_supported(&self) -> bool {
        self.prompt_capabilities.embedded_context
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
                "turn/start is disabled in probe-only mode".to_owned(),
            ));
        }
        let input = self.build_turn_input(request, attachments).await?;
        let mode_state = self
            .shared
            .mode
            .lock()
            .map(|g| g.clone())
            .map_err(|_| RuntimeError::InvalidSpec("codex mode lock poisoned".to_owned()))?;
        let selected_model = self
            .shared
            .selected_model
            .lock()
            .ok()
            .map_or_default(|g| g.clone());
        let selected_effort = self
            .shared
            .selected_effort
            .lock()
            .ok()
            .map_or_default(|g| g.clone());

        let (turn_tx, turn_rx) = oneshot::channel();
        {
            let mut active =
                self.shared.active_turn.lock().map_err(|_| {
                    RuntimeError::InvalidSpec("codex turn lock poisoned".to_owned())
                })?;
            if active.is_some() {
                return Err(RuntimeError::InvalidSpec(
                    "codex turn already in flight".to_owned(),
                ));
            }
            *active = Some(ActiveTurn {
                turn_id: None,
                tx: turn_tx,
            });
        }
        if let Ok(mut err) = self.shared.last_error.lock() {
            *err = None;
        }

        let mut params = Map::new();
        params.insert(
            "threadId".to_owned(),
            Value::String(self.acp_session_id.clone()),
        );
        params.insert("input".to_owned(), Value::Array(input));
        params.insert(
            "approvalPolicy".to_owned(),
            Value::String(mode_state.approval_policy.to_owned()),
        );
        params.insert("sandboxPolicy".to_owned(), mode_state.sandbox_policy);
        if !selected_model.is_empty() {
            params.insert("model".to_owned(), Value::String(selected_model));
        }
        if !selected_effort.is_empty() {
            params.insert("effort".to_owned(), Value::String(selected_effort));
        }

        let start_resp = match self.send_request("turn/start", Value::Object(params)).await {
            Ok(resp) => resp,
            Err(err) => {
                if let Ok(mut active) = self.shared.active_turn.lock() {
                    active.take();
                }
                if matches!(err, RuntimeError::ConnectionClosed) {
                    return Err(err);
                }
                return Ok(PromptTurnEnded {
                    session_id: self.core.session_id.clone(),
                    stop_reason: PromptStopReason::PROMPT_STOP_REASON_ERROR.into(),
                    error_message: err.to_string(),
                    unix_ms: now_ms(),
                    ..Default::default()
                });
            }
        };
        if let Some(turn_id) = start_resp.pointer("/turn/id").and_then(Value::as_str)
            && let Ok(mut active) = self.shared.active_turn.lock()
            && let Some(slot) = active.as_mut()
        {
            slot.turn_id = Some(turn_id.to_owned());
        }

        let mut ended = turn_rx.await.map_err(|_| RuntimeError::ConnectionClosed)?;
        ended.session_id.clone_from(&self.core.session_id);
        Ok(ended)
    }

    async fn build_turn_input(
        &self,
        request: &SendPromptRequest,
        attachments: &[ResolvedAttachment],
    ) -> Result<Vec<Value>, RuntimeError> {
        let mut items = Vec::new();
        let text = if !request.text.is_empty() || !attachments.is_empty() {
            enrich_prompt_text(&request.text, attachments)
        } else if !request.content_json.is_empty() {
            extract_text_from_content_json(&request.content_json)?
        } else {
            String::new()
        };
        if !text.is_empty() {
            items.push(json!({ "type": "text", "text": text }));
        }
        for rel in &request.resource_paths {
            let root = self.core.working_dir.clone();
            let rel_path = std::path::PathBuf::from(rel);
            let agent_root = self.core.agent_root.clone();
            let path = spawn_blocking(move || {
                let path = resolve_confined_path(&root, &rel_path)?;
                Ok(match agent_root {
                    Some(agent_root) => crate::acp::to_agent_path(&root, &agent_root, &path)?,
                    None => path,
                })
            })
            .await?;
            items.push(json!({
                "type": "mention",
                "name": path.file_name().map_or_else(|| rel.clone(), |n| n.to_string_lossy().into_owned()),
                "path": path.to_string_lossy(),
            }));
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
                let encoded = base64::engine::general_purpose::STANDARD.encode(data);
                items.push(json!({
                    "type": "image",
                    "url": format!("data:{};base64,{encoded}", attachment.mime_type),
                }));
            }
        }
        if items.is_empty() {
            return Err(RuntimeError::InvalidSpec("prompt is empty".to_owned()));
        }
        Ok(items)
    }

    pub(crate) fn cancel(&self) {
        self.core.bump_cancel();
        let turn_id = self
            .shared
            .active_turn
            .lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|t| t.turn_id.clone()));
        let Some(turn_id) = turn_id else {
            return;
        };
        let writer = self.writer.clone();
        let thread_id = self.acp_session_id.clone();
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        tokio::spawn(async move {
            let frame = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "turn/interrupt",
                "params": {
                    "threadId": thread_id,
                    "turnId": turn_id,
                }
            });
            let _ = writer.write_json(&frame).await;
        });
    }

    pub(crate) fn set_mode(&self, mode_id: &str) -> Result<(), RuntimeError> {
        let next = CodexModeState::from_mode_id(mode_id)?;
        let canonical = next.mode_id.clone();
        if let Ok(mut guard) = self.shared.mode.lock() {
            *guard = next;
        }
        self.core.emit_current_mode(&canonical);
        Ok(())
    }

    pub(crate) fn set_config_option(
        &self,
        config_id: &str,
        value_id: &str,
    ) -> Result<Vec<SessionConfigOption>, RuntimeError> {
        match config_id {
            "model" => {
                if let Ok(mut guard) = self.shared.selected_model.lock() {
                    value_id.clone_into(&mut guard);
                }
            }
            "thought_level" | "reasoning_effort" | "effort" => {
                if let Ok(mut guard) = self.shared.selected_effort.lock() {
                    value_id.clone_into(&mut guard);
                }
            }
            other => {
                return Err(RuntimeError::InvalidSpec(format!(
                    "unknown Codex config option `{other}`"
                )));
            }
        }
        let options = self.shared.build_config_options();
        self.core.emit_config_options(&options);
        Ok(options)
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
            tracing::warn!(session_id = %self.core.session_id, "codex app-server reader did not stop; aborting");
            task.abort();
        }
    }
}

impl Drop for CodexAppServerHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.get_mut().ok().and_then(Option::take) {
            let _ = tx.send(());
        }
    }
}

async fn run_reader_loop<R>(
    reader: R,
    writer: NdjsonWriter,
    core: Arc<DirectSessionCore>,
    shared: Arc<CodexSharedState>,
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
                    Ok(frame) => dispatch_frame(&frame, &writer, &core, &shared),
                    Err(err) => {
                        tracing::debug!(
                            session_id = %core.session_id,
                            error = %err,
                            "ignoring non-JSON line from codex app-server"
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
        .unwrap_or_else(|| "codex app-server disconnected".to_owned());
    shared.fail_all_pending(&reason);
    let _ = core.events.send(AcpClientEvent::Disconnected {
        error: disconnect_error,
    });
}

fn dispatch_frame(
    frame: &Value,
    writer: &NdjsonWriter,
    core: &Arc<DirectSessionCore>,
    shared: &Arc<CodexSharedState>,
) {
    let has_method = frame.get("method").and_then(Value::as_str).is_some();
    let id_val = frame.get("id");

    // 1. Response to a client request (`id` present, no `method`).
    if !has_method && let Some(id) = id_val.and_then(Value::as_i64) {
        let tx = shared
            .pending_rpc
            .lock()
            .ok()
            .and_then(|mut m| m.remove(&id));
        if let Some(tx) = tx {
            if let Some(err) = frame.get("error") {
                let err_code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
                let msg = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown codex app-server error")
                    .to_owned();
                let mapped = if err_code == -32000 {
                    RuntimeError::AcpAuthRequired(msg)
                } else {
                    RuntimeError::Acp {
                        code: i32::try_from(err_code).unwrap_or(-32603),
                        message: msg,
                    }
                };
                let _ = tx.send(Err(mapped));
            } else {
                let result = frame.get("result").cloned().unwrap_or(Value::Null);
                let _ = tx.send(Ok(result));
            }
        }
        return;
    }

    let Some(method) = frame.get("method").and_then(Value::as_str) else {
        return;
    };
    let params = frame.get("params").cloned().unwrap_or(Value::Null);

    // 2. Server-initiated JSON-RPC request (`id` + `method`).
    if let Some(id) = id_val.cloned() {
        let writer = writer.clone();
        let core = Arc::clone(core);
        let shared = Arc::clone(shared);
        let method = method.to_owned();
        tokio::spawn(async move {
            handle_server_request(id, &method, params, writer, core, shared).await;
        });
        return;
    }

    // 3. Server notification (`method` only).
    handle_notification(method, &params, core, shared);
}

async fn handle_server_request(
    id: Value,
    method: &str,
    params: Value,
    writer: NdjsonWriter,
    core: Arc<DirectSessionCore>,
    shared: Arc<CodexSharedState>,
) {
    let response = match method {
        "item/commandExecution/requestApproval" | "execCommandApproval" => {
            let cmd = params
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("run command");
            let tool_call = json!({
                "toolCallId": params.get("itemId").and_then(Value::as_str).unwrap_or("cmd"),
                "title": cmd,
                "kind": "execute",
                "rawInput": params,
            });
            let decision = core
                .request_permission(
                    shared.thread_id(),
                    tool_call.to_string(),
                    standard_permission_options(),
                )
                .await;
            let codex_decision = map_codex_approval_decision(&decision);
            json!({ "id": id, "result": { "decision": codex_decision } })
        }
        "item/fileChange/requestApproval" | "applyPatchApproval" => {
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .or_else(|| params.get("grantRoot").and_then(Value::as_str))
                .unwrap_or("apply file changes");
            let tool_call = json!({
                "toolCallId": params.get("itemId").and_then(Value::as_str).unwrap_or("patch"),
                "title": reason,
                "kind": "edit",
                "rawInput": params,
            });
            let decision = core
                .request_permission(
                    shared.thread_id(),
                    tool_call.to_string(),
                    standard_permission_options(),
                )
                .await;
            let codex_decision = map_codex_approval_decision(&decision);
            json!({ "id": id, "result": { "decision": codex_decision } })
        }
        "item/permissions/requestApproval" => {
            let tool_call = json!({
                "toolCallId": params.get("itemId").and_then(Value::as_str).unwrap_or("perms"),
                "title": params.get("reason").and_then(Value::as_str).unwrap_or("grant permissions"),
                "kind": "other",
                "rawInput": params,
            });
            let decision = core
                .request_permission(
                    shared.thread_id(),
                    tool_call.to_string(),
                    standard_permission_options(),
                )
                .await;
            let result = match decision {
                AcpPermissionDecision::Selected(ref opt) if opt == "allow_always" => json!({
                    "permissions": params.get("permissions").cloned().unwrap_or_else(|| json!({})),
                    "scope": "session",
                }),
                AcpPermissionDecision::Selected(ref opt) if opt == "allow_once" => json!({
                    "permissions": params.get("permissions").cloned().unwrap_or_else(|| json!({})),
                    "scope": "turn",
                }),
                _ => json!({ "permissions": {}, "scope": "turn" }),
            };
            json!({ "id": id, "result": result })
        }
        "item/tool/requestUserInput" => {
            json!({ "id": id, "result": { "answers": {} } })
        }
        "mcpServer/elicitation/request" => {
            json!({ "id": id, "result": { "action": "decline" } })
        }
        other => {
            tracing::debug!(method = other, "unsupported codex app-server request");
            json!({
                "id": id,
                "error": {
                    "code": -32601,
                    "message": format!("unsupported server request `{other}`"),
                }
            })
        }
    };
    let _ = writer.write_json(&response).await;
}

fn map_codex_approval_decision(decision: &AcpPermissionDecision) -> &'static str {
    match decision {
        AcpPermissionDecision::Selected(opt) if opt == "allow_always" => "acceptForSession",
        AcpPermissionDecision::Selected(opt) if opt == "allow_once" => "accept",
        AcpPermissionDecision::Selected(opt) if opt == "reject_always" => "cancel",
        AcpPermissionDecision::Selected(_) => "decline",
        AcpPermissionDecision::Cancelled => "cancel",
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "single notification dispatch table keeps the wire mapping easy to audit"
)]
fn handle_notification(
    method: &str,
    params: &Value,
    core: &DirectSessionCore,
    shared: &CodexSharedState,
) {
    match method {
        "item/agentMessage/delta" | "item/plan/delta" => {
            if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                core.emit_message_chunk(delta);
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                core.emit_thought_chunk(delta);
            }
        }
        "item/started" => {
            if let Some(item) = params.get("item") {
                emit_codex_item_started(core, item);
            }
        }
        "item/completed" => {
            if let Some(item) = params.get("item") {
                emit_codex_item_completed(core, item);
            }
        }
        "item/commandExecution/outputDelta" | "item/fileChange/outputDelta" => {
            let item_id = params
                .get("itemId")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let delta = params.get("delta").and_then(Value::as_str);
            core.emit_tool_call_update(item_id, None, Some("in_progress"), delta, None);
        }
        "item/fileChange/patchUpdated" => {
            let item_id = params
                .get("itemId")
                .and_then(Value::as_str)
                .unwrap_or("patch");
            core.emit_tool_call_update(
                item_id,
                None,
                Some("in_progress"),
                None,
                Some(params.clone()),
            );
        }
        "turn/plan/updated" => {
            if let Some(plan) = params.get("plan").and_then(Value::as_array) {
                let entries: Vec<Value> = plan
                    .iter()
                    .map(|step| {
                        let status = match step.get("status").and_then(Value::as_str) {
                            Some("completed") => "completed",
                            Some("inProgress" | "in_progress") => "in_progress",
                            _ => "pending",
                        };
                        json!({
                            "content": step.get("step").and_then(Value::as_str).unwrap_or_default(),
                            "priority": "medium",
                            "status": status,
                        })
                    })
                    .collect();
                core.emit_plan(&entries);
            }
        }
        "turn/started" => {
            if let Some(turn_id) = params.pointer("/turn/id").and_then(Value::as_str)
                && let Ok(mut active) = shared.active_turn.lock()
                && let Some(slot) = active.as_mut()
                && slot.turn_id.is_none()
            {
                slot.turn_id = Some(turn_id.to_owned());
            }
        }
        "turn/completed" => {
            let turn_id = params.pointer("/turn/id").and_then(Value::as_str);
            let status = params
                .pointer("/turn/status")
                .and_then(Value::as_str)
                .unwrap_or("completed");
            let stop_reason = match status {
                "interrupted" => PromptStopReason::PROMPT_STOP_REASON_CANCELLED,
                "failed" => PromptStopReason::PROMPT_STOP_REASON_ERROR,
                _ => PromptStopReason::PROMPT_STOP_REASON_END_TURN,
            };
            let error_message = if stop_reason == PromptStopReason::PROMPT_STOP_REASON_ERROR {
                params
                    .pointer("/turn/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| shared.last_error.lock().ok().and_then(|g| g.clone()))
                    .unwrap_or_else(|| "codex turn failed".to_owned())
            } else {
                String::new()
            };
            let active = shared.active_turn.lock().ok().and_then(|mut g| {
                let matches = g
                    .as_ref()
                    .is_some_and(|slot| match (&slot.turn_id, turn_id) {
                        (Some(a), Some(b)) => a == b,
                        _ => true,
                    });
                if matches { g.take() } else { None }
            });
            if let Some(active) = active {
                let _ = active.tx.send(PromptTurnEnded {
                    stop_reason: stop_reason.into(),
                    error_message,
                    unix_ms: now_ms(),
                    ..Default::default()
                });
            }
        }
        "thread/tokenUsage/updated" => {
            let used = params
                .pointer("/tokenUsage/total/totalTokens")
                .or_else(|| params.pointer("/tokenUsage/last/totalTokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let size = params
                .pointer("/tokenUsage/modelContextWindow")
                .and_then(Value::as_u64);
            core.emit_usage(used, size, None);
        }
        "error" => {
            let msg = params
                .pointer("/error/message")
                .or_else(|| params.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("codex error");
            if let Ok(mut guard) = shared.last_error.lock() {
                *guard = Some(msg.to_owned());
            }
        }
        _ => {}
    }
}

fn emit_codex_item_started(core: &DirectSessionCore, item: &Value) {
    let Some(item_type) = item.get("type").and_then(Value::as_str) else {
        return;
    };
    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("item");
    let (title, kind, locations) = match item_type {
        "commandExecution" => {
            let cmd = item
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("command");
            (cmd.to_owned(), "execute", None)
        }
        "fileChange" => ("edit files".to_owned(), "edit", file_change_locations(item)),
        "mcpToolCall" => {
            let tool = item
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("mcp tool");
            let server = item.get("server").and_then(Value::as_str).unwrap_or("mcp");
            (format!("{server}.{tool}"), "other", None)
        }
        "dynamicToolCall" => (
            item.get("tool")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_owned(),
            "other",
            None,
        ),
        "webSearch" => (
            item.get("query")
                .and_then(Value::as_str)
                .unwrap_or("web search")
                .to_owned(),
            "fetch",
            None,
        ),
        "collabAgentToolCall" => ("delegate agent".to_owned(), "other", None),
        _ => return,
    };
    core.emit_tool_call(
        item_id,
        &title,
        kind,
        "in_progress",
        Some(item.clone()),
        locations,
    );
}

fn emit_codex_item_completed(core: &DirectSessionCore, item: &Value) {
    let Some(item_type) = item.get("type").and_then(Value::as_str) else {
        return;
    };
    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("item");
    let is_tool = matches!(
        item_type,
        "commandExecution"
            | "fileChange"
            | "mcpToolCall"
            | "dynamicToolCall"
            | "webSearch"
            | "collabAgentToolCall"
    );
    if !is_tool {
        return;
    }
    let failed = matches!(
        item.get("status").and_then(Value::as_str),
        Some("failed" | "declined")
    );
    let status = if failed { "failed" } else { "completed" };
    let text_output = item
        .get("aggregatedOutput")
        .and_then(Value::as_str)
        .or_else(|| item.pointer("/error/message").and_then(Value::as_str));
    core.emit_tool_call_update(item_id, None, Some(status), text_output, Some(item.clone()));
}

fn file_change_locations(item: &Value) -> Option<Vec<Value>> {
    let changes = item.get("changes")?.as_array()?;
    let locs: Vec<Value> = changes
        .iter()
        .filter_map(|c| c.get("path").and_then(Value::as_str))
        .map(|p| json!({ "path": p }))
        .collect();
    (!locs.is_empty()).then_some(locs)
}

fn parse_model_list(resp: &Value) -> Vec<CodexModelEntry> {
    let Some(data) = resp.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    data.iter()
        .filter_map(|m| {
            let id = m
                .get("id")
                .or_else(|| m.get("model"))
                .and_then(Value::as_str)?;
            if id.is_empty() {
                return None;
            }
            let name = m
                .get("displayName")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_owned();
            let description = m
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let default_effort = m
                .get("defaultReasoningEffort")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let supported_efforts = m
                .get("supportedReasoningEfforts")
                .and_then(Value::as_array)
                .map_or_default(|arr| {
                    arr.iter()
                        .filter_map(|e| {
                            if let Some(s) = e.as_str() {
                                return Some((s.to_owned(), String::new()));
                            }
                            let effort = e.get("reasoningEffort").and_then(Value::as_str)?;
                            let desc = e
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            Some((effort.to_owned(), desc.to_owned()))
                        })
                        .collect()
                });
            let is_default = m.get("isDefault").and_then(Value::as_bool).unwrap_or(false);
            let supports_image = m
                .get("inputModalities")
                .and_then(Value::as_array)
                .is_none_or(|mods| mods.iter().any(|x| x.as_str() == Some("image")));
            Some(CodexModelEntry {
                id: id.to_owned(),
                name,
                description,
                default_effort,
                supported_efforts,
                is_default,
                supports_image,
            })
        })
        .collect()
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
    fn maps_codex_modes_and_approval_decisions() {
        let ask = CodexModeState::from_mode_id("ask").unwrap();
        assert_eq!(ask.approval_policy, "on-request");
        assert_eq!(ask.sandbox, "workspace-write");

        let full = CodexModeState::from_mode_id("full_access").unwrap();
        assert_eq!(full.approval_policy, "never");
        assert_eq!(full.sandbox, "danger-full-access");

        assert!(CodexModeState::from_mode_id("invalid_mode").is_err());

        assert_eq!(
            map_codex_approval_decision(&AcpPermissionDecision::Selected("allow_once".to_owned())),
            "accept"
        );
        assert_eq!(
            map_codex_approval_decision(&AcpPermissionDecision::Selected(
                "allow_always".to_owned()
            )),
            "acceptForSession"
        );
        assert_eq!(
            map_codex_approval_decision(&AcpPermissionDecision::Selected("reject_once".to_owned())),
            "decline"
        );
        assert_eq!(
            map_codex_approval_decision(&AcpPermissionDecision::Cancelled),
            "cancel"
        );
    }

    #[test]
    fn builds_codex_mcp_config_table() {
        let servers = vec![McpServer::Stdio(
            McpServerStdio::new("soramux", "/usr/local/bin/soramux")
                .args(vec!["mcp".to_owned()])
                .env(vec![EnvVariable::new("SORAMUX_SESSION_ID", "s-1")]),
        )];
        let cfg = build_codex_mcp_config(&servers).unwrap();
        assert_eq!(
            cfg["mcp_servers"]["soramux"]["command"],
            json!("/usr/local/bin/soramux")
        );
        assert_eq!(cfg["mcp_servers"]["soramux"]["args"], json!(["mcp"]));
        assert_eq!(
            cfg["mcp_servers"]["soramux"]["env"]["SORAMUX_SESSION_ID"],
            json!("s-1")
        );
        assert!(build_codex_mcp_config(&[]).is_none());
    }

    #[test]
    fn parses_model_list_and_builds_config_options() {
        let resp = json!({
            "data": [{
                "id": "gpt-5.4",
                "displayName": "GPT-5.4",
                "description": "Flagship coding model",
                "isDefault": true,
                "defaultReasoningEffort": "medium",
                "inputModalities": ["text", "image"],
                "supportedReasoningEfforts": [
                    { "reasoningEffort": "low", "description": "Fast" },
                    { "reasoningEffort": "medium", "description": "Balanced" },
                    { "reasoningEffort": "high", "description": "Deep" }
                ]
            }]
        });
        let models = parse_model_list(&resp);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-5.4");
        assert_eq!(models[0].supported_efforts.len(), 3);
        let shared = CodexSharedState::new().unwrap();
        *shared.models.lock().unwrap() = models;
        let opts = shared.build_config_options();
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0].id.0.as_ref(), "model");
        assert_eq!(opts[1].id.0.as_ref(), "thought_level");
    }
}
