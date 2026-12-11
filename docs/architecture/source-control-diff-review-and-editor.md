# Native Source Control Write Loop, Multi-Scope Diff Review & Lightweight File Editing

> Status: Proposed (ADR 0016) · Canonical source: `docs/SPEC.md` §1.3, §3, §5, §6 · Related: [ADR 0004](../adr/0004-worktree-dotdir-standard.md), [ADR 0006](../adr/0006-acp-native-agent-integration.md), [ADR 0008](../adr/0008-model-effort-selection-and-host-browsing.md), [ADR 0014](../adr/0014-flexible-multi-window-dock-architecture.md)

This specification upgrades `soramux`'s session inspector from a read-only observer into a complete, deterministic human review and delivery surface—matching **T3 Code**'s 1-click Git/PR pipeline and **Orca**'s inline "Annotate AI Diffs" loop—without turning `soramux` into a bloated full-LSP IDE.

---

## 1. Problem Statement & Current Codebase Gaps

1. **Prompt-proxied commits (`packages/web-ui/src/features/inspector/changes-panel.tsx:233`):**
   - Today, clicking **Commit** in `ChangesPanel` calls `buildCommitPrompt(commitMessage)` via `session-prompt-bridge.ts`, sending a natural-language prompt to the coding agent instead of executing `git commit` directly.
   - **Impact:** Wastes an expensive coding-agent turn and 5-hour subscription quota; fails completely when the session is `STOPPED`, `COMPLETED`, or `RATE_LIMITED`; and provides zero deterministic file/hunk staging, unstaging, discard, push, or PR creation controls.
2. **Single-scope, unhighlighted unified diff (`diff-view.tsx`, 38 LOC):**
   - `WorkspaceService.GetGitDiff` supports only `staged: bool` against `HEAD`/index, and `DiffView` renders plain monospace lines without syntax highlighting, side-by-side (`Split`) mode, word-level intraline diffs, "Viewed" file tracking, global diff search, or branch/PR/turn diff scopes.
3. **No structured inline diff feedback ("Annotate AI Diffs"):**
   - Reviewers cannot attach comments to specific changed lines (`path:startLine-endLine`) and batch-send them to the agent as structured revision instructions.
4. **Read-only file explorer & lightweight transcript/terminal gaps:**
   - `WorkspaceService.ReadFile` has no companion operator `WriteFile` RPC for quick 2-line human fixes before committing.
   - `acp-transcript-panel.tsx` uses a custom minimal `MarkdownishText` parser lacking GFM tables, Shiki syntax highlighting, Mermaid diagrams, and "Cite selection in composer".
   - `pty-terminal-panel.tsx` mounts `@xterm/xterm` with only `@xterm/addon-fit` (no WebGL renderer, search bar, or clickable file/URL links).

---

## 2. Design Principles & Non-Negotiables

1. **Operator-only deterministic mutations:** All new Git write RPCs (`StagePaths`, `UnstagePaths`, `DiscardPaths`, `GitCommit`, `GitPush`, `CreatePullRequest`) and `WriteFile` are **strictly operator-only**. Scoped `SORAMUX_SESSION_TOKEN` agent callers receive `Code::PermissionDenied`—agents continue to mutate files exclusively through their sandboxed ACP `fs/*` / `terminal/*` channels or container shell.
2. **Per-worktree serialization & index safety:** Mutating Git operations execute through `WorktreeManagerActor` (keyed by canonical `working_dir` mutex) with `GIT_TERMINAL_PROMPT=0` and `LC_ALL=C`, never racing against concurrent checkpoint captures (ADR 0017) and emitting `DaemonEvent.workspace_invalidated` (`GIT_STATUS`, `FILES`, `PR_STATUS`) on completion.
3. **Confinement & optimistic concurrency on `WriteFile`:** `WriteFile` reuses `soramux_runtime::fs_sandbox` canonicalization to reject `..`, symlink escapes outside `Session.working_dir`, and paths inside `.git/` or `.worktree/`. It requires `expected_sha256` (when editing an existing file) and returns `Code::Aborted` on hash mismatch so an operator never silently overwrites an in-flight agent edit.
4. **Community-first frontend libraries (`AGENTS.md` Hard Rule #1):**
   - Syntax highlighting & diff rendering: `shiki` (fine-grained lazy grammar loading, Web Worker / memoized highlighter) + `@git-diff-view/react` (or `diff` + virtualized split/unified rows themed via `@soramux/tokens`).
   - Lightweight file editing: `@codemirror/view` + `@codemirror/state` (CodeMirror 6, lazy-loaded chunk only when the user clicks **Edit** in `files`, ~60 KiB gzipped vs Monaco's ~2.5 MiB).
   - Transcript Markdown: `react-markdown` + `remark-gfm` + `shiki` code blocks + lazy `mermaid` chunk.
   - Terminal acceleration: `@xterm/addon-webgl` (with automatic Canvas/DOM fallback on WebGL context loss), `@xterm/addon-search`, and `@xterm/addon-web-links`.

---

## 3. Additive Protobuf Contract (`proto/soramux/v1/workspace.proto`)

All existing fields and RPCs remain untouched (`buf breaking` clean). Add the following enums, fields, and RPCs to `workspace.proto`:

```protobuf
service WorkspaceService {
  // ... existing RPCs ...

  // Operator-only file editing & viewed-file tracking (ADR 0016).
  rpc WriteFile(WriteFileRequest) returns (WriteFileResponse);
  rpc SetFileViewed(SetFileViewedRequest) returns (SetFileViewedResponse);
  rpc ListViewedFiles(ListViewedFilesRequest) returns (ListViewedFilesResponse);

  // Operator-only deterministic Git & Pull Request write loop (ADR 0016).
  rpc StageGitChanges(StageGitChangesRequest) returns (GetGitStatusResponse);
  rpc UnstageGitChanges(UnstageGitChangesRequest) returns (GetGitStatusResponse);
  rpc DiscardGitChanges(DiscardGitChangesRequest) returns (GetGitStatusResponse);
  rpc GitCommit(GitCommitRequest) returns (GitCommitResponse);
  rpc GitPush(GitPushRequest) returns (GitPushResponse);
  rpc CreatePullRequest(CreatePullRequestRequest) returns (GetPrStatusResponse);
}

enum GitDiffScope {
  GIT_DIFF_SCOPE_UNSPECIFIED = 0; // Backward-compatible: uses `staged` bool (working tree vs index, or index vs HEAD)
  GIT_DIFF_SCOPE_UNSTAGED = 1; // Working tree vs index (including untracked text files when include_untracked = true)
  GIT_DIFF_SCOPE_STAGED = 2; // Index vs HEAD (or empty tree on unborn branch)
  GIT_DIFF_SCOPE_ALL_UNCOMMITTED = 3; // Working tree + index vs HEAD
  GIT_DIFF_SCOPE_BRANCH_BASE = 4; // Merge-base(HEAD, base_branch) .. working tree
  GIT_DIFF_SCOPE_COMMIT_RANGE = 5; // Explicit `base_rev` .. `head_rev` (used by Turn Checkpoints & PR diffs)
}

// Additive fields on existing GetGitDiffRequest (fields 1..2 already exist):
message GetGitDiffRequest {
  string session_id = 1;
  bool staged = 2;
  GitDiffScope scope = 3;
  string base_rev = 4; // Tree/commit OID or ref when scope == COMMIT_RANGE or BRANCH_BASE override
  string head_rev = 5; // Empty = working tree; tree/commit OID when comparing two snapshots
  repeated string paths = 6; // Optional repo-relative path filter
  uint32 context_lines = 7; // 0 = default (3); capped at 50
  bool include_untracked = 8; // Synthesize unified diff hunks for untracked UTF-8 files (capped at 256 KiB/file)
}

// Additive field on existing ReadFileResponse (fields 1..3 already exist):
message ReadFileResponse {
  bytes content = 1;
  bool truncated = 2;
  bool is_binary = 3;
  string sha256 = 4; // Hex SHA-256 of full on-disk file when !truncated && !is_binary
}

message WriteFileRequest {
  string session_id = 1;
  string relative_path = 2;
  bytes content = 3; // Capped at 4 MiB
  string expected_sha256 = 4; // Required unless create_only = true; mismatch -> ABORTED
  bool create_only = 5; // Fail with ALREADY_EXISTS if file exists
}

message WriteFileResponse {
  string sha256 = 1;
  uint64 size_bytes = 2;
  int64 modified_unix_ms = 3;
}

message StageGitChangesRequest {
  string session_id = 1;
  repeated string paths = 2; // Repo-relative paths; mutually exclusive with unified_patch
  bool stage_all = 3; // `git add -A`
  string unified_patch = 4; // Optional hunk-level patch applied via `git apply --cached --unidiff-zero`
}

message UnstageGitChangesRequest {
  string session_id = 1;
  repeated string paths = 2;
  bool unstage_all = 3;
  string unified_patch = 4; // Optional reverse hunk patch via `git apply --cached --reverse`
}

message DiscardGitChangesRequest {
  string session_id = 1;
  repeated string paths = 2; // Tracked -> `git checkout --`, untracked -> confined unlink
  string unified_patch = 3; // Optional hunk discard via `git apply --reverse`
  bool confirm_destructive = 4; // Must be true; false rejected with INVALID_ARGUMENT
}

message GitCommitRequest {
  string session_id = 1;
  string message = 2; // Non-empty commit message (or empty when generate_message = true, ADR 0017)
  bool stage_all_if_nothing_staged = 3; // Convenience toggle matching T3 Code 1-click commit
  bool amend = 4; // Allowed only when HEAD is ahead of upstream (`ahead > 0`)
  bool signoff = 5;
}

message GitCommitResponse {
  string commit_sha = 1;
  string branch = 2;
  string summary = 3;
  GetGitStatusResponse status = 4;
}

message GitPushRequest {
  string session_id = 1;
  string remote = 2; // Empty = "origin"
  bool set_upstream = 3; // Default true on first push (`git push -u`)
  bool force_with_lease = 4; // Never raw `--force`
}

message GitPushResponse {
  string remote = 1;
  string branch = 2;
  string upstream_ref = 3;
}

message CreatePullRequestRequest {
  string session_id = 1;
  string title = 2;
  string body = 3;
  string base_branch = 4; // Empty = repo default branch
  bool draft = 5;
  bool push_first = 6; // Automatically push current branch with `-u` before creating PR
}

message ViewedFileRecord {
  string path = 1;
  string content_hash = 2; // Git index/worktree blob hash; auto-unviews when file changes again
  int64 viewed_unix_ms = 3;
}

message SetFileViewedRequest {
  string session_id = 1;
  string path = 2;
  string content_hash = 3;
  bool viewed = 4;
}

message SetFileViewedResponse {
  ViewedFileRecord record = 1;
}

message ListViewedFilesRequest {
  string session_id = 1;
}

message ListViewedFilesResponse {
  repeated ViewedFileRecord files = 1;
}
```

---

## 4. Backend Architecture (`soramux-core`, `soramux-storage`, `soramux-runtime`, `soramux-daemon`)

### 4.1 Storage Migration (`0011_diff_review_viewed_files.sql`)

```sql
CREATE TABLE IF NOT EXISTS session_viewed_files (
    session_id      TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    path            TEXT NOT NULL,
    content_hash    TEXT NOT NULL,
    viewed_unix_ms  INTEGER NOT NULL,
    PRIMARY KEY (session_id, path)
);
```

- When `GetGitStatus` or `GetGitDiff` returns a file whose current blob SHA (`git hash-object` / `git status --porcelain=v2` SHA) differs from `session_viewed_files.content_hash`, the UI automatically renders the badge as **"Modified since viewed"** so subsequent agent turns cannot sneak unreviewed changes past a checked file.

### 4.2 Git Write & Forge Provider Adapter (`crates/soramux-runtime/src/git_ops.rs`)

1. **Path & Patch Validation:**
   - Every `paths` entry is validated as a normalized repository-relative path (no leading `-` option injection—always pass `--` separator to `git`; no `..`; no `.git/`).
   - Hunk staging/unstaging pipes `unified_patch` to `git -C <working_dir> apply --cached --unidiff-zero -` over `Stdio::piped()` with a 15 s timeout and 4 MiB patch cap.
2. **Container & Host Consistency:**
   - Because `.worktree/<slug>` resides on the host filesystem even for `OciDriver` / `AppleContainerDriver` / `WslDriver` mounts (`SPEC.md` §3.1), daemon-side `git -C <working_dir>` operates directly on the shared worktree while honoring the operator's host SSH agent / Git credential helper (`SSH_AUTH_SOCK`, `gh` / `glab` CLI credentials)—solving the classic container pain point where an isolated container lacks push SSH keys!
3. **Multi-Forge PR Support (`crates/soramux-runtime/src/forge.rs`):**
   - Inspect `git remote get-url origin` to detect forge kind:
     - **GitHub / GitHub Enterprise**: `gh pr view` / `gh pr create --json number,title,url,state`.
     - **GitLab**: `glab mr view` / `glab mr create` when `glab` is detected on daemon `PATH`.
     - **Generic Git**: return clean `FAILED_PRECONDITION` with a pre-filled compare URL hint (`https://<host>/<org>/<repo>/compare/<branch>?expand=1`) so the Web UI can still offer a 1-click **"Open PR in Browser"** fallback.

### 4.3 Post-Merge Worktree Lifecycle

- When `GetPrStatus` transitions to `state == "MERGED"` and the session is `IDLE` or `STOPPED` with `!is_dirty`, the `ChangesPanel` banner offers a 1-click **"Archive Session & Clean Worktree"** action (`StopSession{cleanup_worktree: true}` + `ArchiveSession{archived: true}`).

---

## 5. Web UI Architecture (`packages/web-ui`)

### 5.1 Upgraded `ChangesPanel` & Multi-Scope `DiffView` (`src/features/inspector/`)

- `diff-scope-toolbar.tsx`: Compact selector switching between **All Uncommitted** (`ALL_UNCOMMITTED`, default), **Unstaged**, **Staged**, **Branch vs Base** (`origin/main`), plus a **Unified / Split** toggle, **Search in Diff** (`Cmd+F` inside panel), and **Viewed (`3/8`)** progress indicator.
- `hunk-stage-controls.tsx`: Hover actions on each file header and diff hunk: `Stage File` / `Stage Hunk`, `Unstage`, `Discard` (with confirmation popover), and `Comment (+)`.
- `git-commit-box.tsx`:
  - Replaces `buildCommitPrompt` with direct `useGitCommit()`, `useGitPush()`, and `useCreatePullRequest()` mutations in `src/api/workspace.ts`.
  - Retains a secondary **"Ask Agent to Fix / Commit"** action menu item for cases where pre-commit hooks fail and the user explicitly wants the agent to fix lint/test errors!

### 5.2 Inline Diff Annotations ("Annotate AI Diffs" → Structured Prompt Turn)

- `diff-review-draft.ts` (`src/features/inspector/`):
  - Clicking `+` or dragging across line numbers `L42–L49` opens an inline comment box anchored below the line range.
  - Comments accumulate in a session-scoped **Pending Review Tray** (`3 review comments ready` badge at the bottom of `ChangesPanel`).
  - Clicking **Send Review to Agent** serializes all draft comments into a deterministic, token-efficient ACP prompt payload via `SendPrompt` (`text` summary + `resource_paths` for each referenced file + structured `<diff_review_comment file="..." side="NEW" lines="42-49">` fenced diff hunk context) and clears the tray on RPC success.

### 5.3 Lightweight CodeMirror 6 Editor & Rich Transcript / WebGL Terminal

- `file-editor-view.tsx` (`src/features/inspector/`):
  - `WorktreeFileTree` opens read-only highlighted preview by default; clicking **Edit** (`Cmd+E`) dynamically imports CodeMirror 6, tracks dirty state, saves via `WriteFile` (`Cmd+S`), and handles `Code::Aborted` conflict banners cleanly (`"File was modified on disk by agent — Reload or Overwrite"`).
- `markdown-renderer.tsx` (`src/features/transcript/`):
  - Replaces `MarkdownishText` with full GFM (tables with "Copy as Markdown / TSV", task lists, Shiki syntax-highlighted code blocks with copy button, and lazy-rendered Mermaid diagrams).
  - Selecting text inside any assistant reply or `PlanItem` displays a floating **"Cite in composer"** pill that inserts a quoted block reference into `PromptEditor`.
- `pty-terminal-panel.tsx` (`src/features/terminal/`):
  - Loads `@xterm/addon-webgl`, `@xterm/addon-search` (`Cmd+F` overlay), and `@xterm/addon-web-links`.

---

## 6. Verification Gates

1. `pnpm proto:lint && pnpm proto:gen && pnpm proto:breaking` pass with zero breaking changes.
2. `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo xtask ledger`:
   - Negative auth test: scoped `SORAMUX_SESSION_TOKEN` calling `GitCommit`, `StageGitChanges`, `DiscardGitChanges`, or `WriteFile` returns `PermissionDenied`.
   - Confinement & concurrency test: `WriteFile` rejects symlink escapes and returns `Aborted` when `expected_sha256` does not match on-disk content.
   - Hunk staging E2E test: stage 1 of 2 hunks in a modified file, commit via `GitCommit`, verify unstaged hunk remains intact in working tree and `WorkspaceInvalidated` fires.
3. Frontend Vitest tests (`packages/web-ui`):
   - Multi-hunk diff annotation serialization produces exact file/line references and clears draft state only after `SendPrompt` resolves.
   - Viewed-file indicator resets automatically when `contentHash` changes on a subsequent `GetGitStatus`.
