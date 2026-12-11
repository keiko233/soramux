# Turn Checkpoints, Server-Side Prompt Queue, Session Branching & Ephemeral Secrets

> Status: Proposed (ADR 0017) · Canonical source: `docs/SPEC.md` §2.1, §2.2, §2.5, §5, §6 · Related: [ADR 0003](../adr/0003-sqlite-redb-hybrid.md), [ADR 0006](../adr/0006-acp-native-agent-integration.md), [ADR 0011](../adr/0011-t3code-ux-quota-and-orchestration.md), [ADR 0016](./source-control-diff-review-and-editor.md)

This specification brings **T3 Code**-class conversational resilience and context engineering to `soramux`: hidden per-turn Git checkpoints with 1-click rewind (**"Edit from here"**), persistent server-side follow-up queueing and mid-turn steering, cross-provider session forking/handoff, non-cluttering `/side` chats, auxiliary fast text generation, and zero-transcript secret injection (`request_secret` / `op://`).

---

## 1. Problem Statement & Current Gaps

1. **No safety net on multi-turn edits:** If an agent drifts on Turn 6 and corrupts multiple files across a worktree, `soramux` offers no per-turn snapshot to inspect Turn 6's isolated diff or rewind both the filesystem and agent session back to Turn 4.
2. **Blocking single-flight prompt UX:** While a session is `SESSION_STATUS_RUNNING`, the operator can only wait or click `CancelPrompt`. There is no persistent server-side prompt queue (to line up follow-up instructions that survive browser/daemon restarts), no mid-turn steer primitive, and no `/goal` bounded autonomous verification loop.
3. **Rigid single-provider linear history:** `SwitchSessionAccount` switches profiles within the same provider family, and `DelegateTask` spawns child workers, but an operator cannot **fork** a session at Turn $k$ or **hand off** an active thread from Claude Code to Codex mid-investigation with portable context transfer, nor open an ephemeral `/side` Q&A drawer without polluting the main agent's context window.
4. **Wasted coding-agent turns on metadata & transcript secret exposure:** Session titles default to static strings unless manually renamed (`RenameSession`), and agent requests for temporary API keys/passwords go through generic `ASK_KIND_ELICITATION` persisted in SQLite `asks` instead of an ephemeral, non-logged secret vault.

---

## 2. Zero-Pollution Git Turn Checkpoints & Rewind Engine

### 2.1 How Checkpoints Are Captured Without Touching `HEAD` or User Index

Every git-backed session (`Project.is_git_repo == true`) captures two lightweight Git tree objects per prompt turn (`pre_turn` before `session/prompt` dispatches, and `post_turn` when `PromptTurnEnded` arrives) inside `soramux-runtime::checkpoint`:

1. Copy `<git_dir>/index` to a temporary file `<git_dir>/soramux-ckpt-<uuid>.idx` (fast ~50–500 KiB copy; user's real Git index is **never** mutated).
2. Run with `GIT_INDEX_FILE=<temp_idx>`:
   - `git add -A -- .` (honoring `.gitignore` and `.git/info/exclude`, capped by a `32 MiB` single-blob guard so accidental huge binaries aren't packed into `.git/objects`).
   - `git write-tree` → yields deterministic 40-char/64-char `tree_oid`.
   - `git commit-tree <tree_oid> [-p <prev_checkpoint_commit_oid>] -m "soramux checkpoint turn <N>"` → yields `commit_oid`.
   - `git update-ref refs/soramux/checkpoints/<session_id>/turn-<N>-<pre|post> <commit_oid>` so `git gc` never prunes active session checkpoints while keeping `git branch`, `git log`, and `git status` 100% clean!
3. Delete `<temp_idx>`. Total latency on a 50k-file monorepo with warm FS cache: **15–45 ms**.
4. When `DeleteSession` runs, `git for-each-ref refs/soramux/checkpoints/<session_id>/` deletes all session refs so normal `git gc` reclaims unreachable blobs.

### 2.2 Rewind Semantics (`RewindSession` / "Edit from here")

When the operator selects **"Rewind / Edit from here"** on Turn $k$ (`checkpoint_id` = Turn $k$'s `pre_turn` checkpoint):

1. **Cancel & Quiesce:** If `Session.status == RUNNING` or `WAITING_ASK`, `SessionActor` cancels the active turn and resolves pending asks as `cancelled = true`.
2. **Automatic Safety Backup:** Capture an immediate `pre_rewind` checkpoint ref (`refs/soramux/checkpoints/<session_id>/backup-<unix_ms>`) so even an accidental rewind is 100% undoable!
3. **Filesystem Restoration (Optional `restore_files = true`, default `true`):**
   - Materialize `target.tree_oid` into `Session.working_dir` via `git read-tree --reset -u <tree_oid>` (using a temporary index synced back cleanly, removing untracked files created after `target.tree_oid` that were tracked in later `post_turn` trees while preserving pre-existing ignored build caches like `target/` and `node_modules/`).
4. **ACP Session Rewind / Replay:**
   - Mark SQLite transcript `acp_updates` with `index > target.transcript_index` as `superseded = 1`.
   - **Path A (ACP Native Rewind / Reload):** If the ACP agent advertises `loadSession` or native checkpoint truncation, restart/reload the ACP session at the truncated history.
   - **Path B (Fresh ACP Session + Compact Context Replay):** Otherwise, `AcpClientActor` opens a fresh `session/new` on the same running adapter process and prepends a deterministic `<conversation_history_up_to_turn_k>` digest on the user's edited prompt—identical to T3 Code's universal `Fresh-session replay` fallback.

---

## 3. Server-Side `PromptQueue`, Mid-Turn Steering & `/goal` Loops

### 3.1 Queue vs. Steer State Machine in `SessionActor`

Instead of rejecting or colliding when a turn is already active, `SessionService` introduces explicit follow-up queueing:

- **`PROMPT_DISPATCH_MODE_QUEUE` (Server-side persistent queue):**
  - Persisted in SQLite `session_queued_prompts` (`queue_id`, `session_id`, `position`, `text`, `attachment_ids_json`, `resource_paths_json`, `created_unix_ms`).
  - Survives browser closes and `soramuxd` restarts.
  - As soon as `PromptTurnEnded` arrives with `END_TURN` (and no pending `AskRequest` or rate-limit pause exists), `SessionActor` pops the head item and dispatches `session/prompt` automatically, emitting `DaemonEvent.prompt_queue_updated` (`tag = 26`).
  - Operators can edit (`UpdateQueuedPrompt`), reorder, delete (`DeleteQueuedPrompt`), or promote the oldest queued item to an immediate **Steer** (`FlushQueuedPrompt{steer_now: true}`) from any connected client.
- **`PROMPT_DISPATCH_MODE_STEER` (Immediate mid-turn steering):**
  - If the underlying ACP adapter supports mid-turn user message injection, delivers immediately; otherwise issues `session/cancel`, waits for clean turn settle (≤ 3 s), and immediately dispatches a combined continuation prompt (`[Operator mid-turn steer]: <text>`) without losing intermediate tool edits.
- **Goal Loop (`/goal <definition_of_done>`, `max_iterations` default `5`, cap `20`):**
  - Stored on `Session` (`active_goal`, `goal_iteration`, `goal_max_iterations`, `goal_paused`). When `END_TURN` finishes and `active_goal` is active, unless the agent emits the completion marker or calls `ReportTaskStatus{state: "done"}`, `SessionActor` automatically enqueues a verification check turn up to `goal_max_iterations` (auto-pausing on `RATE_LIMITED`, `ERROR`, or `WAITING_ASK`).

---

## 4. Session Forking, Cross-Provider Handoff & `/side` Ephemeral Chats

1. **`ForkSession` & Portable Cross-Provider Handoff:**
   - Creates a new top-level `Session` starting from any `checkpoint_id` (or latest turn) of `source_session_id`.
   - **Workspace choice:** Either shares `source.working_dir` (read-only second-opinion mode, default `RUNTIME_MODE_APPROVAL_REQUIRED`) or clones a fresh `.worktree/<fork-slug>` seeded at `checkpoint.commit_oid` (`git worktree add -b <fork_branch> <path> <checkpoint.commit_oid>`), preserving uncommitted edits from the exact forked turn!
   - **Cross-provider context bundle:** If `target_provider_id != source.provider_id` (e.g., handing a Claude Code architecture plan to Codex for implementation), `soramux-core::handoff` compiles a structured handoff packet (user prompts, final assistant summaries, latest `PlanItem`, modified file list, and current `git status`) delivered via ACP `SystemPrompt` (or Turn-1 primer per ADR 0015).
2. **Side Chats (`/side` & `/btw`):**
   - Lightweight child conversations bound to `parent_session_id` (`is_side_chat = true`) running in **strict read-only sandbox mode** (`fs/write_text_file` disabled, `RUNTIME_MODE_APPROVAL_REQUIRED` for any command) inside a collapsible right-hand drawer of the transcript panel—never cluttering the project sidebar!
   - Clicking **"Bring back to main thread"** inserts a concise summary citation chip (`[Side Chat: <title>; ref=side_<id>]`) into the main `PromptEditor`.

---

## 5. Auxiliary Fast `TextGenerator` & Out-of-Transcript `SecretVault`

### 5.1 Auxiliary `TextGenerator` (`crates/soramux-daemon/src/text_gen.rs`)

- Configurable in `Settings → Providers → Text Generators` (and `<data_dir>/agents.toml` `[text_generator]`):
  - Supports **OpenAI-compatible HTTP** (`http://127.0.0.1:11434/v1` for local Ollama / LM Studio, OpenRouter, or OpenAI), **Anthropic Messages API** (e.g. Haiku), or **`disabled`** (heuristic local fallback).
  - Uses `soramux-transport::crypto::webpki_crypto_provider()` (`hyper-rustls` + `aws-lc-rs`, ADR 0013).
- Powers 4 non-blocking background jobs (never burning coding-agent turns):
  1. Auto-naming untitled sessions after Turn 1 (`RenameSession` only if operator hasn't set a custom title).
  2. Generating semantic worktree branch slugs (`feat/...`, `fix/...`).
  3. Drafting commit messages in `ChangesPanel` (`GenerateGitText{kind: COMMIT_MESSAGE}`).
  4. Drafting PR titles & descriptions from `BRANCH_BASE` diff (`GenerateGitText{kind: PULL_REQUEST}`).

### 5.2 Out-of-Transcript Secrets (`ASK_KIND_SECRET` & 1Password `op://`)

- Extend `AskKind` in `coordination.proto` with `ASK_KIND_SECRET = 4` and add `soramux secret request --name <ENV_VAR> --reason "..."` (CLI / MCP tool `soramux_request_secret`).
- **Zero-Transcript Guarantee:**
  - `ResolveAsk` for `ASK_KIND_SECRET` **never** stores `answer` in SQLite `asks` or `redb` `events` (the persisted `AskResolution.answer` is replaced with `"[REDACTED]"`).
  - Instead, `SecretVaultActor` (in-memory zeroized on drop via `ed25519-dalek`/`zeroize` transitive memory clearing, or `0600` tmpfs file under `$XDG_RUNTIME_DIR/soramux-secrets/<session_id>/<secret_id>` with 24h TTL and immediate unlink on `StopSession`) delivers only the **scoped file path** or **1Password `op read op://...`** resolved bytes directly to the waiting tool execution!
  - In `AccountProfile.extra_env` and `TextGenerator` API key fields, values prefixed with `op://` are resolved on-demand in memory via the host `op` CLI (when enabled by operator in `Settings → Security`) and never written in plaintext to `soramux.db`.

---

## 6. Additive Protobuf Contract (`session.proto` & `coordination.proto`)

```protobuf
// In proto/soramux/v1/coordination.proto:
enum AskKind {
  ASK_KIND_UNSPECIFIED = 0;
  ASK_KIND_QUESTION = 1;
  ASK_KIND_PERMISSION = 2;
  ASK_KIND_ELICITATION = 3;
  ASK_KIND_SECRET = 4; // Ephemeral secret input; answer is never persisted to SQLite/transcript (ADR 0017)
}

// In proto/soramux/v1/session.proto:
service SessionService {
  // ... existing RPCs ...

  // Turn Checkpoints & Rewind (ADR 0017)
  rpc ListCheckpoints(ListCheckpointsRequest) returns (ListCheckpointsResponse);
  rpc RewindSession(RewindSessionRequest) returns (Session);

  // Server-Side Prompt Queue, Steering & Goal Loop (ADR 0017)
  rpc EnqueuePrompt(EnqueuePromptRequest) returns (PromptQueueState);
  rpc UpdateQueuedPrompt(UpdateQueuedPromptRequest) returns (PromptQueueState);
  rpc DeleteQueuedPrompt(DeleteQueuedPromptRequest) returns (PromptQueueState);
  rpc GetPromptQueue(GetPromptQueueRequest) returns (PromptQueueState);
  rpc SetSessionGoal(SetSessionGoalRequest) returns (Session);

  // Forking, Portable Handoff & Ephemeral Side Chats (ADR 0017)
  rpc ForkSession(ForkSessionRequest) returns (Session);

  // Auxiliary Fast Text Generation (operator only, ADR 0017)
  rpc GenerateSessionText(GenerateSessionTextRequest) returns (GenerateSessionTextResponse);
}

enum PromptDispatchMode {
  PROMPT_DISPATCH_MODE_UNSPECIFIED = 0; // Immediate if IDLE, else QUEUE
  PROMPT_DISPATCH_MODE_QUEUE = 1;
  PROMPT_DISPATCH_MODE_STEER = 2; // Interrupt/steer active turn immediately
}

message SessionCheckpoint {
  string checkpoint_id = 1; // UUIDv7
  string session_id = 2;
  uint32 turn_number = 3; // 1-indexed prompt turn
  string phase = 4; // "pre_turn" | "post_turn" | "pre_rewind"
  string tree_oid = 5;
  string commit_oid = 6;
  uint64 transcript_index = 7; // Inclusive AcpUpdate.index boundary
  string prompt_excerpt = 8; // First 160 chars of user prompt
  uint32 files_changed = 9; // Diff stat vs pre_turn (populated on post_turn)
  uint32 insertions = 10;
  uint32 deletions = 11;
  int64 created_unix_ms = 12;
}

message ListCheckpointsRequest {
  string session_id = 1;
}

message ListCheckpointsResponse {
  repeated SessionCheckpoint checkpoints = 1;
}

message RewindSessionRequest {
  string session_id = 1;
  string checkpoint_id = 2;
  bool restore_files = 3; // true = restore working tree to checkpoint.tree_oid; false = conversation-only rewind
}

message QueuedPromptItem {
  string queue_id = 1;
  string session_id = 2;
  uint32 position = 3;
  string text = 4;
  repeated string attachment_ids = 5;
  repeated string resource_paths = 6;
  int64 created_unix_ms = 7;
}

message PromptQueueState {
  string session_id = 1;
  repeated QueuedPromptItem items = 2;
}

message EnqueuePromptRequest {
  string session_id = 1;
  string text = 2;
  repeated string attachment_ids = 3;
  repeated string resource_paths = 4;
  PromptDispatchMode mode = 5;
}

message UpdateQueuedPromptRequest {
  string session_id = 1;
  string queue_id = 2;
  optional string text = 3;
  optional uint32 new_position = 4;
  bool steer_now = 5; // Promote directly into immediate mid-turn steer
}

message DeleteQueuedPromptRequest {
  string session_id = 1;
  string queue_id = 2;
}

message GetPromptQueueRequest {
  string session_id = 1;
}

message SetSessionGoalRequest {
  string session_id = 1;
  string goal = 2; // Empty clears goal
  uint32 max_iterations = 3; // Default 5, capped at 20
  bool paused = 4;
}

message ForkSessionRequest {
  string source_session_id = 1;
  string checkpoint_id = 2; // Empty = latest state
  string target_provider_id = 3; // Empty = inherit source provider_id
  string target_profile_id = 4; // Empty = default profile for target_provider_id
  string target_model_id = 5;
  string target_reasoning_effort = 6;
  bool create_worktree = 7; // Default true when source project is git
  bool is_side_chat = 8; // True creates a read-only ephemeral /side thread
  string initial_prompt = 9;
}

enum GeneratedTextKind {
  GENERATED_TEXT_KIND_UNSPECIFIED = 0;
  GENERATED_TEXT_KIND_SESSION_TITLE = 1;
  GENERATED_TEXT_KIND_COMMIT_MESSAGE = 2;
  GENERATED_TEXT_KIND_PR_DESCRIPTION = 3;
  GENERATED_TEXT_KIND_BRANCH_NAME = 4;
}

message GenerateSessionTextRequest {
  string session_id = 1;
  GeneratedTextKind kind = 2;
}

message GenerateSessionTextResponse {
  string title = 1; // Populated for SESSION_TITLE, COMMIT_MESSAGE subject, PR title, or BRANCH_NAME
  string body = 2; // Optional extended body for COMMIT_MESSAGE / PR_DESCRIPTION
}

// Additive DaemonEvent.payload tags in session.proto:
//   SessionCheckpoint checkpoint_created = 25;
//   PromptQueueState prompt_queue_updated = 26;
```

---

## 7. Verification Gates

1. **Git Index Non-Interference E2E Test:** Stage a file partially in a worktree (`git add -p`), run 2 ACP prompt turns that create checkpoints, and assert the user's real `.git/worktrees/<slug>/index` staged diff and `git branch -a` output remain byte-for-byte untouched.
2. **Rewind & Safety Backup Test:** Agent edits `a.rs` in Turn 1 and deletes `b.rs` in Turn 2; calling `RewindSession` to Turn 1 `post_turn` restores `b.rs`, keeps `a.rs`, creates a `pre_rewind` backup checkpoint, and marks Turn 2 `AcpUpdate` rows superseded.
3. **Queue Persistence Across Daemon Restart:** Enqueue 2 follow-up prompts while Turn 1 is active, restart `soramuxd`, verify `GetPromptQueue` retains both items in order, and verify Turn 2 dispatches automatically upon resume.
4. **Zero-Leak Secret Audit Test:** Trigger `ASK_KIND_SECRET` with sentinel `"sk-live-9942-secret"`, resolve it via `ResolveAsk`, and scan both `soramux.db` and `hot.redb` raw file bytes to assert zero occurrences of the sentinel string on disk.
