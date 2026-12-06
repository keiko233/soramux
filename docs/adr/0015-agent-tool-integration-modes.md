# ADR 0015: Explicit Multi-Mode Agent Tool Integration (`MCP`, `Skill + CLI`, `Prompt + CLI`, `Hybrid`)

## Context

`soramux` exposes three families of capabilities to managed and standalone coding agents:

1. **Multi-agent coordination**: capability discovery (`orchestrator_capabilities`), subagent delegation (`delegate_task`, `task_status`, `task_cancel`, `list_subagents`), independent top-level session orchestration (`session_launch/list/read/send/cancel`), and inter-agent messaging (`send_message`, `list_messages`).
2. **Blocking & reactive task primitives ("block tasks")**: human-in-the-loop questions (`ask_human(blocking=true)`), synchronous child waits (`delegate_task(mode="wait")`), blocked-state reporting (`report_task_status(state="blocked")`), and async delegation paired with reactive parent wakeup.
3. **Backend & workspace operations**: `.worktree/` analysis, pruning, locking, and future project/cluster backend tooling.

Today, tool delivery into agents is implicit, monolithic, and broken on several real-world paths:

- `SessionActor::mcp_servers()` unconditionally injects `soramux mcp` with all 19 tools into every ACP `session/new` call — inflating context windows even for short-lived `Worker` subagents or simple coding sessions, and providing no escape hatch when an ACP adapter has buggy or absent `mcpServers` support.
- Blocking asks (`crates/soramux-cli/src/ask.rs`) currently subscribe to `SessionService.WatchEvents`, which is denied to scoped agent tokens (`permission_denied`), even though `CoordinationActor` already supports server-side blocking unary `AskHuman(blocking=true)`. Non-blocking or timed-out asks also have no delivery path back to the agent once resolved.
- `CreateSessionRequest.inject_orchestrator_prompt` is a single boolean that prepends a large static prompt onto the first user message (`initial_text()`), never uses the native ACP v1 `SystemPrompt` field (`agent-client-protocol-schema` 1.22), ignores active tool transport, and is not wired for empty-`initial_prompt` sessions.
- `soramux` ships no Agent Skills (`SKILL.md`) packages, despite Claude Code, Codex CLI, Antigravity, OpenCode, and Cursor adopting the open Agent Skills progressive-disclosure standard.
- Operators cannot inspect, choose, override, or install the best integration setup per provider/profile, nor guard against provider constraints such as Codex's Landlock/Seatbelt sandbox blocking Unix domain socket `connect()` calls to `$SORAMUX_SOCKET`.

The full architecture, verified provider matrix, primer delivery truth table, block-task semantics, container handling, security invariants, and phased delivery plan are specified in [docs/architecture/agent-tool-integration.md](../architecture/agent-tool-integration.md). `docs/adr/README.md` requires an ADR for all protobuf contract changes.

## Decision

We will replace implicit tool injection with an explicit, inspectable, per-provider and per-session **Agent Tool Integration** subsystem modeled around two orthogonal layers (Execution Channel × Discovery/Guidance Channel) exposed as five explicit modes plus automatic provider-recommended resolution:

1. **Additive Protobuf Contract (`proto/soramux/v1/{common,account,session}.proto`):**
   - Add `ToolIntegrationMode` (`UNSPECIFIED`, `HYBRID`, `MCP`, `SKILL_CLI`, `PROMPT_CLI`, `DISABLED`) and `McpSurface` (`UNSPECIFIED`, `ALL`, `CORE`, `DEFERRED`) to `common.proto`.
   - Extend `AccountProfile` (`tool_integration_mode = 17`, `mcp_surface = 18`), `CreateAccountProfileRequest` (`12`, `13`), and `UpdateAccountProfileRequest` (`optional` `13`, `14`) in `account.proto`.
   - Add typed `IntegrationScope`, `IntegrationAction`, `IntegrationArtifactKind`, `IntegrationArtifactState`, `IntegrationArtifactStatus`, and `ProviderIntegrationStatus` plus operator-only `AccountService.GetProviderIntegration` and `AccountService.ApplyProviderIntegration` RPCs (automatically denied to scoped agent tokens by `soramux_core::auth::is_procedure_allowed_for_agent`).
   - Extend `Session` (`tool_integration_mode = 25`, `effective_tool_integration_mode = 26`, `integration_warnings = 27`) and `CreateSessionRequest` (`tool_integration_mode = 22`) in `session.proto`, preserving full backward compatibility with `CreateSessionRequest.inject_orchestrator_prompt = 12`.
2. **Per-Provider Recommended Defaults & Precedence:**
   - Effective mode resolves strictly in order: `CreateSessionRequest.tool_integration_mode` → `AccountProfile.tool_integration_mode` → `agents.toml` per-provider/custom-agent override → `[integration].default_mode` → built-in provider recommendation, followed by transport/runtime feasibility checks with explicit `integration_warnings`.
   - Built-in recommended defaults:
     - **Claude Code (`claude_code`)**: `HYBRID` (`McpSurface::CORE` + managed `SKILL.md` + native ACP `SystemPrompt` / primer).
     - **Codex CLI (`codex`)**: `MCP` with `McpSurface::DEFERRED` (avoids Codex Landlock/Seatbelt `connect()` restrictions on `$SORAMUX_SOCKET` while staying within the lean tool-schema budget via `soramux_tool_search` / `soramux_tool_call`).
     - **Antigravity (`antigravity`)**: `HYBRID` (`McpSurface::CORE` + managed `SKILL.md` under `<gemini_dir>/config/skills/` + primer; skips auto-install with a warning if the profile points directly at host `~/.gemini`).
     - **OpenCode (`opencode`)**: `HYBRID` (`McpSurface::CORE` + managed `SKILL.md` under `$XDG_CONFIG_HOME/opencode/skills/` + primer, fixing the pre-existing `profile_home.rs` OpenCode nesting path).
     - **Cursor Agent (`cursor`)**: `PROMPT_CLI` by default (honest default because `acp_command` is `None` in `DEFAULT_AGENTS` and `cursor-agent` reads `~/.cursor/skills` relative to `HOME`; upgrades to `SKILL_CLI` when host skills are explicitly installed or `HYBRID`/`MCP` when ACP is configured).
     - **Registry / Custom ACP (`registry:*`, `custom:*` with ACP)**: `MCP` (`McpSurface::ALL` by default, degrading cleanly to `PROMPT_CLI` when `mcp_command` is absent).
     - **Legacy PTY (`AGENT_TRANSPORT_PTY`)**: `PROMPT_CLI`.
     - **Standalone Terminal (`AGENT_TRANSPORT_TERMINAL`)**: always `DISABLED` (non-overridable, ADR 0010 §5.1).
3. **Role-Tiered & Deferred MCP Server, Native ACP `SystemPrompt`, and Block-Task Fixes (`soramux-cli`, `soramux-runtime`, `soramux-daemon`):**
   - **MCP Tier & Surface**: `soramux mcp` accepts `--tier full|worker` (`SORAMUX_MCP_TIER`), `--surface all|core|deferred` (`SORAMUX_MCP_SURFACE`), and `--caller-depth <0|1|2>` (`SORAMUX_CALLER_DEPTH`) while keeping ACP `McpServerStdio.args = ["mcp"]`. Implemented cleanly on `rmcp 3.12` using instance-owned `tool_router` + `full_router` (`#[tool_handler(router = self.tool_router)]` + `remove_route`). Tier/depth shapes context only; `CoordinationActor` remains the authority boundary.
   - **Fix Blocking Asks & Timeout Wakeup**: Replace `WatchEvents` in `crates/soramux-cli/src/ask.rs` with the daemon's server-side blocking unary `AskHuman(blocking = true, wait_timeout_ms)` RPC. The timeout (`tokio::time::timeout`) executes inside the ConnectRPC handler (`crates/soramux-daemon/src/rpc/coordination.rs`), never inside `CoordinationActor` (avoiding actor-mailbox stalls). In `CoordinationActor::announce()`, whenever a `QUESTION` ask is resolved with zero live waiters (non-blocking ask, timed-out waiter, or cancelled MCP call), queue a reactive `[human answered ask ...]` wakeup into the owning ACP session's `pending_wakeups` queue.
   - **Bounded MCP Blocking + Heartbeats + Cancellation**: Cap server-side blocking MCP calls (`soramux_ask_human(blocking=true)`, `soramux_delegate_task(mode="wait")`) at `SORAMUX_MCP_BLOCK_TIMEOUT_SECS` (default `45s`; numeric values clamped to `1..=45`, non-numeric values rejected) with a client-side backstop at `server_timeout + 5s` (`50s`, safely below Codex's ~60s MCP client timeout) so the daemon returns `AskRequest { ask_id, resolved: false }` cleanly before the client aborts; emit `15s` `notifications/progress` heartbeats via `RequestContext<RoleServer>` when `progressToken` is present; `tokio::select!` on `CancellationToken::cancelled()` so `notifications/cancelled` terminates the handler cleanly.
   - **Native ACP v1 `SystemPrompt`**: Use the official `agent-client-protocol-schema` v1 `SystemPrompt { mode: Append, content }` on `NewSessionRequest` and `LoadSessionRequest` whenever `InitializeResponse.agent_capabilities.session_capabilities.system_prompt.is_some()` and `!config.probe_only` (ADR 0006 compliant — zero hand-rolled `_meta` hacks). Fall back to the first-turn primer according to an explicit truth table, tracked via dedicated `SessionStore::{get,set}_primer_delivered` (kept out of `upsert_session`), and re-applied cleanly on `SwitchSessionAccount`.
   - **Fail-Closed CLI Auth**: Add `SORAMUX_MANAGED_AGENT=1` in all non-Terminal managed agent environments (including `DISABLED` mode, which keeps only `SORAMUX_MANAGED_AGENT=1` and strips all other `SORAMUX_*` vars plus `<data_dir>/bin` from `PATH`; standalone `AGENT_TRANSPORT_TERMINAL` remains unmarked for human operators). `soramux-cli` fails closed with `unauthenticated` (existing exit code `3`) whenever `SORAMUX_MANAGED_AGENT=1` or `SORAMUX_SESSION_ID` is set without `SORAMUX_SESSION_TOKEN`, preventing accidental privilege escalation to the anonymous OS-operator socket if a shell strips `*TOKEN*` env vars. (Note: on `RUNTIME_KIND_HOST`, same-UID processes still share OS privileges; untrusted workloads require container isolation.)
   - **CLI Ergonomics**: Add `--input-json <JSON|->`, `SORAMUX_OUTPUT=json`, `soramux ask --timeout-secs <N>`, and `soramux integrate {status, install, uninstall, doctor}`.
4. **Safe Skill Materialization, Container Portability & Host-Scope Boundaries (`soramux-runtime`):**
   - Materialize managed skills (`soramux-orchestration`, `soramux-tasks`, `soramux-worktree`) by **copying** (~15 KiB pure Markdown, atomic temp-dir + rename + `.soramux-managed.json`) into the profile's isolated skill directory rather than symlinking into `<data_dir>/skills/` — ensuring full portability across Linux, macOS, Windows, OCI containers, and Apple Container microVMs without dangling symlinks.
   - Upgrade `prepare_isolated_profile_dir` (ADR 0012) with **merge-directory projection** using separate `host_skill_subdir` / `isolated_skill_subdir` per provider, serialized per profile, walking every intermediate directory from `isolated_config_dir` to the target skill directory (replacing any legacy symlink such as `.gemini`, `.gemini/config`, `opencode`, or `skills` via `remove_file` — never `remove_dir_all` — and rebuilding it as a real merge directory), verifying every resolved ancestor stays strictly inside `isolated_config_dir` and outside every host provider home, and **strictly refusing auto-writes** whenever `isolated_config_dir` equals or overlaps/nests with `provider_home_dir` or host home.
   - **Host scope (`scope = HOST`) in v1 installs Skills ONLY** — static host-scope MCP config editing is explicitly deferred because standalone host sessions lack `SORAMUX_SESSION_ID` / `SORAMUX_SESSION_TOKEN` and symlinked `config.toml` files (e.g., Codex) would inject duplicate unauthenticated MCP servers into managed sessions.
   - Provide `<data_dir>/bin/soramux` shim prepended to host child `PATH` (and prepend `SORAMUX_OCI_MCP_COMMAND`'s parent dir in containers).
5. **Storage & Settings UI:**
   - Add SQLite migration `0010_tool_integration_modes.sql` using `INTEGER` enum columns (matching `sessions.runtime_mode` in migration `0007`) plus `sessions.integration_warnings_json` (updated in `upsert_session`'s `ON CONFLICT` clause) and `sessions.primer_delivered` (managed exclusively via dedicated `SessionStore::{get,set}_primer_delivered` methods, kept out of `upsert_session` so session updates never reset it).
   - Expose **Tool Integration** controls in Settings → Agent Providers (`ProviderDetailPanel`), keeping the primary workspace minimal (`AGENTS.md` Rule 8).

## Alternatives considered

1. **Standardize on MCP-only across every agent.**
   - _Why it lost:_ Fails on non-ACP / legacy PTY agents and unverified-ACP providers (Cursor), cannot deliver progressive-disclosure multi-step playbooks as cleanly as `SKILL.md`, and offers no fallback if an upstream ACP adapter ships an `mcpServers` regression.
2. **Standardize on Skill + CLI only across every agent (drop MCP).**
   - _Why it lost:_ Fails under Codex's default Landlock/Seatbelt sandbox (which blocks `connect()` to `$SORAMUX_SOCKET`), causes repeated `execute` approval prompts in `auto-accept-edits` mode (naive shell prefix allowlisting is unsafe against command chaining), and is less reliable for structured multiline delegation payloads.
3. **Install static MCP config into host provider homes (`~/.codex/config.toml`, `~/.claude.json`) in v1.**
   - _Why it lost:_ Standalone host agents have no scoped `SORAMUX_SESSION_ID` / `SORAMUX_SESSION_TOKEN`, falling back to operator authority would violate least privilege, and symlinked host configs (`~/.codex/config.toml`) would leak duplicate broken MCP servers into managed sessions. Deferring host-scope MCP keeps v1 safe and clean.
4. **Hand-roll `_meta.systemPrompt` instead of native ACP v1 `SystemPrompt`.**
   - _Why it lost:_ `agent-client-protocol-schema` 1.22 already ships native `SystemPrompt` gated by `sessionCapabilities.systemPrompt`. Bypassing the official SDK violates ADR 0006.

## Consequences

- **Positive:**
  - Every provider receives a verified, sandbox-aware, token-efficient default out of the box, with explicit per-profile and per-session override controls.
  - Fixes the pre-existing broken agent blocking-ask path (`WatchEvents` `permission_denied`), prevents accidental missing-token CLI fallback to the operator socket, and fixes OpenCode isolated skill nesting.
  - Upfront MCP schema footprint drops dramatically for idle turns and `Worker` subagents (enforced by a schema-size budget test).
  - Container runtimes (`OciDriver`, `AppleContainerDriver`) receive portable copied skills with zero dangling host symlinks.
- **Negative / Obligations:**
  - Adds a bundled skill asset set and profile/host skill manager that must stay synchronized with `soramux` CLI flags and MCP tool names (enforced by unit tests).
  - Merge-directory projection changes two host-skill behaviors for isolated profiles: newly added host skills appear on the next profile prepare, and skills created by an agent inside an isolated session stay isolated rather than mutating the host directory.
  - Requires keeping `docs/SPEC.md`, `docs/standards/agent-prompt-template.md`, `docs/protocols/acp-integration.md`, and `docs/architecture/storage-hybrid.md` synchronized in Slice 5.

## Status

`Accepted` — extends [ADR 0006](./0006-acp-native-agent-integration.md), [ADR 0010](./0010-acp-provider-resolution-and-terminal-mode.md), [ADR 0011](./0011-t3code-ux-quota-and-orchestration.md), and [ADR 0012](./0012-provider-instances-and-account-management.md).

### Implementation notes (shipped deviations)

- **Codex skills path caveat**: Codex scans both `$CODEX_HOME/skills` and `$HOME/.agents/skills`; the latter is not relocated by `CODEX_HOME`. Managed host-scope installs therefore go to `~/.codex/skills`, and `~/.agents/skills` remains a manual operator path documented in the provider matrix (§3.1).
- **`soramux_report_task_status.state`** stays a validated string (`progress` / `done` / `blocked` / `failed`) at the MCP boundary; the proto `TaskState` enum is applied after validation.
- **`soramux integrate doctor`** exits `7` (`FailedPrecondition`) when blocking/corrective findings exist (outdated/missing/unmanaged artifacts); advisory warnings alone exit `0`.
- **`--json=false`** must use the `=` form because a bare `--json false` would parse `false` as a positional argument.

## Date

`2026-12-06`
