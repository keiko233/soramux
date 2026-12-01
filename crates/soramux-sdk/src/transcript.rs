//! Incremental folding of verbatim ACP session updates.

use agent_client_protocol::v1::schema::{ContentBlock, SessionUpdate, ToolCall, ToolCallUpdate};
use soramux_proto::v1::{AcpUpdate, PromptTurnEnded};

/// A transcript item retained for rendering.
#[derive(Debug, Clone, PartialEq)]
pub enum TranscriptEntry {
    /// Adjacent chunks of one message/thought are joined in this block list.
    Content {
        kind: ContentKind,
        blocks: Vec<ContentBlock>,
    },
    /// Initial or updated tool-call information, merged by ACP tool call id.
    ToolCall {
        call: ToolCall,
        updates: Vec<ToolCallUpdate>,
    },
    /// Other typed ACP updates.
    Update(SessionUpdate),
    /// Invalid JSON or a JSON object unknown to this ACP SDK version.
    RawError {
        kind: String,
        raw: String,
        error: String,
    },
}

/// ACP streamed-content category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    UserMessage,
    AgentMessage,
    AgentThought,
}

/// Incrementally folded ACP transcript state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TranscriptState {
    /// Ordered user-visible transcript entries.
    pub entries: Vec<TranscriptEntry>,
    /// Most recent plan update (plan updates replace previous plan state).
    pub latest_plan: Option<SessionUpdate>,
    /// Most recent current-mode update.
    pub current_mode: Option<agent_client_protocol::v1::schema::CurrentModeUpdate>,
    /// Most recent usage/context-window update.
    pub usage: Option<agent_client_protocol::v1::schema::UsageUpdate>,
    /// Most recent session metadata update.
    pub session_info: Option<agent_client_protocol::v1::schema::SessionInfoUpdate>,
    /// Most recent available command list.
    pub available_commands: Option<agent_client_protocol::v1::schema::AvailableCommandsUpdate>,
    /// Stop reason of the most recently ended prompt turn.
    pub turn_ended: Option<PromptTurnEnded>,
    /// Highest transcript index applied.
    pub latest_index: u64,
}

impl TranscriptState {
    /// Applies one verbatim ACP update without reparsing prior transcript data.
    pub fn apply_update(&mut self, update: &AcpUpdate) {
        self.latest_index = self.latest_index.max(update.index);
        match serde_json::from_str::<SessionUpdate>(&update.update_json) {
            Ok(SessionUpdate::UserMessageChunk(chunk)) => self.push_chunk(ContentKind::UserMessage, chunk.content),
            Ok(SessionUpdate::AgentMessageChunk(chunk)) => self.push_chunk(ContentKind::AgentMessage, chunk.content),
            Ok(SessionUpdate::AgentThoughtChunk(chunk)) => self.push_chunk(ContentKind::AgentThought, chunk.content),
            Ok(SessionUpdate::ToolCall(call)) => {
                if let Some(TranscriptEntry::ToolCall { call: existing, .. }) = self.entries.iter_mut().find(|entry| matches!(entry, TranscriptEntry::ToolCall { call: existing, .. } if existing.tool_call_id == call.tool_call_id)) {
                    *existing = call;
                } else { self.entries.push(TranscriptEntry::ToolCall { call, updates: Vec::new() }); }
            }
            Ok(SessionUpdate::ToolCallUpdate(update)) => {
                if let Some(TranscriptEntry::ToolCall { call, updates }) = self.entries.iter_mut().find(|entry| matches!(entry, TranscriptEntry::ToolCall { call, .. } if call.tool_call_id == update.tool_call_id)) {
                    if let Some(value) = update.fields.title.as_ref() { call.title.clone_from(value); }
                    if let Some(value) = update.fields.kind { call.kind = value; }
                    if let Some(value) = update.fields.status { call.status = value; }
                    if let Some(value) = update.fields.name.as_ref() { call.name = Some(value.clone()); }
                    if let Some(value) = update.fields.content.as_ref() { call.content.clone_from(value); }
                    if let Some(value) = update.fields.locations.as_ref() { call.locations.clone_from(value); }
                    if let Some(value) = update.fields.raw_input.as_ref() { call.raw_input = Some(value.clone()); }
                    if let Some(value) = update.fields.raw_output.as_ref() { call.raw_output = Some(value.clone()); }
                    updates.push(update);
                }
                else { self.entries.push(TranscriptEntry::Update(SessionUpdate::ToolCallUpdate(update))); }
            }
            Ok(plan @ (SessionUpdate::Plan(_) | SessionUpdate::PlanUpdate(_))) => {
                self.latest_plan = Some(plan);
            }
            Ok(SessionUpdate::PlanRemoved(_)) => self.latest_plan = None,
            Ok(SessionUpdate::CurrentModeUpdate(mode)) => self.current_mode = Some(mode),
            Ok(SessionUpdate::UsageUpdate(usage)) => self.usage = Some(usage),
            Ok(SessionUpdate::SessionInfoUpdate(info)) => self.session_info = Some(info),
            Ok(SessionUpdate::AvailableCommandsUpdate(commands)) => self.available_commands = Some(commands),
            Ok(other) => self.entries.push(TranscriptEntry::Update(other)),
            Err(error) => self.entries.push(TranscriptEntry::RawError { kind: update.kind.clone(), raw: update.update_json.clone(), error: error.to_string() }),
        }
    }

    /// Applies completion metadata for a prompt turn.
    pub fn apply_turn_ended(&mut self, ended: &PromptTurnEnded) {
        self.turn_ended = Some(ended.clone());
    }

    /// Builds state by applying updates in iterator order.
    #[must_use]
    pub fn from_updates<'a>(iter: impl IntoIterator<Item = &'a AcpUpdate>) -> Self {
        let mut state = Self::default();
        for update in iter {
            state.apply_update(update);
        }
        state
    }

    fn push_chunk(&mut self, kind: ContentKind, block: ContentBlock) {
        if let Some(TranscriptEntry::Content {
            kind: previous,
            blocks,
        }) = self.entries.last_mut()
            && *previous == kind
        {
            blocks.push(block);
        } else {
            self.entries.push(TranscriptEntry::Content {
                kind,
                blocks: vec![block],
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(kind: &str, json: &str, index: u64) -> AcpUpdate {
        AcpUpdate {
            kind: kind.to_owned(),
            update_json: json.to_owned(),
            index,
            ..Default::default()
        }
    }

    #[test]
    fn coalesces_consecutive_chunks_and_keeps_kinds_separate() {
        let mut state = TranscriptState::default();
        state.apply_update(&update(
            "agent_message_chunk",
            r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"one"}}"#,
            1,
        ));
        state.apply_update(&update(
            "agent_message_chunk",
            r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"two"}}"#,
            2,
        ));
        state.apply_update(&update(
            "agent_thought_chunk",
            r#"{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"thought"}}"#,
            3,
        ));
        assert_eq!(state.entries.len(), 2);
        assert!(
            matches!(&state.entries[0], TranscriptEntry::Content { kind: ContentKind::AgentMessage, blocks } if blocks.len() == 2)
        );
        assert_eq!(state.latest_index, 3);
    }

    #[test]
    fn merges_tool_updates_and_keeps_typed_turn_state() {
        let mut state = TranscriptState::default();
        state.apply_update(&update(
            "tool_call",
            r#"{"sessionUpdate":"tool_call","toolCallId":"tool-1","title":"run"}"#,
            1,
        ));
        state.apply_update(&update("tool_call_update", r#"{"sessionUpdate":"tool_call_update","toolCallId":"tool-1","title":"done","status":"completed"}"#, 2));
        assert!(
            matches!(&state.entries[0], TranscriptEntry::ToolCall { call, updates } if call.title == "done" && updates.len() == 1)
        );
        state.apply_update(&update(
            "plan",
            r#"{"sessionUpdate":"plan","entries":[]}"#,
            3,
        ));
        state.apply_update(&update(
            "plan",
            r#"{"sessionUpdate":"plan","entries":[{"content":"new","status":"pending"}]}"#,
            4,
        ));
        assert!(matches!(state.latest_plan, Some(SessionUpdate::Plan(_))));
        state.apply_update(&update(
            "current_mode_update",
            r#"{"sessionUpdate":"current_mode_update","currentModeId":"plan"}"#,
            5,
        ));
        state.apply_update(&update(
            "usage_update",
            r#"{"sessionUpdate":"usage_update","used":12,"size":100}"#,
            6,
        ));
        assert!(state.current_mode.is_some());
        assert_eq!(state.usage.as_ref().map(|usage| usage.used), Some(12));
        let ended = PromptTurnEnded::default();
        state.apply_turn_ended(&ended);
        assert_eq!(state.turn_ended, Some(ended));
    }

    #[test]
    fn malformed_and_unknown_updates_are_preserved() {
        let mut state = TranscriptState::default();
        state.apply_update(&update("bad", "{", 1));
        state.apply_update(&update(
            "future",
            r#"{"sessionUpdate":"future_update","data":1}"#,
            2,
        ));
        assert_eq!(state.entries.len(), 2);
        assert!(
            state
                .entries
                .iter()
                .all(|entry| matches!(entry, TranscriptEntry::RawError { .. }))
        );
    }
}
