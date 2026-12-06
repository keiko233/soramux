# Agent Prompt Template and CLI/MCP Contract

> Status: Draft (Phase 1 scaffolding) · Canonical source: docs/SPEC.md §6.3, §5.5, §3.3

This document defines the contract between `soramuxd` and a **managed agent**
(the coding CLI it spawns: Claude Code, Codex, Antigravity, OpenCode, Cursor, or
a custom command). It covers three things:

1. the environment the daemon injects into the agent process,
2. the `soramux` CLI and stdio MCP surface the agent is allowed to use, mapped
   to the canonical RPCs,
3. the mode-aware prompt text delivered through native ACP `SystemPrompt` or
   the first-turn primer when the session's resolved
   `ToolIntegrationMode` uses one (ADR 0015).

The `.proto` files in `proto/soramux/v1/` are authoritative for wire types.
This document is authoritative for what the agent is told and allowed to do.

## Injected environment

Every managed agent process receives these variables (host and container
modes):

| Variable                         | Meaning                                                                                                                                                                                                                                    |
| :------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SORAMUX_SOCKET`                 | Path to the daemon endpoint. Host: the UDS/Named Pipe from docs/SPEC.md §6.1. Inside an OCI container: `/run/soramux/agent.sock` (the per-session restricted proxy mounted by `OciDriver`).                                                |
| `SORAMUX_SESSION_TOKEN`          | Short-lived **HMAC-SHA256** token scoped to exactly `(cluster_id, session_id)`. Treat as a secret.                                                                                                                                         |
| `SORAMUX_SESSION_ID`             | The agent's own `session_id` (UUIDv7).                                                                                                                                                                                                     |
| `SORAMUX_CLUSTER_ID`             | The cluster hosting the session (`"local"` by default).                                                                                                                                                                                    |
| `SORAMUX_MANAGED_AGENT`          | Always `1` on every managed non-Terminal session (including `DISABLED`). Non-secret marker: without a non-empty `SORAMUX_SESSION_TOKEN` the CLI fails closed (`unauthenticated`, exit `3`) instead of falling back to the operator socket. |
| `SORAMUX_OUTPUT`                 | `json` on active plans so CLI commands emit machine-readable output by default.                                                                                                                                                            |
| `SORAMUX_MCP_TIER`               | `soramux mcp` role tier: `full` for top-level sessions, `worker` for delegated children (`LaunchSession` children stay `full`).                                                                                                            |
| `SORAMUX_MCP_SURFACE`            | `soramux mcp` eager surface: `core`, `deferred`, or `all`, from the session's effective `McpSurface`.                                                                                                                                      |
| `SORAMUX_CALLER_DEPTH`           | Delegation depth (`0..=2`) of the calling agent; shapes deferred-tool discovery for depth-1 workers and grants no authority.                                                                                                               |
| `SORAMUX_MCP_BLOCK_TIMEOUT_SECS` | Optional server-side cap for blocking MCP calls (`soramux_ask_human(blocking=true)`, `soramux_delegate_task(mode="wait")`); default `45`, numeric values clamped to `1..=45`, non-numeric values rejected.                                 |

Rules for the daemon:

- The token is minted per spawn, is short-lived, and is never written to
  session metadata, logs, `DaemonEvent`s, or the SQLite `sessions` row.
- `DISABLED` sessions keep only `SORAMUX_MANAGED_AGENT=1`, strip every other
  `SORAMUX_*` variable, omit `<data_dir>/bin` from `PATH`, inject no MCP server,
  and mint no token. Standalone `AGENT_TRANSPORT_TERMINAL` sessions are unmarked
  human operator shells.
- The token scope permits **only** `CoordinationService` and
  read-only/project-scoped `WorkspaceService` worktree tools. It must never
  authorize `ClusterService`, `AccountService`, `SessionService`, or
  project registration/prune against a foreign project (docs/SPEC.md §6.3).
- Container mode bind-mounts a per-session restricted socket proxy, never the
  host admin socket. The agent sees `/run/soramux/agent.sock`, not
  `$XDG_RUNTIME_DIR/soramux.sock`.

## CLI and MCP surface

The `soramux` binary is both a human CLI and a stdio MCP server
(`soramux mcp`). Managed agents use it through `$SORAMUX_SOCKET` +
`$SORAMUX_SESSION_TOKEN`; the CLI reads those from the environment and must
not require the user to pass a socket or token explicitly.

Tool delivery depends on the session's resolved **execution channel** and
**guidance channel** (ADR 0015), not only on `AgentTransport`:

| Effective `ToolIntegrationMode` | Execution channel                                                    | Guidance channel                                                 |
| :------------------------------ | :------------------------------------------------------------------- | :--------------------------------------------------------------- |
| `HYBRID`                        | Lean Core MCP (`SORAMUX_MCP_SURFACE=core`) + `soramux` CLI on `PATH` | Managed profile `SKILL.md` bundle + primer                       |
| `MCP`                           | MCP only (`core`, `deferred`, or `all`)                              | Primer referencing the exposed tools                             |
| `SKILL_CLI`                     | `soramux` CLI on `PATH`                                              | Managed `SKILL.md` bundle + tiny identity primer                 |
| `PROMPT_CLI`                    | `soramux` CLI on `PATH`                                              | CLI cheat-sheet primer (ACP `SystemPrompt` or first-turn append) |
| `DISABLED`                      | none (no MCP, no `<data_dir>/bin` on `PATH`, no token)               | none (verbatim user prompt)                                      |

- **ACP sessions** reach MCP through `session/new` `mcpServers` (and
  `session/load` when resuming); the tool→RPC mapping below is authoritative.
- **PTY-only providers** rely on the CLI (`$PATH`-visible `soramux`) plus the
  primer; they cannot receive dynamic `mcpServers`, so `HYBRID` degrades to
  `SKILL_CLI` and `MCP` degrades to `PROMPT_CLI` with an `integration_warning`.
- Standalone `AGENT_TRANSPORT_TERMINAL` sessions reject
  `initial_prompt`/`inject_orchestrator_prompt`, always resolve to `DISABLED`,
  and mint no session token (ADR 0010 §5.1).

### CLI → RPC mapping

| Command                                                                                                                                                                                                                                                                                                                                                                                                           | RPC                                                                  | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `soramux ask --session <id> --question <text> [--option ...] [--blocking]`                                                                                                                                                                                                                                                                                                                                        | `CoordinationService.AskHuman`                                       | Default behavior is non-blocking: prints `ask_id` and returns; the human answers in the Ask Inbox. `--blocking` holds the call open until `ResolveAsk` and prints `AskRequest.resolution`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `soramux msg send --to-session <id> [--to-cluster <id>] --body <text> [--artifact <path> ...]`                                                                                                                                                                                                                                                                                                                    | `CoordinationService.SendMessage`                                    | `from_session_id` comes from `$SORAMUX_SESSION_ID`; the token scope prevents spoofing another sender.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `soramux msg list [--session <id>] [--limit <n>]`                                                                                                                                                                                                                                                                                                                                                                 | `CoordinationService.ListMessages`                                   | Defaults to the caller's session.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `soramux task report --state progress\|done\|blocked\|failed --summary <text> [--artifact <path> ...]`                                                                                                                                                                                                                                                                                                            | `CoordinationService.ReportTaskStatus`                               | Emits `DaemonEvent.task_reported` to the parent/orchestrator.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `soramux integrate status\|install\|uninstall\|doctor …`                                                                                                                                                                                                                                                                                                                                                          | `AccountService.GetProviderIntegration` / `ApplyProviderIntegration` | **Operator-only** (denied to scoped agent tokens). `install` with `--mode`/`--mcp-surface` maps to `APPLY_MODE`, a bare install to `INSTALL_RECOMMENDED`; `uninstall` is `UNINSTALL`; `--dry-run` produces `planned_actions`. `doctor` exits `7` when blocking issues exist, `0` with only warnings.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `soramux delegate --prompt <text> [--provider-id <provider_id>] [--provider <enum>] [--profile ...] [--runtime ...] [--project <id>] [--target-cluster <id>] [--worktree] [--model <id>] [--effort <id>] [--role <role>] [--isolation shared\|worktree] [--mode async\|wait] [--timeout-ms <n>] [--runtime-mode <mode>] [--interaction-mode inherit\|default\|plan] [--title <text>] [--client-request-id <key>]` | `CoordinationService.DelegateTask`                                   | `parent_session_id` comes from `$SORAMUX_SESSION_ID`. Effective child agent follows ADR 0010 §6: explicit `provider_id` (e.g. `claude_code`, `registry:<id>`, `custom:<slug>`) takes precedence over `provider` and is never overridden by `parent.provider`; if neither is set, the child inherits the parent's `provider_id`/`provider`. The parent's `profile_id` is inherited only when the effective child `provider_id` matches the parent's. `isolation=shared` reuses the parent's `working_dir`; `worktree` gets `<repo>/.worktree/<slug>`. `mode=async` returns `WORKING` and wakes the parent on completion; `mode=wait` blocks up to `--timeout-ms` (max 60 s) and returns early on completion, failure or a blocking ask. `runtime_mode` must not exceed the parent's; empty effort on a cross-model delegation resolves the target model's `default_effort`. `client_request_id` makes retries idempotent per parent. |
| `soramux task status <task_id>`                                                                                                                                                                                                                                                                                                                                                                                   | `CoordinationService.GetTaskStatus`                                  | Reads one delegated task; marks a terminal result delivered. Agents may only read their own children. Do not poll async delegations.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `soramux task cancel <task_id> [--reason <text>] [--cleanup-worktree]`                                                                                                                                                                                                                                                                                                                                            | `CoordinationService.CancelTask`                                     | Stops the child, marks the task `CANCELLED`, and optionally removes its worktree.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `soramux task list [--include-finished]`                                                                                                                                                                                                                                                                                                                                                                          | `CoordinationService.ListSubagents`                                  | Lists the caller's delegated tasks.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `soramux orchestrator capabilities [--search <text>]`                                                                                                                                                                                                                                                                                                                                                             | `CoordinationService.GetOrchestratorCapabilities`                    | Read-only, secret-free: providers, account profiles (`id`, `name`, `short_badge`, `auth_ready`), cached models (`id`, `name`, `short_name`, efforts, `default_effort`), inherited target, runtime-mode ceiling, limits, caller depth.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `soramux orchestrator session launch [--project <id>] [--provider-id <id>] [--profile <id>] [--model <id>] [--effort <id>] [--runtime-mode <mode>] [--interaction-mode <mode>] [--workspace current\|worktree] [--base-branch <name>] [--title <text>] [--client-request-id <key>] --prompt <text>`                                                                                                               | `CoordinationService.LaunchSession`                                  | Creates an independent top-level session (`parent_session_id = ""`); `runtime_mode` must not exceed the caller's. Idempotent per caller + `client_request_id`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `soramux orchestrator session list [--project <id>] [--include-stopped] [--include-subagents]`                                                                                                                                                                                                                                                                                                                    | `CoordinationService.ListManagedSessions`                            | Top-level sessions by default; agents see their own sessions and descendants only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `soramux orchestrator session read <session_id> [--max-transcript-chars <n>]`                                                                                                                                                                                                                                                                                                                                     | `CoordinationService.ReadSession`                                    | Managed summary + recent assistant text excerpt (default 4000 chars) + subagent list.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `soramux orchestrator session send <session_id> --text <text>`                                                                                                                                                                                                                                                                                                                                                    | `CoordinationService.SendToSession`                                  | Prompts a non-child top-level session the caller launched (operators: any).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `soramux orchestrator session cancel <session_id> [--stop]`                                                                                                                                                                                                                                                                                                                                                       | `CoordinationService.CancelManagedSession`                           | Cancels the active turn, or stops the session with `--stop`; agents may only cancel sessions they launched.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `soramux orchestrator session runtime-mode <session_id> <mode>`                                                                                                                                                                                                                                                                                                                                                   | `SessionService.SetSessionRuntimeMode`                               | Live policy change for idle and running ACP sessions; persisted and published. Terminal sessions are rejected.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `soramux session create [--project <id>] [--provider-id <provider_id>] [--provider <enum>] [--transport acp\|terminal\|pty] [--profile ...] [--runtime ...] [--worktree] [--prompt <text>]`                                                                                                                                                                                                                       | `SessionService.CreateSession`                                       | Operator-only convenience wrapper for `CreateSession`; `--transport terminal` creates a standalone operator shell, `--transport pty` is the deprecated raw-TUI opt-in, and `--provider-id terminal` works with `UNSPECIFIED`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `soramux session attach [<session_id>] [--agent-tui]`                                                                                                                                                                                                                                                                                                                                                             | `/ws/pty` binary frames                                              | Operator-only terminal attach. Connects with `PTY_KIND_TERMINAL` by default on every session transport; `--agent-tui` selects `PTY_KIND_AGENT` for a legacy `AGENT_TRANSPORT_PTY` session.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `soramux agents list [--provider-id <id>] [--provider <enum>]`                                                                                                                                                                                                                                                                                                                                                    | `ClusterService.ListAgentCapabilities` / `GetProfileCapabilities`    | Shows `provider_id`, resolution source, default transport, ACP/CLI availability, and `install_hint`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `soramux agents reload`                                                                                                                                                                                                                                                                                                                                                                                           | `ClusterService.ReloadAgentConfig`                                   | Operator-only; reloads read-only `<data_dir>/agents.toml` and returns the refreshed catalog.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `soramux agents install <agent> [--version <v>] [--allow-unverified]`                                                                                                                                                                                                                                                                                                                                             | `ClusterService.InstallAgentAdapter` + `WatchEvents`                 | Starts the async install and follows `adapter_install_updated` until `COMPLETED`/`FAILED`. Operator-only; `--allow-unverified` is required only when the archive omits a SHA-256.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `soramux agents registry sync` / `registry list [--query <text>]`                                                                                                                                                                                                                                                                                                                                                 | `ClusterService.SyncAcpRegistry` / `ListAcpRegistry`                 | Operator-only explicit registry fetch and cached catalog view.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `soramux agents custom upsert …` / `custom remove <slug>`                                                                                                                                                                                                                                                                                                                                                         | `ClusterService.UpsertCustomAgent` / `RemoveCustomAgent`             | Operator-only SQLite-backed `custom:<slug>` management (`transport = acp\|terminal`); slugs defined in `agents.toml` are read-only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `soramux worktree list --project <id>`                                                                                                                                                                                                                                                                                                                                                                            | `WorkspaceService.AnalyzeWorktrees`                                  | v1 has no dedicated list-worktrees RPC; `AnalyzeWorktrees` returns `WorktreeInfo[]`. See Open Questions.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `soramux worktree analyze --project <id>`                                                                                                                                                                                                                                                                                                                                                                         | `WorkspaceService.AnalyzeWorktrees`                                  | Same response; the CLI chooses which fields to render (disk, dirty, unmerged, orphans).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `soramux worktree prune --project <id> [--dry-run\|--apply] [--include-dirty]`                                                                                                                                                                                                                                                                                                                                    | `WorkspaceService.PruneWorktrees`                                    | `--dry-run` is the default; `--apply` sets `dry_run = false`. Dirty worktrees are never removed unless `--include-dirty`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `soramux worktree lock <slug> [--reason <text>]`                                                                                                                                                                                                                                                                                                                                                                  | `WorkspaceService.LockWorktree`                                      | Prevents prune/cleanup of the worktree.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `soramux worktree unlock <slug>`                                                                                                                                                                                                                                                                                                                                                                                  | `WorkspaceService.UnlockWorktree`                                    |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `soramux mcp`                                                                                                                                                                                                                                                                                                                                                                                                     | none (stdio server)                                                  | Speaks MCP over stdio and proxies the tools below to the daemon using the env-provided socket/token. It never opens a network listener.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |

In ACP sessions the daemon lists `soramux mcp` in `session/new` `mcpServers` only when the
effective mode uses MCP and it knows the CLI binary (`soramuxd --mcp-command <path>`, or a
`soramux` next to the `soramuxd` executable, or `SORAMUX_OCI_MCP_COMMAND` in containers); the
server entry (`args = ["mcp"]`) carries `SORAMUX_SOCKET`/`SORAMUX_SESSION_TOKEN`/
`SORAMUX_SESSION_ID`/`SORAMUX_CLUSTER_ID` plus `SORAMUX_MANAGED_AGENT`, `SORAMUX_OUTPUT`,
`SORAMUX_MCP_TIER`, `SORAMUX_MCP_SURFACE`, and `SORAMUX_CALLER_DEPTH` as its `env`. A
`soramux` CLI shim is written to `<data_dir>/bin` and prepended to host `PATH` when the plan
uses the CLI. MCP blocking calls are capped server-side (default 45 s) and heartbeat a
`notifications/progress` every 15 s when the client supplies a `progressToken`; a
client-side backstop of `server_timeout + 5 s` stays below Codex's ~60 s MCP timeout.

`soramux_report_task_status`'s `state` remains a validated string at the MCP boundary
(`progress` / `done` / `blocked` / `failed`) even though the proto field is a typed enum.
Scripts and agents that pass `--json=false` must use the `=` form (a bare
`--json false` would parse `false` as a positional argument).

Human-only commands (`soramux ask resolve`, session admin, account admin,
project registration) exist for operators but are **out of scope** for the
scoped agent token; an agent invoking them gets `permission_denied`.

### MCP tool → RPC mapping

`soramux mcp` exposes a small, stable tool set. Tool names are prefixed
`soramux_` to avoid collisions with the agent's own tools.

| MCP tool                                                                                                                                                                                                                          | RPC                                               |
| :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------ |
| `soramux_ask_human`                                                                                                                                                                                                               | `CoordinationService.AskHuman`                    |
| `soramux_send_message`                                                                                                                                                                                                            | `CoordinationService.SendMessage`                 |
| `soramux_list_messages`                                                                                                                                                                                                           | `CoordinationService.ListMessages`                |
| `soramux_report_task_status`                                                                                                                                                                                                      | `CoordinationService.ReportTaskStatus`            |
| `soramux_delegate_task` (`prompt`; optional `provider_id`, `provider`, `profile_id`, `model_id`, `reasoning_effort`, `role`, `isolation`, `mode`, `timeout_ms`, `runtime_mode`, `interaction_mode`, `title`, `client_request_id`) | `CoordinationService.DelegateTask`                |
| `soramux_task_status`                                                                                                                                                                                                             | `CoordinationService.GetTaskStatus`               |
| `soramux_task_cancel`                                                                                                                                                                                                             | `CoordinationService.CancelTask`                  |
| `soramux_list_subagents`                                                                                                                                                                                                          | `CoordinationService.ListSubagents`               |
| `soramux_orchestrator_capabilities`                                                                                                                                                                                               | `CoordinationService.GetOrchestratorCapabilities` |
| `soramux_session_launch`                                                                                                                                                                                                          | `CoordinationService.LaunchSession`               |
| `soramux_session_list`                                                                                                                                                                                                            | `CoordinationService.ListManagedSessions`         |
| `soramux_session_read`                                                                                                                                                                                                            | `CoordinationService.ReadSession`                 |
| `soramux_session_send`                                                                                                                                                                                                            | `CoordinationService.SendToSession`               |
| `soramux_session_cancel`                                                                                                                                                                                                          | `CoordinationService.CancelManagedSession`        |
| `soramux_worktree_list`                                                                                                                                                                                                           | `WorkspaceService.AnalyzeWorktrees`               |
| `soramux_worktree_analyze`                                                                                                                                                                                                        | `WorkspaceService.AnalyzeWorktrees`               |
| `soramux_worktree_prune`                                                                                                                                                                                                          | `WorkspaceService.PruneWorktrees`                 |
| `soramux_worktree_lock`                                                                                                                                                                                                           | `WorkspaceService.LockWorktree`                   |
| `soramux_worktree_unlock`                                                                                                                                                                                                         | `WorkspaceService.UnlockWorktree`                 |

Deliberately **not** exposed as MCP tools: `ResolveAsk` and
`ListPendingAsks` (human inbox actions; see Open Questions), any
`SessionService` RPC, any `AccountService` RPC, `RegisterProject`, and
`ClusterService`.

### Error behavior exposed to the agent

The CLI maps Connect codes to exit codes and one-line stderr messages:
`invalid_argument` → usage error; `permission_denied` → "not allowed for this
session"; `unauthenticated` → "session token expired; ask the orchestrator to
respawn"; `not_found` → "no such session/project"; `resource_exhausted` →
"quota/rate limit"; `unavailable` → "daemon or peer unavailable". The agent
must treat a non-zero exit as a failure to report, not retry blindly.

## Agent token scope (normative)

- Allowed: `AskHuman`, `SendMessage`, `ListMessages`, `DelegateTask`,
  `ReportTaskStatus`, `GetTaskStatus`, `CancelTask`, `ListSubagents`,
  `GetOrchestratorCapabilities`, `LaunchSession`, `ListManagedSessions`,
  `ReadSession`, `SendToSession`, `CancelManagedSession`, plus
  `AnalyzeWorktrees` / `PruneWorktrees` for the
  agent's own project and the read-only `WorkspaceService` calls
  (`ListDirectory`, `ReadFile`, `GetGitDiff`, `GetPrStatus`) scoped to its
  own session's working directory.
- Coordination handlers pin the caller: task reads/cancels only touch the
  caller's own children, session reads/lists only cover top-level sessions plus the
  caller's descendants, and `SendToSession` / `CancelManagedSession` only target
  top-level sessions the caller launched. Operators are not restricted.
- Forbidden: everything else, notably project registration, prune of a
  foreign project, peer/pairing operations, account creation/deletion, quota
  refresh, and any session control over other sessions.
- The daemon enforces scope server-side from the token claims; the CLI's
  restrictions are UX, not security. Enforcement is two-layered: the procedure
  allowlist (`soramux_core::auth::is_procedure_allowed_for_agent`, `permission_denied`
  otherwise) and per-handler pinning of `session_id` / `parent_session_id` /
  `from_session_id` to the token's session (an empty value means "my session") and of
  `project_id` to the token's project. A missing, forged or expired token is
  `unauthenticated`. Requests **without** `Authorization` on the local socket are the
  OS-authenticated operator.

## RuntimeMode and reactive wakeup

`Session.runtime_mode` is the daemon-side permission policy for ACP
`session/request_permission`; it is independent of the ACP interaction mode
(`default` / `plan`). `CreateSession` resolves `UNSPECIFIED` to
`DEFAULT_HOST_RUNTIME_MODE` (`approval-required`) and never stores
`UNSPECIFIED`; `SetSessionRuntimeMode` can change it on an idle or running ACP
session (terminal sessions fail with `failed_precondition`).

| Mode                | Auto-approved tool calls                                         |
| :------------------ | :--------------------------------------------------------------- |
| `approval-required` | none — every request becomes an Ask                              |
| `auto-accept-edits` | `read` / `edit` inside `working_dir`                             |
| `auto`              | `read` / `edit` / `execute` / `switch_mode` inside `working_dir` |
| `full-access`       | everything                                                       |

Anything not auto-approved becomes an `ASK_KIND_PERMISSION` ask. Auto-approval
selects the agent's `allow_always` option when offered, else `allow_once`, and
records the request + resolution in the transcript (`AskCreated` already
resolved, then `AskResolved`) so the audit trail is the same as a human
decision. A child's runtime mode may never exceed its parent's; an excessive
`DelegateTask.runtime_mode` is `permission_denied`.

Async delegation is reactive: the parent must not poll. When a child turn ends,
fails, stops, or reports a state that needs attention (`waiting_ask`,
`result_available`, `failed`, `cancelled`), `CoordinationActor` updates the
`delegated_tasks` row, emits `DaemonEvent.delegated_task_updated`, and injects a
short `[subagent …]` prompt turn into the parent. If the parent is idle the
notification is delivered immediately; if it is running it is queued and sent
as one combined turn when the current turn ends. `GetTaskStatus` marks a
terminal result delivered; agents should call it once when woken, never in a
polling loop.

## Mode-aware prompt rendering

The legacy monolithic block below is superseded for managed sessions by
`soramux_core::prompt::render_mode_aware_prompt` (ADR 0015 §6.2). The renderer
always emits identity, the worktree rule, an ask rule, a mode-specific primer,
and a mode/tier-specific body:

| Mode         | Body highlights                                                                                                                              |
| :----------- | :------------------------------------------------------------------------------------------------------------------------------------------- |
| `HYBRID`     | Core MCP + reactive-wakeup rules + one-line pointers to the `soramux-*` skills. `Worker` tier omits delegation affordances.                  |
| `MCP`        | MCP rules; adds a `soramux_tool_search` / `soramux_tool_call` hint when the surface is `DEFERRED` (except depth-2 workers).                  |
| `SKILL_CLI`  | Two-line pointer: `soramux` CLI on `PATH`, JSON output, activate `soramux-*` skills.                                                         |
| `PROMPT_CLI` | Compact CLI cheat-sheet (`ask --blocking`, `task report`, `delegate --input-json -`, `orchestrator`, `msg`, `worktree`, exit codes `0..=9`). |
| `DISABLED`   | None.                                                                                                                                        |

PTY sessions (`supports_reactive_wakeup = false`) omit reactive-wakeup promises
and `--timeout-secs`. `PromptTier::Full` is a top-level session; `PromptTier::Worker`
is a delegated child (`Worker` bodies never advertise delegation).

### Guidance delivery truth table (ADR 0015 §6.3)

`SessionState` tracks `primer_delivered` (persisted as `sessions.primer_delivered`)
so empty-`initial_prompt` sessions receive the first-turn primer on the first
`SendPrompt` and never duplicate on turn 2:

| Effective mode                                | Native ACP `SystemPrompt` supported? | `inject_orchestrator_prompt` | Requested mode on `CreateSession` | Turn 1 user prompt mutated?                             | Delivery                                                                                       |
| :-------------------------------------------- | :----------------------------------- | :--------------------------- | :-------------------------------- | :------------------------------------------------------ | :--------------------------------------------------------------------------------------------- |
| `DISABLED`                                    | any                                  | any                          | any                               | Never                                                   | None                                                                                           |
| `HYBRID` / `MCP` / `SKILL_CLI` / `PROMPT_CLI` | **Yes**                              | any                          | any                               | **Never**                                               | Native ACP `SystemPrompt(Append)` on `session/new` & `session/load`; `primer_delivered = true` |
| `HYBRID` / `MCP` / `SKILL_CLI`                | No                                   | `true`                       | any                               | Yes (compact `<soramux_context>` prefix on turn 1)      | Primer + MCP/Skills                                                                            |
| `HYBRID` / `MCP` / `SKILL_CLI`                | No                                   | `false`                      | `UNSPECIFIED` (auto/legacy)       | No (verbatim prompt preserved for legacy callers/tests) | MCP server and/or skills work silently                                                         |
| `HYBRID` / `MCP` / `SKILL_CLI`                | No                                   | `false`                      | Explicitly set by caller          | Yes (compact `<soramux_context>` on turn 1)             | Explicit opt-in delivers its primer                                                            |
| `PROMPT_CLI`                                  | No                                   | any                          | any                               | Yes (CLI cheat-sheet `<soramux_context>` on turn 1)     | Required: no MCP/Skill channel exists                                                          |

On `SwitchSessionAccount` the plan is re-resolved against the new profile; a
fresh (`resumed == false`) ACP session resets `primer_delivered = false` when
native `SystemPrompt` was not applied, so the next turn re-establishes context.

## Legacy injected prompt template

The remaining block is the pre-ADR-0015 static template retained for reference;
managed sessions now render the mode-aware prompt above. It is advisory text,
not a security boundary; the token scope above is the boundary.

Placeholders:

| Placeholder             | Value                                                                 |
| :---------------------- | :-------------------------------------------------------------------- |
| `{{session_id}}`        | The agent's own session ID.                                           |
| `{{cluster_id}}`        | `$SORAMUX_CLUSTER_ID`.                                                |
| `{{project_name}}`      | Registered project display name.                                      |
| `{{repo_root}}`         | Canonical repository root.                                            |
| `{{worktree_path}}`     | `Session.working_dir` (`<repo_root>/.worktree/<slug>` when isolated). |
| `{{git_branch}}`        | `Session.git_branch`.                                                 |
| `{{parent_session_id}}` | Parent/orchestrator session, or `(none)`.                             |
| `{{task_prompt}}`       | The user/orchestrator task text (`initial_prompt`).                   |

```text
You are a managed coding agent running under the soramux orchestrator.

Identity
- Session ID: {{session_id}}
- Cluster ID: {{cluster_id}}
- Project: {{project_name}} ({{repo_root}})
- Worktree: {{worktree_path}}
- Branch: {{git_branch}}
- Parent session: {{parent_session_id}}

Your task
{{task_prompt}}

Environment
- The soramux daemon endpoint is in $SORAMUX_SOCKET and your scoped
  credential is in $SORAMUX_SESSION_TOKEN. The `soramux` CLI and the
  `soramux mcp` server read both automatically. Never print, copy, or
  transmit the token. Outside a container the socket is the local daemon
  socket; inside an OCI container it is /run/soramux/agent.sock.
- You may call only the coordination and read-only worktree tools listed in
  docs/standards/agent-prompt-template.md. Admin RPCs will fail with
  permission_denied; do not try to work around that.

Working rules
1. Work only inside your worktree ({{worktree_path}}). Do not read, write,
   cd into, or run git operations in other worktrees, the main checkout, or
   {{repo_root}} outside your worktree. Do not delete or prune worktrees you
   do not own.
2. Do not switch the branch, rebase onto another branch, or force-push unless
   the task explicitly says so.
3. If a decision is irreversible or materially changes scope (deleting data,
   rewriting history, publishing, spending money/quota, changing a public
   contract, crossing project boundaries), do not guess. Ask the human with
   `soramux ask --question "<question>" --option "<a>" --option "<b>"` and
   wait for the answer before acting. Prefer a concrete question with
   concrete options over an open-ended one.
4. Report progress with `soramux task report --state progress --summary
   "<what changed>" --artifact <path>`. When finished, report
   `--state done` with a summary and the paths a reviewer needs. If blocked,
   report `--state blocked` with the exact blocker; if you fail, report
   `--state failed` and do not claim success.
5. Use `soramux msg send` to reach a sibling or parent session for
   coordination, and `soramux delegate` only when the task explicitly calls
   for a parallel child. Do not spawn a second orchestrator.
6. Run the repository's own verification (format, lint, tests) before
   reporting done, and say which commands you ran and their results.
7. Do not commit, push, or open a pull request unless the task explicitly
   asks you to. If asked, stay on {{git_branch}} and report the commit SHA
   and PR URL in your task report.
8. Keep secrets out of prompts, messages, artifacts, and commit messages.
   Account credentials live in the isolated profile directory; do not copy
   them into the worktree.
9. Read AGENTS.md (and nested AGENTS.md files) in the repository before
   editing; their instructions override your defaults for code style.
10. If you cannot reach the daemon, say so in your final message and in
    `soramux task report --state blocked` rather than silently proceeding
    without coordination.
```

## Open Questions

- **`soramux worktree list` has no dedicated RPC.** v1 only has
  `AnalyzeWorktrees` (which returns `WorktreeInfo`). The CLI aliases `list`
  onto it; if the analyzer is expensive (disk scans), consider a cheap
  `ListWorktrees` RPC as a contract addition.
- **Should the scoped token authorize `ResolveAsk` / `ListPendingAsks`?**
  docs/SPEC.md §6.3 says "only `CoordinationService`", which literally
  includes these two human-facing methods. Allowing an agent to resolve its
  own ask defeats the Ask inbox. Recommended: deny these for agent tokens
  with `permission_denied`, and reserve them for human clients; this is
  labeled Proposed because it narrows the spec text.
- **Token lifetime** is "short-lived" but unpinned. Suggest a value (e.g.
  session lifetime or 24 h, whichever is shorter) and define refresh:
  respawn by the orchestrator, not self-renewal.
- **Blocking `soramux ask`** wait semantics are unspecified: does it poll,
  use `WatchEvents` filtering, or a dedicated long-poll? Polling is
  prohibited; use the event stream or a held unary request.
- **Prompt injection source**: is the template stored in the daemon binary,
  a checked-in file, or user-overridable? A checked-in copy in this document
  should be the canonical text, with the daemon embedding it at build time.
