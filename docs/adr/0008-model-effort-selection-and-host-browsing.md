# ADR 0008: Model/effort selection, host directory browsing, and git status

> **Superseded in part by [ADR 0009](./0009-dynamic-agent-capability-discovery.md).** The
> static-default capability model and the `ClusterService.ListAgentCapabilities`-only
> discovery path described below are replaced by profile-scoped asynchronous discovery
> (`GetProfileCapabilities` / `RefreshAgentCapabilities`), per-model `supported_efforts`, and
> `DaemonEvent.capability_updated`. `CreateSession`/`SetSessionModel`/`configOptions` control
> and host directory browsing remain as decided here.

## Context

The chat-first Web UI (Phase 2 v2) needs four backend capabilities that were not covered by the initial Phase 1 contract in `proto/soramux/v1/`:

1. **Model and reasoning-effort selection**: Users choose a model and reasoning effort in the composer when starting a session (`CreateSession`), can discover selectable options per provider before any session exists, and can adjust model/effort live on a running session. ADR 0006 (`docs/adr/0006-acp-native-agent-integration.md`) and `docs/SPEC.md` §4.2 mandate driving ACP-capable agents natively via the official `agent-client-protocol` Rust SDK without hand-rolling JSON-RPC or duplicating ACP schemas.
2. **Pre-session host directory browsing ("Open folder…")**: Before registering a project on either the local machine or a paired peer cluster, the Project Picker lets an operator browse folders on the target host and see which directories are git repositories (and their active branch), then open a folder via idempotent `RegisterProject`. `docs/SPEC.md` §6 requires strict path confinement, no unauthenticated or agent-token host filesystem browsing, and zero leakage of files or paths outside allowed roots.
3. **No-project ("scratch") sessions and project sidebar metadata**: Operators need to start ad-hoc chats on a machine without binding a git repository (`project_id == ""`), and the sidebar needs to order registered projects by recency (`last_used_unix_ms`) and show their hosting machine name (`cluster_display_name`).
4. **Structured git status for the Inspector "Changes" tab**: `GetGitDiff` returns a single unified diff string and aggregate totals, whereas the Changes tab needs branch, upstream/base branch, ahead/behind counts, worktree indicator/path, and per-file change status (`M`/`A`/`D`/`R`/`C`/`?`/`U`) with line insertions and deletions.

## Decision

We will extend the ConnectRPC contract additively (`proto/soramux/v1/{cluster,session,workspace}.proto`), keep all ACP model/effort control strictly on the official `agent-client-protocol` v1 SDK, confine host directory browsing to configurable roots, and implement git status via the daemon's existing `git` CLI runner:

1. **ACP-native model & reasoning-effort selection (`session.proto`, `cluster.proto`)**:
   - Add `model_id` and `reasoning_effort` fields to `CreateSessionRequest` and echo them on `Session` (persisted via SQLite migration `0003_session_model_effort.sql`).
   - Add `SessionService.SetSessionModel(SetSessionModelRequest) returns (Session)` to change model and/or reasoning effort live on a running ACP session.
   - Use ACP v1's **stable** `configOptions` mechanism (`NewSessionResponse.config_options`, `LoadSessionResponse.config_options`, `SessionConfigOptionCategory::{Model, ThoughtLevel}`, `session/set_config_option`, and `SessionUpdate::ConfigOptionUpdate`) from the pinned `agent-client-protocol = "5.6"` SDK (schema v1.22, where model and thought level are unified under `configOptions` rather than a separate `session/set_model` method).
   - Apply `model_id` before `reasoning_effort` during session startup and `SetSessionModel` because changing a model can alter the agent's advertised thought-level options; apply each returned `Vec<SessionConfigOption>` immediately, updating `Session.{model_id, reasoning_effort}` and the verbatim `"configOptions"` field inside `Session.acp_init_json`.
   - For PTY-transport sessions: map `model_id`/`reasoning_effort` to provider CLI flags strictly for built-in providers where soramux constructs argv (`claude`: `--model` / `--effort`; `codex`: `--model` / `-c model_reasoning_effort=<level>`; `agy`: `--model` / `--effort`; `opencode` and `cursor`: `--model`). Reject values starting with `-` or containing whitespace/control characters (`invalid_argument`). For custom commands or unsupported fields, log a warning and ignore without falsely echoing the value on `Session`. `SetSessionModel` returns `failed_precondition` on PTY sessions.
   - Add `ClusterService.ListAgentCapabilities(Empty) returns (ListAgentCapabilitiesResponse)` returning per-provider `models`, `efforts`, defaults, and `source` (`"acp_cached"` / `"static"` / `"none"`). Static defaults live in `soramux-core::agent::DEFAULT_AGENTS`; whenever any built-in ACP session observes live `configOptions`, `SessionActor` reports them to `SessionSupervisor` (keeping mutable orchestration state inside actors per ADR 0002), which supersedes the static list (`source = "acp_cached"`). Session-level UIs may also inspect the verbatim `"configOptions"` inside `Session.acp_init_json`.
2. **Confined host directory browsing (`workspace.proto`) and scratch sessions**:
   - Add `WorkspaceService.BrowseHostDirectory(BrowseHostDirectoryRequest) returns (BrowseHostDirectoryResponse)` returning immediate child directories (`HostDirEntry{name, path, is_dir, is_git_repo, git_branch}`) plus `current_path`, `parent_path`, `home_path`, and `allowed_roots`.
   - Enforce strict security invariants:
     - **Operator-only**: omitted from `AGENT_ALLOWED_PROCEDURES` in `soramux-core::auth`, so scoped agent tokens receive `permission_denied`.
     - **Read-only & directories-only**: regular files, FIFOs, sockets, and file contents are never returned. Git detection reads only bounded `.git/HEAD` (or confined linked-worktree `gitdir:`) and parses strictly `ref: refs/heads/…`, `ref: …`, or 40/64-hex commit OIDs so arbitrary file contents can never leak.
     - **Configurable confinement**: confined to `DaemonConfig::browse_roots` (configurable via repeatable `--browse-root <DIR>` or `SORAMUXD_BROWSE_ROOTS`; defaults to the user's home directory; empty fails closed with `failed_precondition`). Rejects `..` components, relative paths other than `~` / `~/…`, symlinks escaping `browse_roots`, and non-existent paths outside `browse_roots` with `permission_denied` (without echoing outside symlink targets or exposing a path-existence oracle).
     - **Federation-ready**: routes transparently through `ClusterRouterLayer` via `x-cluster-id`, evaluating the target peer's own `browse_roots`.
   - Make `WorkspaceService.RegisterProject` non-destructively idempotent on `(cluster_id, repo_root)`: re-opening an existing repo returns the existing `Project` (preserving its `project_id`, custom name, `default_runtime`, and `share_rust_build_cache` when omitted) and bumps `last_used_unix_ms`.
   - Accept plain (non-git) folders in `RegisterProject` ("Open folder…" may pick any directory). `Project.is_git_repo` is computed on read (`git rev-parse --is-inside-work-tree`), so a folder `git init`-ed later becomes worktree-capable; worktree creation on a non-git project fails with `FAILED_PRECONDITION`, and the composer hides the worktree option.
   - Add `last_used_unix_ms` (SQLite migration `0002_project_last_used.sql`, touched on `RegisterProject` and `CreateSession`) and `cluster_display_name` (joined from `clusters`) to `Project`, ordering `ListProjects` by `last_used_unix_ms DESC, name ASC`.
   - Standardize empty `project_id` sessions ("just chat on `<machine>`"): `CreateSession` with empty `project_id` and `create_worktree = false` creates and uses `<data_dir>/scratch/<session_id>` as `working_dir` (while `create_worktree = true` without a `project_id` remains `invalid_argument`).
3. **Structured git status (`workspace.proto`)**:
   - Add `WorkspaceService.GetGitStatus(GetGitStatusRequest) returns (GetGitStatusResponse)` returning `is_git_repo`, `branch`, `base_branch`, `ahead`, `behind`, `is_worktree`, `worktree_path`, `total_insertions`, `total_deletions`, and per-file `GitFileChange` entries (`path`, `old_path`, `status`, `insertions`, `deletions`, `staged`, `unstaged`).
   - Implement it in `soramux-runtime::workspace` using the existing `crate::git::git` helper (`GIT_TERMINAL_PROMPT=0`, `GIT_OPTIONAL_LOCKS=0`, `LC_ALL=C`, bounded timeout) running `git status --porcelain=v2 --branch -z --untracked-files=all` and `git diff --numstat -M -z`, plus bounded worktree-confined line counting for untracked text files. Non-git working directories (such as scratch sessions) return `is_git_repo = false` cleanly.
   - Allow `GetGitStatus` in `AGENT_ALLOWED_PROCEDURES`, scoped to the caller's own `session_id` like `GetGitDiff` and `GetPrStatus`.

## Alternatives considered

1. **Eagerly spawning every installed ACP agent during `GetClusterInfo` / `ListAgentCapabilities` to query models**:
   - _Plausible because_: it would return live provider catalogs even before the first session runs.
   - _Why it lost_: spawning multiple agent runtimes (Node/CLI startups, auth probes, network calls) on UI open adds multi-second latency, can trigger provider login prompts or rate limits, and fails when a provider profile has not been configured yet. Serving static defaults immediately and upgrading to live ACP-reported `configOptions` once any session connects keeps discovery instant and side-effect free.
2. **Adding a separate `session/set_model` JSON-RPC call or re-modeling ACP `SessionConfigOption` in protobuf**:
   - _Plausible because_: some older ACP drafts had an unstable `session/set_model` method, and mirroring full config-option trees in proto would avoid JSON parsing on the frontend.
   - _Why it lost_: `agent-client-protocol-schema = 1.22.0` unifies model and thought-level selection under stable `configOptions` + `session/set_config_option`, and ADR 0006 explicitly prohibits hand-rolling ACP JSON-RPC or duplicating ACP schemas in protobuf. Exposing compact `ModelOption`/`EffortOption` for pre-session UI pickers while keeping verbatim `"configOptions"` in `Session.acp_init_json` follows ADR 0006 cleanly.
3. **Allowing `BrowseHostDirectory` to browse the entire host filesystem without root confinement**:
   - _Plausible because_: developers occasionally keep repositories outside `$HOME` (e.g. `/srv/repos` or a secondary volume).
   - _Why it lost_: over `--web` or federation, unrestricted filesystem traversal increases blast radius if an operator token or paired peer is compromised. Confining by default to `$HOME` while exposing explicit `--browse-root` / `SORAMUXD_BROWSE_ROOTS` configuration preserves least privilege without blocking multi-root workflows.
4. **Adding `gix` solely for `GetGitStatus`**:
   - _Plausible because_: `gix` is an approved community crate in `AGENTS.md` and avoids spawning `git` subprocesses.
   - _Why it lost_: `soramux-runtime` does not yet depend on `gix` — `worktree.rs` and `workspace.rs` (`GetGitDiff`, `AnalyzeWorktrees`, `PruneWorktrees`) all share `crate::git::git` so linked worktree handling, `.gitattributes`, rename detection, and platform quirks match the user's installed `git` binary identically. Keeping `GetGitStatus` on `crate::git::git` avoids introducing a second git implementation with divergent worktree/status semantics; migrating all git helpers to `gix` together can be done later as a unified change.

## Consequences

- **Positive**:
  - All proto changes are strictly additive (no breaking wire changes under `buf breaking`).
  - ACP model/effort control uses only stable official SDK APIs and automatically picks up new provider models/efforts as soon as an ACP agent advertises them.
  - Pre-session folder browsing works identically locally and across paired peers while upholding zero-file-leak and root-confinement security invariants.
  - Inspector "Changes" renders accurate per-file diffs, renames, untracked line counts, and ahead/behind status against upstream or the worktree's base branch, and degrades cleanly for non-git scratch sessions.
- **Negative / Obligations**:
  - Two new forward-only SQLite migrations (`0002_project_last_used.sql`, `0003_session_model_effort.sql`) must be preserved in order; v1→current upgrade tests are maintained in `soramux-storage`.
  - Static model/effort lists in `soramux-core::agent::DEFAULT_AGENTS` are a convenience fallback before the first ACP session runs and should be refreshed periodically as providers release new default models.
  - Operators storing repositories outside `$HOME` must pass `--browse-root <DIR>` (or `SORAMUXD_BROWSE_ROOTS`) to browse them in the Project Picker (though direct `RegisterProject` with a known path still works).

## Status

`Accepted`

## Date

`2026-12-03`
