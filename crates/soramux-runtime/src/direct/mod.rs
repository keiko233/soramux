//! Built-in direct CLI protocol bridges (ADR 0022).
//!
//! Translates native structured stdio protocols (`codex app-server --listen stdio://` and
//! `claude -p --input-format stream-json --output-format stream-json`) into the exact same
//! [`AcpInitInfo`], [`AcpClientEvent`], [`AcpPermissionPrompt`], and [`PromptTurnEnded`] types
//! emitted by the official `agent-client-protocol` SDK client.
//!
//! Zero extra subprocesses, zero changes to `soramux-daemon` actors or Web UI transcript rendering.

pub mod claude;
pub mod codex;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use soramux_core::proto::AcpUpdate;
use tokio::io::{AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{Mutex, mpsc, oneshot, watch};

use crate::acp::{AcpClientEvent, AcpPermissionDecision, AcpPermissionOption, AcpPermissionPrompt};
use crate::{ACP_PROTOCOL_VERSION, RuntimeError};

/// Returns the current wall-clock timestamp in Unix milliseconds.
pub(crate) fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Shared state for emitting ACP-shaped updates and permission prompts from a direct CLI bridge.
#[derive(Debug)]
pub(crate) struct DirectSessionCore {
    pub(crate) session_id: String,
    pub(crate) working_dir: PathBuf,
    pub(crate) agent_root: Option<PathBuf>,
    pub(crate) probe_only: bool,
    pub(crate) events: mpsc::UnboundedSender<AcpClientEvent>,
    pub(crate) next_index: AtomicU64,
    pub(crate) cancel_gen: watch::Sender<u64>,
}

impl DirectSessionCore {
    pub(crate) fn new(
        session_id: String,
        working_dir: PathBuf,
        agent_root: Option<PathBuf>,
        probe_only: bool,
        first_index: u64,
        events: mpsc::UnboundedSender<AcpClientEvent>,
    ) -> Self {
        Self {
            session_id,
            working_dir,
            agent_root,
            probe_only,
            events,
            next_index: AtomicU64::new(first_index),
            cancel_gen: watch::Sender::new(0),
        }
    }

    pub(crate) fn reserve_indices(&self, count: usize) -> u64 {
        if count == 0 {
            return self.next_index.load(Ordering::Relaxed);
        }
        self.next_index.fetch_add(count as u64, Ordering::Relaxed)
    }

    pub(crate) fn bump_cancel(&self) {
        self.cancel_gen.send_modify(|g| *g = g.wrapping_add(1));
    }

    pub(crate) fn emit_update(&self, update: &Value) {
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let msg = AcpUpdate {
            session_id: self.session_id.clone(),
            index: self.next_index.fetch_add(1, Ordering::Relaxed),
            kind,
            update_json: update.to_string(),
            acp_protocol_version: u32::from(ACP_PROTOCOL_VERSION),
            unix_ms: now_ms(),
            ..Default::default()
        };
        if self.events.send(AcpClientEvent::Update(msg)).is_err() {
            tracing::debug!(session_id = %self.session_id, "direct CLI update dropped: no receiver");
        }
    }

    pub(crate) fn emit_message_chunk(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.emit_update(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
        }));
    }

    pub(crate) fn emit_thought_chunk(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.emit_update(&json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": text },
        }));
    }

    pub(crate) fn emit_tool_call(
        &self,
        tool_call_id: &str,
        title: &str,
        kind: &str,
        status: &str,
        raw_input: Option<Value>,
        locations: Option<Vec<Value>>,
    ) {
        let mut obj = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": tool_call_id,
            "title": title,
            "kind": kind,
            "status": status,
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(input) = raw_input {
                map.insert("rawInput".to_owned(), input);
            }
            if let Some(locs) = locations
                && !locs.is_empty()
            {
                map.insert("locations".to_owned(), Value::Array(locs));
            }
        }
        self.emit_update(&obj);
    }

    pub(crate) fn emit_tool_call_update(
        &self,
        tool_call_id: &str,
        title: Option<&str>,
        status: Option<&str>,
        text_output: Option<&str>,
        raw_output: Option<Value>,
    ) {
        let mut obj = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": tool_call_id,
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(t) = title {
                map.insert("title".to_owned(), Value::String(t.to_owned()));
            }
            if let Some(s) = status {
                map.insert("status".to_owned(), Value::String(s.to_owned()));
            }
            if let Some(out) = text_output
                && !out.is_empty()
            {
                map.insert(
                    "content".to_owned(),
                    json!([{
                        "type": "content",
                        "content": { "type": "text", "text": out },
                    }]),
                );
            }
            if let Some(raw) = raw_output {
                map.insert("rawOutput".to_owned(), raw);
            }
        }
        self.emit_update(&obj);
    }

    pub(crate) fn emit_plan(&self, entries: &[Value]) {
        self.emit_update(&json!({
            "sessionUpdate": "plan",
            "entries": entries,
        }));
    }

    pub(crate) fn emit_config_options(
        &self,
        options: &[agent_client_protocol::v1::schema::SessionConfigOption],
    ) {
        if let Ok(val) = serde_json::to_value(options) {
            self.emit_update(&json!({
                "sessionUpdate": "config_option_update",
                "configOptions": val,
            }));
        }
    }

    pub(crate) fn emit_current_mode(&self, mode_id: &str) {
        self.emit_update(&json!({
            "sessionUpdate": "current_mode_update",
            "currentModeId": mode_id,
        }));
    }

    pub(crate) fn emit_usage(&self, used: u64, size: Option<u64>, cost_usd: Option<f64>) {
        let mut obj = json!({
            "sessionUpdate": "usage_update",
            "used": used,
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(size) = size {
                map.insert("size".to_owned(), json!(size));
            }
            if let Some(amount) = cost_usd {
                map.insert(
                    "cost".to_owned(),
                    json!({ "amount": amount, "currency": "USD" }),
                );
            }
        }
        self.emit_update(&obj);
    }

    /// Posts a permission request to the daemon and awaits the human/policy decision or turn
    /// cancellation. Returns [`AcpPermissionDecision::Cancelled`] immediately in probe-only mode
    /// or when the event receiver is gone.
    pub(crate) async fn request_permission(
        &self,
        acp_session_id: String,
        tool_call_json: String,
        options: Vec<AcpPermissionOption>,
    ) -> AcpPermissionDecision {
        if self.probe_only {
            return AcpPermissionDecision::Cancelled;
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        let prompt = AcpPermissionPrompt::new(
            self.session_id.clone(),
            acp_session_id,
            tool_call_json,
            options,
            reply_tx,
        );
        let mut cancel = self.cancel_gen.subscribe();
        cancel.mark_unchanged();
        if self
            .events
            .send(AcpClientEvent::PermissionRequested(prompt))
            .is_err()
        {
            return AcpPermissionDecision::Cancelled;
        }
        tokio::select! {
            decision = reply_rx => decision.unwrap_or(AcpPermissionDecision::Cancelled),
            _ = cancel.changed() => AcpPermissionDecision::Cancelled,
        }
    }
}

/// Standard four-choice ACP permission menu used by direct CLI bridges.
pub(crate) fn standard_permission_options() -> Vec<AcpPermissionOption> {
    vec![
        AcpPermissionOption {
            option_id: "allow_once".to_owned(),
            name: "Allow once".to_owned(),
            kind: "allow_once".to_owned(),
        },
        AcpPermissionOption {
            option_id: "allow_always".to_owned(),
            name: "Allow for session".to_owned(),
            kind: "allow_always".to_owned(),
        },
        AcpPermissionOption {
            option_id: "reject_once".to_owned(),
            name: "Deny".to_owned(),
            kind: "reject_once".to_owned(),
        },
        AcpPermissionOption {
            option_id: "reject_always".to_owned(),
            name: "Deny & cancel turn".to_owned(),
            kind: "reject_always".to_owned(),
        },
    ]
}

/// Async NDJSON line writer shared across tasks for one direct CLI subprocess.
#[derive(Clone)]
pub(crate) struct NdjsonWriter {
    inner: Arc<Mutex<Box<dyn AsyncWrite + Send + Unpin>>>,
}

impl std::fmt::Debug for NdjsonWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NdjsonWriter").finish_non_exhaustive()
    }
}

impl NdjsonWriter {
    pub(crate) fn new<W>(writer: W) -> Self
    where
        W: AsyncWrite + Send + Unpin + 'static,
    {
        Self {
            inner: Arc::new(Mutex::new(Box::new(writer))),
        }
    }

    pub(crate) async fn write_json(&self, value: &Value) -> Result<(), RuntimeError> {
        let mut line = serde_json::to_vec(value)
            .map_err(|e| RuntimeError::InvalidSpec(format!("serialize direct CLI frame: {e}")))?;
        line.push(b'\n');
        let mut guard = self.inner.lock().await;
        guard
            .write_all(&line)
            .await
            .map_err(|_| RuntimeError::ConnectionClosed)?;
        guard
            .flush()
            .await
            .map_err(|_| RuntimeError::ConnectionClosed)?;
        Ok(())
    }
}
