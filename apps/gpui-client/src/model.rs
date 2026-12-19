//! Pure-Rust domain models, ACP transcript projection, deterministic unified-diff
//! hunk slicing, and multi-window panel descriptors for `soramux-gpui-client`.

use std::collections::BTreeSet;

use agent_client_protocol::v1::schema::ContentBlock;
use gpui_kit::{
    SharedString,
    component::{
        IconName,
        diff::{DiffMode, DiffSide},
    },
};
use sha2::{Digest, Sha256};
use soramux_proto::v1::{
    AskKind, AskRequest, GitDiffScope, GitFileChange, PermissionOptionKind, Session, SessionStatus,
};
use soramux_sdk::{ContentKind, TranscriptEntry, TranscriptState};

pub const MAIN_WINDOW_ID: &str = "main";

/// Live zero-port daemon connection state vs offline interactive showcase.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ConnectionMode {
    #[default]
    Connecting,
    Live {
        cluster_id: String,
        version: String,
        endpoint: String,
    },
    Demo {
        reason: String,
    },
}

/// Built-in multi-pane workspace presets for `DockArea` (parity with `@soramux/web-ui`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkspacePreset {
    #[default]
    Default,
    Review,
    TerminalFocus,
    Frontend,
}

impl WorkspacePreset {
    pub const ALL: [Self; 4] = [
        Self::Default,
        Self::Review,
        Self::TerminalFocus,
        Self::Frontend,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Review => "Review",
            Self::TerminalFocus => "Terminal",
            Self::Frontend => "Frontend",
        }
    }

    pub fn element_id(self) -> &'static str {
        match self {
            Self::Default => "preset-default",
            Self::Review => "preset-review",
            Self::TerminalFocus => "preset-terminal",
            Self::Frontend => "preset-frontend",
        }
    }
}

/// Dockable panel categories (parity with `@soramux/web-ui`'s `DockPanelKind` + `Sessions`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PanelKind {
    Sessions,
    Transcript,
    Changes,
    Editor,
    Terminal,
    Context,
}

impl PanelKind {
    pub const SPAWNABLE: [Self; 5] = [
        Self::Transcript,
        Self::Changes,
        Self::Editor,
        Self::Terminal,
        Self::Context,
    ];

    pub fn slug(self) -> &'static str {
        match self {
            Self::Sessions => "sessions",
            Self::Transcript => "transcript",
            Self::Changes => "changes",
            Self::Editor => "editor",
            Self::Terminal => "terminal",
            Self::Context => "context",
        }
    }

    pub fn panel_name(self) -> &'static str {
        match self {
            Self::Sessions => "SoramuxSessionsPanel",
            Self::Transcript => "SoramuxTranscriptPanel",
            Self::Changes => "SoramuxChangesPanel",
            Self::Editor => "SoramuxEditorPanel",
            Self::Terminal => "SoramuxTerminalPanel",
            Self::Context => "SoramuxContextPanel",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sessions => "Sessions",
            Self::Transcript => "Transcript",
            Self::Changes => "Changes",
            Self::Editor => "Editor",
            Self::Terminal => "Terminal",
            Self::Context => "Context",
        }
    }

    pub fn short_spawn_label(self) -> &'static str {
        match self {
            Self::Sessions => "+Sess",
            Self::Transcript => "+Chat",
            Self::Changes => "+Diff",
            Self::Editor => "+Edit",
            Self::Terminal => "+Term",
            Self::Context => "+Ctx",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::Sessions => IconName::PanelLeft,
            Self::Transcript => IconName::Bot,
            Self::Changes => IconName::Replace,
            Self::Editor => IconName::File,
            Self::Terminal => IconName::SquareTerminal,
            Self::Context => IconName::Cpu,
        }
    }

    pub fn parse_panel_key(panel_key: &str) -> (Self, Option<u32>) {
        let (head, tail) = match panel_key.split_once(':') {
            Some((h, t)) => (h, t.parse::<u32>().ok()),
            None => (panel_key, None),
        };
        let kind = match head {
            "sessions" => Self::Sessions,
            "transcript" => Self::Transcript,
            "changes" => Self::Changes,
            "editor" | "files" => Self::Editor,
            "terminal" => Self::Terminal,
            "context" => Self::Context,
            _ => Self::Transcript,
        };
        (kind, tail)
    }
}

/// Formats a tab header label including multi-instance suffix (`#2`) and live Git badge.
pub fn format_panel_tab_title(panel_key: &str, changed_files_count: usize) -> String {
    let (kind, instance) = PanelKind::parse_panel_key(panel_key);
    let mut out = kind.label().to_owned();
    if let Some(n) = instance.filter(|&n| n > 1) {
        out.push_str(&format!(" #{n}"));
    }
    if kind == PanelKind::Changes && changed_files_count > 0 {
        out.push_str(&format!(" ({changed_files_count})"));
    }
    out
}

/// Lifecycle policy when the primary `"main"` window is closed while secondary
/// pop-out workspaces are still open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MainClosePolicy {
    #[default]
    CascadeQuit,
    KeepPopoutsAlive,
}

impl MainClosePolicy {
    pub fn label(self) -> &'static str {
        match self {
            Self::CascadeQuit => "Cascade Close Children",
            Self::KeepPopoutsAlive => "Keep Pop-outs Alive",
        }
    }
}

/// Role of a managed desktop workspace window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRole {
    Main,
    Popout { number: u32 },
}

impl WindowRole {
    pub fn badge(self) -> String {
        match self {
            Self::Main => "MAIN".to_owned(),
            Self::Popout { number } => format!("POP-OUT #{number}"),
        }
    }
}

/// Session summary projected for the left sidebar and window session selectors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub session_id: String,
    pub title: String,
    pub provider_id: String,
    pub model_id: String,
    pub branch: String,
    pub working_dir: String,
    pub status_label: String,
    pub is_active_turn: bool,
}

impl SessionSummary {
    pub fn from_proto(session: &Session) -> Self {
        let status_known = session.status.as_known();
        let (status_label, is_active_turn) = match status_known {
            Some(SessionStatus::SESSION_STATUS_RUNNING) => ("RUNNING", true),
            Some(SessionStatus::SESSION_STATUS_STARTING) => ("STARTING", true),
            Some(SessionStatus::SESSION_STATUS_WAITING_ASK) => ("WAITING ASK", false),
            Some(SessionStatus::SESSION_STATUS_IDLE) => ("IDLE", false),
            Some(SessionStatus::SESSION_STATUS_STOPPED) => ("STOPPED", false),
            Some(SessionStatus::SESSION_STATUS_FAILED) => ("FAILED", false),
            _ => ("READY", false),
        };
        let provider_id = if session.provider_id.is_empty() {
            "claude_code".to_owned()
        } else {
            session.provider_id.clone()
        };
        let title = if session.title.trim().is_empty() {
            format!("{provider_id} session")
        } else {
            session.title.clone()
        };
        Self {
            session_id: session.session_id.clone(),
            title,
            provider_id,
            model_id: session.model_id.clone(),
            branch: if session.git_branch.is_empty() {
                "main".to_owned()
            } else {
                session.git_branch.clone()
            },
            working_dir: session.working_dir.clone(),
            status_label: status_label.to_owned(),
            is_active_turn,
        }
    }
}

/// Projected timeline item rendered inside `TranscriptPanel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineRow {
    pub id: u64,
    pub session_id: String,
    pub kind: TimelineRowKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineRowKind {
    User {
        text: String,
    },
    Reasoning {
        toggle_key: String,
        preview: String,
        full_text: String,
        expanded: bool,
    },
    Assistant {
        markdown: String,
        streaming: bool,
    },
    ToolGroup {
        toggle_key: String,
        title: String,
        status: String,
        output_log: String,
        expanded: bool,
    },
    Plan {
        steps: Vec<(String, String)>,
    },
}

/// Projects `soramux_sdk::TranscriptState` into virtualizable `TimelineRow`s,
/// preserving non-diff tool stdout/stderr work logs.
pub fn project_transcript_rows(
    session_id: &str,
    state: &TranscriptState,
    expanded_keys: &BTreeSet<String>,
    in_flight_turn: bool,
) -> Vec<TimelineRow> {
    let entries = &state.entries;
    let last_ix = entries.len().saturating_sub(1);
    let mut rows = Vec::with_capacity(entries.len() + 1);

    for (ix, entry) in entries.iter().enumerate() {
        let row_id = (ix as u64) + 1;
        match entry {
            TranscriptEntry::Content { kind, blocks } => {
                let text = content_blocks_to_text(blocks);
                if text.trim().is_empty() {
                    continue;
                }
                match kind {
                    ContentKind::UserMessage => rows.push(TimelineRow {
                        id: row_id,
                        session_id: session_id.to_owned(),
                        kind: TimelineRowKind::User { text },
                    }),
                    ContentKind::AgentThought => {
                        let toggle_key = format!("thought-{session_id}-{row_id}");
                        let preview = text
                            .lines()
                            .next()
                            .unwrap_or("Reasoning trace")
                            .chars()
                            .take(96)
                            .collect::<String>();
                        let expanded = expanded_keys.contains(&toggle_key);
                        rows.push(TimelineRow {
                            id: row_id,
                            session_id: session_id.to_owned(),
                            kind: TimelineRowKind::Reasoning {
                                toggle_key,
                                preview,
                                full_text: text,
                                expanded,
                            },
                        });
                    }
                    ContentKind::AgentMessage => rows.push(TimelineRow {
                        id: row_id,
                        session_id: session_id.to_owned(),
                        kind: TimelineRowKind::Assistant {
                            markdown: text,
                            streaming: in_flight_turn && ix == last_ix,
                        },
                    }),
                }
            }
            TranscriptEntry::ToolCall { call: tc, .. } => {
                let toggle_key = format!("tool-{session_id}-{}", tc.tool_call_id);
                let mut log_buf = String::new();
                for item in &tc.content {
                    log_buf.push_str(&format!("{item:?}\n"));
                }
                if let Some(raw_out) = &tc.raw_output {
                    log_buf.push_str(&raw_out.to_string());
                }
                let expanded = expanded_keys.contains(&toggle_key);
                rows.push(TimelineRow {
                    id: row_id,
                    session_id: session_id.to_owned(),
                    kind: TimelineRowKind::ToolGroup {
                        toggle_key,
                        title: if tc.title.is_empty() {
                            tc.tool_call_id.to_string()
                        } else {
                            tc.title.clone()
                        },
                        status: format!("{:?}", tc.status),
                        output_log: log_buf.trim().to_owned(),
                        expanded,
                    },
                });
            }
            TranscriptEntry::Update(_) | TranscriptEntry::RawError { .. } => {}
        }
    }

    if let Some(agent_client_protocol::v1::schema::SessionUpdate::Plan(plan)) = &state.latest_plan {
        let steps: Vec<(String, String)> = plan
            .entries
            .iter()
            .map(|e| (e.content.clone(), format!("{:?}", e.status)))
            .collect();
        if !steps.is_empty() {
            rows.push(TimelineRow {
                id: (entries.len() as u64) + 1,
                session_id: session_id.to_owned(),
                kind: TimelineRowKind::Plan { steps },
            });
        }
    }

    rows
}

fn content_blocks_to_text(blocks: &[ContentBlock]) -> String {
    let mut out = String::new();
    for block in blocks {
        match block {
            ContentBlock::Text(t) => out.push_str(&t.text),
            other => out.push_str(&format!("{other:?}")),
        }
    }
    out
}

/// Pending `AskHuman` permission / question card item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingAskItem {
    pub ask_id: String,
    pub session_id: String,
    pub title: String,
    pub summary: String,
    pub allow_option_id: String,
    pub reject_option_id: String,
}

impl PendingAskItem {
    pub fn from_proto(ask: &AskRequest) -> Self {
        let mut allow_id = "allow_once".to_owned();
        let mut reject_id = "reject_once".to_owned();
        for opt in &ask.options {
            match opt.permission_kind.as_known() {
                Some(PermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ONCE) => {
                    allow_id.clone_from(&opt.option_id);
                }
                Some(
                    PermissionOptionKind::PERMISSION_OPTION_KIND_REJECT_ONCE
                    | PermissionOptionKind::PERMISSION_OPTION_KIND_REJECT_ALWAYS,
                ) => {
                    reject_id.clone_from(&opt.option_id);
                }
                _ => {}
            }
        }
        let kind_badge = match ask.kind.as_known() {
            Some(AskKind::ASK_KIND_PERMISSION) => "Permission Approval",
            Some(AskKind::ASK_KIND_SECRET) => "Secret Request",
            _ => "Agent Question",
        };
        Self {
            ask_id: ask.ask_id.clone(),
            session_id: ask.session_id.clone(),
            title: kind_badge.to_owned(),
            summary: ask.question.clone(),
            allow_option_id: allow_id,
            reject_option_id: reject_id,
        }
    }
}

/// Changed file entry in `ChangesPanel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitChangedFile {
    pub path: String,
    pub status_code: String,
    pub staged: bool,
    pub additions: u32,
    pub deletions: u32,
}

impl GitChangedFile {
    pub fn from_proto(fc: &GitFileChange) -> Self {
        Self {
            path: fc.path.clone(),
            status_code: if fc.status.trim().is_empty() {
                "M".to_owned()
            } else {
                fc.status.trim().to_owned()
            },
            staged: fc.staged,
            additions: fc.insertions,
            deletions: fc.deletions,
        }
    }
}

/// User preferences for `ChangesPanel`'s `gpui_kit::component::diff::Diff`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffPrefs {
    pub mode: DiffMode,
    pub scope: GitDiffScope,
    pub word_diff: bool,
    pub soft_wrap: bool,
    pub filter_path: Option<String>,
}

impl Default for DiffPrefs {
    fn default() -> Self {
        Self {
            mode: DiffMode::Split,
            scope: GitDiffScope::GIT_DIFF_SCOPE_ALL_UNCOMMITTED,
            word_diff: true,
            soft_wrap: false,
            filter_path: None,
        }
    }
}

/// Inline line-anchored diff review annotation rendered inside `Diff::annotations`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineReviewComment {
    pub id: SharedString,
    pub path: SharedString,
    pub side: DiffSide,
    pub line: usize,
    pub body: String,
}

/// Active SHA-256 CAS file buffer edited inside `EditorPanel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorBuffer {
    pub relative_path: String,
    pub language: SharedString,
    pub content: String,
    pub saved_sha256: String,
    pub dirty: bool,
    pub status_note: String,
    pub revision: u64,
}

impl Default for EditorBuffer {
    fn default() -> Self {
        Self {
            relative_path: String::new(),
            language: SharedString::from("rust"),
            content: String::new(),
            saved_sha256: String::new(),
            dirty: false,
            status_note: "Ready".to_owned(),
            revision: 0,
        }
    }
}

/// Maps a file path extension to a Tree-sitter highlight language name supported by `gpui-kit`.
pub fn language_for_path(path: &str) -> SharedString {
    let ext = path.rsplit('.').next().unwrap_or("");
    let lang = match ext {
        "rs" => "rust",
        "toml" => "toml",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" => "javascript",
        "json" => "json",
        "md" => "markdown",
        "proto" => "proto",
        "sh" | "bash" => "bash",
        "diff" | "patch" => "diff",
        _ => "rust",
    };
    SharedString::from(lang)
}

/// Computes lowercase hex SHA-256 for CAS `WriteFileRequest.expected_sha256`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Filters a multi-file unified diff down to only the `diff --git` section for `target_path`.
pub fn filter_patch_for_file(full_patch: &str, target_path: &str) -> String {
    let mut out = String::new();
    let mut keep = false;

    for line in full_patch.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let matches_file = rest
                .split_whitespace()
                .any(|tok| tok.trim_start_matches("a/").trim_start_matches("b/") == target_path);
            keep = matches_file;
        }
        if keep {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Extracts a standalone valid single-hunk unified diff patch (`diff --git` header +
/// `---`/`+++` lines + the `hunk_index`-th `@@ ... @@` block) for `StageGitChanges`
/// or `DiscardGitChanges` (`patch` field).
pub fn extract_hunk_patch(
    full_patch: &str,
    target_path: &str,
    hunk_index: usize,
) -> Option<String> {
    let file_patch = filter_patch_for_file(full_patch, target_path);
    if file_patch.trim().is_empty() {
        return None;
    }

    let mut header_lines = Vec::new();
    let mut hunks: Vec<Vec<&str>> = Vec::new();
    let mut current_hunk: Option<Vec<&str>> = None;

    for line in file_patch.lines() {
        if line.starts_with("@@ ") {
            if let Some(h) = current_hunk.take() {
                hunks.push(h);
            }
            current_hunk = Some(vec![line]);
        } else if let Some(h) = current_hunk.as_mut() {
            h.push(line);
        } else {
            header_lines.push(line);
        }
    }
    if let Some(h) = current_hunk.take() {
        hunks.push(h);
    }

    let selected = hunks.get(hunk_index)?;
    let mut result = String::new();
    for hline in header_lines {
        result.push_str(hline);
        result.push('\n');
    }
    for bline in selected {
        result.push_str(bline);
        result.push('\n');
    }
    Some(result)
}

/// Lists `(file_path, hunk_index, hunk_header)` tuples across a unified diff so the
/// review toolbar can offer deterministic 1-click per-hunk Stage / Discard buttons.
pub fn summarize_patch_hunks(patch: &str) -> Vec<(String, usize, String)> {
    let mut items = Vec::new();
    let mut current_path: Option<String> = None;
    let mut hunk_ix = 0usize;

    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let parsed = rest
                .split_whitespace()
                .nth(1)
                .map(|b| b.trim_start_matches("b/").to_owned());
            current_path = parsed;
            hunk_ix = 0;
        } else if line.starts_with("@@ ")
            && let Some(path) = &current_path
        {
            items.push((path.clone(), hunk_ix, line.to_owned()));
            hunk_ix += 1;
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multi_instance_panel_keys_and_formats_tab_titles() {
        assert_eq!(
            PanelKind::parse_panel_key("terminal:2"),
            (PanelKind::Terminal, Some(2))
        );
        assert_eq!(format_panel_tab_title("terminal:2", 3), "Terminal #2");
        assert_eq!(format_panel_tab_title("changes", 4), "Changes (4)");
        assert_eq!(format_panel_tab_title("transcript", 0), "Transcript");
    }

    #[test]
    fn extracts_individual_hunk_and_filters_single_file_patch() {
        let sample = "\
diff --git a/crates/soramux-daemon/src/actors/session.rs b/crates/soramux-daemon/src/actors/session.rs
index 1111111..2222222 100644
--- a/crates/soramux-daemon/src/actors/session.rs
+++ b/crates/soramux-daemon/src/actors/session.rs
@@ -10,3 +10,4 @@ fn first() {
     let a = 1;
+    let b = 2;
 }
@@ -40,3 +41,3 @@ fn second() {
-    let old = true;
+    let old = false;
 }
diff --git a/Cargo.toml b/Cargo.toml
index 3333333..4444444 100644
--- a/Cargo.toml
+++ b/Cargo.toml
@@ -1,2 +1,2 @@
-version = \"0.1.0\"
+version = \"0.2.0\"
";
        let hunks = summarize_patch_hunks(sample);
        assert_eq!(hunks.len(), 3);

        let hunk1 = extract_hunk_patch(sample, "crates/soramux-daemon/src/actors/session.rs", 1)
            .expect("second hunk exists");
        assert!(hunk1.contains("diff --git a/crates/soramux-daemon/src/actors/session.rs"));
        assert!(hunk1.contains("@@ -40,3 +41,3 @@"));
        assert!(!hunk1.contains("let b = 2;"));
        assert!(!hunk1.contains("Cargo.toml"));
    }
}
