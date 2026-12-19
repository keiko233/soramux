//! Offline interactive showcase fixtures so `soramux-gpui-client` boots into a rich,
//! inspectable multi-agent workspace even when `soramuxd` is not running locally.

use crate::model::{GitChangedFile, PendingAskItem, SessionSummary, TimelineRow, TimelineRowKind};

pub const DEMO_TERMINAL_BANNER: &str = concat!(
    "\x1b[1;36msoramux-gpui-client\x1b[0m · \x1b[32mGPUI Kit 1.0 GPU PTY\x1b[0m (vt100 + /ws/pty)\r\n",
    "Zero-port UDS endpoint: \x1b[33m$XDG_RUNTIME_DIR/soramux.sock\x1b[0m (Showcase shell active)\r\n",
    "Type \x1b[1;32mhelp\x1b[0m, \x1b[1;32mstatus\x1b[0m, \x1b[1;32mwindows\x1b[0m, \x1b[1;32mgit diff\x1b[0m, or \x1b[1;32mclear\x1b[0m and press Enter.\r\n",
    "\x1b[1;34msoramux@worktree\x1b[0m:\x1b[1;35m~/soramux\x1b[0m$ "
);

pub fn demo_sessions() -> Vec<SessionSummary> {
    vec![
        SessionSummary {
            session_id: "sess-auto-guard".to_owned(),
            title: "Harden RUNTIME_MODE_AUTO containment & symlink checks".to_owned(),
            provider_id: "claude_code".to_owned(),
            model_id: "claude-opus-4-6".to_owned(),
            branch: "fix/auto-containment-guard".to_owned(),
            working_dir: "/workspace/soramux/.worktrees/auto-guard".to_owned(),
            status_label: "WAITING ASK".to_owned(),
            is_active_turn: false,
        },
        SessionSummary {
            session_id: "sess-gpui-dock".to_owned(),
            title: "Wire GPUI Kit 1.0 DockSkin tear-off & custom TitleBar".to_owned(),
            provider_id: "codex".to_owned(),
            model_id: "gpt-5.3-codex".to_owned(),
            branch: "feat/gpui-client".to_owned(),
            working_dir: "/workspace/soramux/.worktrees/gpui-client".to_owned(),
            status_label: "IDLE".to_owned(),
            is_active_turn: false,
        },
        SessionSummary {
            session_id: "sess-race-review".to_owned(),
            title: "RaceMode contender #2 · Direct CLI stream-json bridge".to_owned(),
            provider_id: "gemini_cli".to_owned(),
            model_id: "gemini-3.1-pro".to_owned(),
            branch: "race/direct-cli-b".to_owned(),
            working_dir: "/workspace/soramux/.worktrees/race-b".to_owned(),
            status_label: "RUNNING".to_owned(),
            is_active_turn: true,
        },
    ]
}

pub fn demo_pending_asks() -> Vec<PendingAskItem> {
    vec![PendingAskItem {
        ask_id: "ask-podman-test-01".to_owned(),
        session_id: "sess-auto-guard".to_owned(),
        title: "Permission Approval · cargo test -p soramux-daemon".to_owned(),
        summary: "Execute containment regression suite inside worktree sandbox `/workspace/soramux/.worktrees/auto-guard`?".to_owned(),
        allow_option_id: "allow_once".to_owned(),
        reject_option_id: "reject_once".to_owned(),
    }]
}

pub fn demo_timeline_rows(session_id: &str) -> Vec<TimelineRow> {
    vec![
        TimelineRow {
            id: 1,
            session_id: session_id.to_owned(),
            kind: TimelineRowKind::User {
                text: "Audit `RUNTIME_MODE_AUTO` in `actors/session.rs` and fix the empty-path shell bypass + `allow_always` escalation.".to_owned(),
            },
        },
        TimelineRow {
            id: 2,
            session_id: session_id.to_owned(),
            kind: TimelineRowKind::Reasoning {
                toggle_key: format!("thought-{session_id}-2"),
                preview: "Checking `extract_candidate_paths` and canonical containment in `actors/session.rs`…".to_owned(),
                full_text: "1. `extract_candidate_paths` returns an empty `Vec` for `execute` tool calls without structured `path` fields, causing `[].into_iter().all(...)` to evaluate to `true`.\n2. `permission_path_inside` only normalizes `.` and `..` lexically without resolving symlinks.\n3. `auto_approve_choice` prefers `PERMISSION_OPTION_KIND_ALLOW_ALWAYS` instead of `ALLOW_ONCE`.".to_owned(),
                expanded: false,
            },
        },
        TimelineRow {
            id: 3,
            session_id: session_id.to_owned(),
            kind: TimelineRowKind::ToolGroup {
                toggle_key: format!("tool-{session_id}-rg-session"),
                title: "rg -n \"auto_approve_choice|permission_path_inside\" crates/soramux-daemon".to_owned(),
                status: "Completed".to_owned(),
                output_log: "crates/soramux-daemon/src/actors/session.rs:634: fn permission_path_inside(root: &Path, candidate: &Path) -> bool\ncrates/soramux-daemon/src/actors/session.rs:689: fn auto_approve_choice(options: &[PermissionOption]) -> Option<String>".to_owned(),
                expanded: false,
            },
        },
        TimelineRow {
            id: 4,
            session_id: session_id.to_owned(),
            kind: TimelineRowKind::Assistant {
                markdown: "### Security Audit & Patch Ready\n\nI isolated and fixed all three `RUNTIME_MODE_AUTO` containment flaws in `crates/soramux-daemon/src/actors/session.rs`:\n\n- **Fail-closed on unstructured shell invocations**: require `!paths.is_empty()` and reject `ToolKind::Execute` from silent auto-approval.\n- **Canonical symlink resolution**: resolve the deepest existing ancestor via `std::fs::canonicalize` before checking `starts_with(&canonical_root)`.\n- **Least-privilege grant**: select `PERMISSION_OPTION_KIND_ALLOW_ONCE` exclusively.\n\n```rust\npub fn can_auto_approve_in_worktree(kind: ToolKind, root: &Path, paths: &[PathBuf]) -> bool {\n    if matches!(kind, ToolKind::Execute) || paths.is_empty() {\n        return false;\n    }\n    paths.iter().all(|candidate| canonical_path_inside(root, candidate))\n}\n```\n\nReview the split diff in **Changes** (or drag the tab outside the window to inspect it side-by-side on a second monitor).".to_owned(),
                streaming: false,
            },
        },
    ]
}

pub fn demo_git_files() -> Vec<GitChangedFile> {
    vec![
        GitChangedFile {
            path: "crates/soramux-daemon/src/actors/session.rs".to_owned(),
            status_code: "M".to_owned(),
            staged: false,
            additions: 22,
            deletions: 7,
        },
        GitChangedFile {
            path: "apps/gpui-client/src/wm.rs".to_owned(),
            status_code: "A".to_owned(),
            staged: true,
            additions: 18,
            deletions: 0,
        },
    ]
}

pub fn demo_git_patch() -> String {
    "\
diff --git a/crates/soramux-daemon/src/actors/session.rs b/crates/soramux-daemon/src/actors/session.rs
index 7a4c210..e19d4b8 100644
--- a/crates/soramux-daemon/src/actors/session.rs
+++ b/crates/soramux-daemon/src/actors/session.rs
@@ -628,11 +628,24 @@ fn evaluate_auto_permission(
     worktree_root: &Path,
     candidate_paths: &[PathBuf],
 ) -> bool {
-    candidate_paths
-        .iter()
-        .all(|p| permission_path_inside(worktree_root, p))
+    if is_shell_execution || candidate_paths.is_empty() {
+        return false;
+    }
+    let Ok(canon_root) = std::fs::canonicalize(worktree_root) else {
+        return false;
+    };
+    candidate_paths
+        .iter()
+        .all(|p| canonical_path_inside(&canon_root, p))
 }
 
@@ -688,8 +701,10 @@ fn auto_approve_choice(options: &[PermissionOption]) -> Option<String> {
     options
         .iter()
-        .find(|opt| {
-            matches!(
-                opt.kind.as_known(),
-                Some(PermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ALWAYS)
-                    | Some(PermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ONCE)
-            )
-        })
+        .find(|opt| {
+            matches!(
+                opt.kind.as_known(),
+                Some(PermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ONCE)
+            )
+        })
         .map(|opt| opt.option_id.clone())
 }
diff --git a/apps/gpui-client/src/wm.rs b/apps/gpui-client/src/wm.rs
new file mode 100644
index 0000000..9c82f14
--- /dev/null
+++ b/apps/gpui-client/src/wm.rs
@@ -0,0 +1,8 @@
+pub fn should_tear_off_drag(viewport_contains_cursor: bool, panel_count: usize) -> bool {
+    !viewport_contains_cursor && panel_count > 1
+}
+
+pub fn should_auto_redock_on_close(is_popout: bool, main_is_open: bool) -> bool {
+    is_popout && main_is_open
+}
"
    .to_owned()
}

pub fn demo_workspace_files() -> Vec<(String, String)> {
    vec![
        (
            "crates/soramux-daemon/src/actors/session.rs".to_owned(),
            "use std::path::{Path, PathBuf};\n\n/// Fail-closed containment check for `RUNTIME_MODE_AUTO`.\npub fn evaluate_auto_permission(\n    is_shell_execution: bool,\n    worktree_root: &Path,\n    candidate_paths: &[PathBuf],\n) -> bool {\n    if is_shell_execution || candidate_paths.is_empty() {\n        return false;\n    }\n    let Ok(canon_root) = std::fs::canonicalize(worktree_root) else {\n        return false;\n    };\n    candidate_paths\n        .iter()\n        .all(|p| p.starts_with(&canon_root))\n}\n"
                .to_owned(),
        ),
        (
            "apps/gpui-client/src/wm.rs".to_owned(),
            "//! Multi-window GPUI Kit 1.0 DockArea coordinator.\n\npub fn should_tear_off_drag(viewport_contains_cursor: bool, panel_count: usize) -> bool {\n    !viewport_contains_cursor && panel_count > 1\n}\n\npub fn should_auto_redock_on_close(is_popout: bool, main_is_open: bool) -> bool {\n    is_popout && main_is_open\n}\n"
                .to_owned(),
        ),
        (
            "soramux.toml".to_owned(),
            "[workspace]\nname = \"soramux\"\ndefault_provider = \"claude_code\"\n\n[hooks]\nsetup = [\"cargo fetch\"]\n"
                .to_owned(),
        ),
    ]
}

pub const DEMO_120HZ_CHUNKS: &[&str] = &[
    "### GPUI Kit 1.0 · 120Hz Streaming Benchmark\n\n",
    "Streaming token deltas directly into retained `TextViewState::push_str(delta, cx)` with `stream_fade(true)`:\n\n",
    "1. **Animated `DockSkin` Chrome**: floating `DragPanelPreview` + spring-animated split/tab `DropIndicator`.\n",
    "2. **Out-of-Window Tear-Off**: drag any tab past the OS window edge and release to spawn `popout-N` with zero state loss.\n",
    "3. **Tree-sitter Rope `Editor` & Split `Diff`**: 200K-line virtualized editing + per-hunk Git staging.\n\n",
    "```rust\nlet (dock_area, skin) = DockSkin::dock_area(\"soramux-main\", Some(1), window, cx);\nlet view = TextView::new(&markdown_state).stream_fade(true).selectable(true);\n```\n",
];
