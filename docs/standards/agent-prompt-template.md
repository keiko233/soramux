# Agent Prompt Template and CLI/MCP Contract

> Status: Draft (Phase 1 scaffolding) · Canonical source: docs/SPEC.md §6.3, §5.5, §3.3

This document defines the contract between `soramuxd` and a **managed agent**
(the coding CLI it spawns: Claude Code, Codex, Antigravity, OpenCode, Cursor, or
a custom command). It covers three things:

1. the environment the daemon injects into the agent process,
2. the `soramux` CLI and stdio MCP surface the agent is allowed to use, mapped
   to the canonical RPCs,
3. the exact prompt text injected when
   `CreateSessionRequest.inject_orchestrator_prompt = true`.

The `.proto` files in `proto/soramux/v1/` are authoritative for wire types.
This document is authoritative for what the agent is told and allowed to do.

## Injected environment

Every managed agent process receives these variables (host and container
modes):

| Variable                | Meaning                                                                                                                                                                                     |
| :---------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `SORAMUX_SOCKET`        | Path to the daemon endpoint. Host: the UDS/Named Pipe from docs/SPEC.md §6.1. Inside an OCI container: `/run/soramux/agent.sock` (the per-session restricted proxy mounted by `OciDriver`). |
| `SORAMUX_SESSION_TOKEN` | Short-lived **HMAC-SHA256** token scoped to exactly `(cluster_id, session_id)`. Treat as a secret.                                                                                          |
| `SORAMUX_SESSION_ID`    | The agent's own `session_id` (UUIDv7).                                                                                                                                                      |
| `SORAMUX_CLUSTER_ID`    | The cluster hosting the session (`"local"` by default).                                                                                                                                     |

Rules for the daemon:

- The token is minted per spawn, is short-lived, and is never written to
  session metadata, logs, `DaemonEvent`s, or the SQLite `sessions` row.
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

Tool delivery depends on the session's `AgentTransport` (ADR 0006):

- **ACP sessions** receive the same tools by having `soramux mcp` listed in
  the ACP `session/new` `mcpServers`, so the tool→RPC mapping below is the
  authoritative contract for both delivery paths.
- **PTY-only providers** rely on the CLI (`$PATH`-visible `soramux`) plus the
  injected prompt below.

The injected prompt is a supplement in ACP sessions and the sole instruction
channel in legacy explicit `AGENT_TRANSPORT_PTY` sessions; the token scope is
identical in both. Standalone `AGENT_TRANSPORT_TERMINAL` sessions reject
`initial_prompt`/`inject_orchestrator_prompt` and mint no session token, so they
never receive the injected prompt (ADR 0010 §5.1).

### CLI → RPC mapping

| Command                                                                                                                                                                                     | RPC                                                               | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :---------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `soramux ask --session <id> --question <text> [--option ...] [--blocking]`                                                                                                                  | `CoordinationService.AskHuman`                                    | Default behavior is non-blocking: prints `ask_id` and returns; the human answers in the Ask Inbox. `--blocking` holds the call open until `ResolveAsk` and prints `AskRequest.resolution`.                                                                                                                                                                                                                                                                                                                                                                                       |
| `soramux msg send --to-session <id> [--to-cluster <id>] --body <text> [--artifact <path> ...]`                                                                                              | `CoordinationService.SendMessage`                                 | `from_session_id` comes from `$SORAMUX_SESSION_ID`; the token scope prevents spoofing another sender.                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `soramux msg list [--session <id>] [--limit <n>]`                                                                                                                                           | `CoordinationService.ListMessages`                                | Defaults to the caller's session.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `soramux task report --state progress\|done\|blocked\|failed --summary <text> [--artifact <path> ...]`                                                                                      | `CoordinationService.ReportTaskStatus`                            | Emits `DaemonEvent.task_reported` to the parent/orchestrator.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `soramux delegate --prompt <text> [--provider-id <provider_id>] [--provider <enum>] [--profile ...] [--runtime ...] [--project <id>] [--target-cluster <id>] [--worktree]`                  | `CoordinationService.DelegateTask`                                | `parent_session_id` comes from `$SORAMUX_SESSION_ID`. Effective child agent follows ADR 0010 §6: explicit `provider_id` (e.g. `claude_code`, `registry:<id>`, `custom:<slug>`) takes precedence over `provider` and is never overridden by `parent.provider`; if neither is set, the child inherits the parent's `provider_id`/`provider` (including across clusters). The parent's `profile_id` is inherited only when the effective child `provider_id` matches the parent's. Returns the child `session_id`. `soramux_delegate_task` exposes the same `provider_id` argument. |
| `soramux session create [--project <id>] [--provider-id <provider_id>] [--provider <enum>] [--transport acp\|terminal\|pty] [--profile ...] [--runtime ...] [--worktree] [--prompt <text>]` | `SessionService.CreateSession`                                    | Operator-only convenience wrapper for `CreateSession`; `--transport terminal` creates a standalone operator shell, `--transport pty` is the deprecated raw-TUI opt-in, and `--provider-id terminal` works with `UNSPECIFIED`.                                                                                                                                                                                                                                                                                                                                                    |
| `soramux session attach [<session_id>] [--agent-tui]`                                                                                                                                       | `/ws/pty` binary frames                                           | Operator-only terminal attach. Connects with `PTY_KIND_TERMINAL` by default on every session transport; `--agent-tui` selects `PTY_KIND_AGENT` for a legacy `AGENT_TRANSPORT_PTY` session.                                                                                                                                                                                                                                                                                                                                                                                       |
| `soramux agents list [--provider-id <id>] [--provider <enum>]`                                                                                                                              | `ClusterService.ListAgentCapabilities` / `GetProfileCapabilities` | Shows `provider_id`, resolution source, default transport, ACP/CLI availability, and `install_hint`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `soramux agents reload`                                                                                                                                                                     | `ClusterService.ReloadAgentConfig`                                | Operator-only; reloads read-only `<data_dir>/agents.toml` and returns the refreshed catalog.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `soramux agents install <agent> [--version <v>] [--allow-unverified]`                                                                                                                       | `ClusterService.InstallAgentAdapter` + `WatchEvents`              | Starts the async install and follows `adapter_install_updated` until `COMPLETED`/`FAILED`. Operator-only; `--allow-unverified` is required only when the archive omits a SHA-256.                                                                                                                                                                                                                                                                                                                                                                                                |
| `soramux agents registry sync` / `registry list [--query <text>]`                                                                                                                           | `ClusterService.SyncAcpRegistry` / `ListAcpRegistry`              | Operator-only explicit registry fetch and cached catalog view.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `soramux agents custom upsert …` / `custom remove <slug>`                                                                                                                                   | `ClusterService.UpsertCustomAgent` / `RemoveCustomAgent`          | Operator-only SQLite-backed `custom:<slug>` management (`transport = acp\|terminal`); slugs defined in `agents.toml` are read-only.                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `soramux worktree list --project <id>`                                                                                                                                                      | `WorkspaceService.AnalyzeWorktrees`                               | v1 has no dedicated list-worktrees RPC; `AnalyzeWorktrees` returns `WorktreeInfo[]`. See Open Questions.                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `soramux worktree analyze --project <id>`                                                                                                                                                   | `WorkspaceService.AnalyzeWorktrees`                               | Same response; the CLI chooses which fields to render (disk, dirty, unmerged, orphans).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `soramux worktree prune --project <id> [--dry-run\|--apply] [--include-dirty]`                                                                                                              | `WorkspaceService.PruneWorktrees`                                 | `--dry-run` is the default; `--apply` sets `dry_run = false`. Dirty worktrees are never removed unless `--include-dirty`.                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `soramux worktree lock <slug> [--reason <text>]`                                                                                                                                            | `WorkspaceService.LockWorktree`                                   | Prevents prune/cleanup of the worktree.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `soramux worktree unlock <slug>`                                                                                                                                                            | `WorkspaceService.UnlockWorktree`                                 |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `soramux mcp`                                                                                                                                                                               | none (stdio server)                                               | Speaks MCP over stdio and proxies the tools below to the daemon using the env-provided socket/token. It never opens a network listener.                                                                                                                                                                                                                                                                                                                                                                                                                                          |

In ACP sessions the daemon lists `soramux mcp` in `session/new` `mcpServers` when it knows
the CLI binary (`soramuxd --mcp-command <path>`, or a `soramux` next to the `soramuxd`
executable); the server entry carries the four variables above as its `env`.

Human-only commands (`soramux ask resolve`, session admin, account admin,
project registration) exist for operators but are **out of scope** for the
scoped agent token; an agent invoking them gets `permission_denied`.

### MCP tool → RPC mapping

`soramux mcp` exposes a small, stable tool set. Tool names are prefixed
`soramux_` to avoid collisions with the agent's own tools.

| MCP tool                                                                | RPC                                    |
| :---------------------------------------------------------------------- | :------------------------------------- |
| `soramux_ask_human`                                                     | `CoordinationService.AskHuman`         |
| `soramux_send_message`                                                  | `CoordinationService.SendMessage`      |
| `soramux_list_messages`                                                 | `CoordinationService.ListMessages`     |
| `soramux_report_task_status`                                            | `CoordinationService.ReportTaskStatus` |
| `soramux_delegate_task` (`prompt`, optional `provider_id` / `provider`) | `CoordinationService.DelegateTask`     |
| `soramux_worktree_list`                                                 | `WorkspaceService.AnalyzeWorktrees`    |
| `soramux_worktree_analyze`                                              | `WorkspaceService.AnalyzeWorktrees`    |
| `soramux_worktree_prune`                                                | `WorkspaceService.PruneWorktrees`      |
| `soramux_worktree_lock`                                                 | `WorkspaceService.LockWorktree`        |
| `soramux_worktree_unlock`                                               | `WorkspaceService.UnlockWorktree`      |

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
  `ReportTaskStatus`, plus `AnalyzeWorktrees` / `PruneWorktrees` for the
  agent's own project and the read-only `WorkspaceService` calls
  (`ListDirectory`, `ReadFile`, `GetGitDiff`, `GetPrStatus`) scoped to its
  own session's working directory.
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

## Injected prompt template

The daemon injects the block below (verbatim, with placeholders substituted)
as the session's system/first instruction when
`inject_orchestrator_prompt = true`. It is advisory text, not a security
boundary; the token scope above is the boundary.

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
