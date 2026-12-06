# Agent Tool Integration Architecture (`MCP`, `Skill + CLI`, `Prompt + CLI`, `Hybrid`)

> Status: Accepted · Decision: [ADR 0015](../adr/0015-agent-tool-integration-modes.md) · Related: [ADR 0006](../adr/0006-acp-native-agent-integration.md), [ADR 0010](../adr/0010-acp-provider-resolution-and-terminal-mode.md), [ADR 0011](../adr/0011-t3code-ux-quota-and-orchestration.md), [ADR 0012](../adr/0012-provider-instances-and-account-management.md), [agent-prompt-template.md](../standards/agent-prompt-template.md)

## 1. Goals & Problem Statement

`soramux` exposes three families of runtime tooling to coding agents:

1. **Multi-agent orchestration**: `orchestrator_capabilities`, `delegate_task`, `task_status`, `task_cancel`, `list_subagents`, independent top-level session management (`session_launch/list/read/send/cancel`), and inter-agent messaging (`send_message`, `list_messages`).
2. **Blocking & reactive task primitives ("block tasks")**: human-in-the-loop questions (`ask_human(blocking=true)`), synchronous child waits (`delegate_task(mode="wait", timeout_ms=...)`), blocked-state reporting (`report_task_status(state="blocked")`), and async delegation paired with reactive parent wakeup.
3. **Backend & workspace operations**: `.worktree/` analysis, pruning, locking/unlocking, and future project/cluster backend tooling.

### Current Gaps Addressed by This Refactor

| Current Gap                                                           | Real-World Impact                                                                                                                                                                                                                                                                           |
| :-------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Unconditional 19-tool MCP injection** (`SessionActor::mcp_servers`) | Every ACP session pays full upfront schema overhead even for simple edits or narrow `Worker` subagents; adapters without reliable `mcpServers` have no structured alternative.                                                                                                              |
| **Broken agent blocking-ask path** (`soramux-cli/src/ask.rs`)         | `ask_and_wait` subscribes to `SessionService.WatchEvents`, which is denied (`permission_denied`) to scoped agent tokens; non-blocking or timed-out asks never deliver the human's reply back to the agent.                                                                                  |
| **Missing-token CLI privilege escalation** (`soramux-cli/src/lib.rs`) | Local UDS requests without `Authorization` are treated as the OS-authenticated operator (`rpc/mod.rs:285`). If an agent shell strips `SORAMUX_SESSION_TOKEN` (e.g., `*TOKEN*` env filters), invoking `soramux` silently escalates to operator authority.                                    |
| **No Agent Skills (`SKILL.md`) integration**                          | Misses the open `agentskills.io` progressive-disclosure standard supported across Claude Code, Codex, Antigravity, OpenCode, and Cursor.                                                                                                                                                    |
| **Monolithic prompt injection** (`inject_orchestrator_prompt`)        | Prepends static text to `initial_text()`, ignores ACP v1 native `SystemPrompt`, ignores empty-`initial_prompt` sessions, and never adapts to MCP vs CLI mode.                                                                                                                               |
| **Provider sandbox & path mismatches**                                | Codex's Landlock/Seatbelt sandbox blocks `connect()` to `$SORAMUX_SOCKET`; OpenCode's host `~/.config/opencode` vs `$XDG_CONFIG_HOME/opencode` nesting is mismatched in `profile_home.rs`; direct host-home profiles (`isolated_config_dir == provider_home_dir`) risk mutating user homes. |

### Non-Negotiable Design Invariants

1. **Zero repository pollution**: Never write `.agents/skills/` or `.mcp.json` into a user's git repository/worktree automatically.
2. **Never silently mutate host homes**: Managed profile operations MUST detect when `isolated_config_dir` equals or overlaps/nests with `provider_home_dir` or the user's host provider home and skip auto-writes with an `integration_warning`. Host-home writes happen **only** via explicit operator `scope = HOST` actions.
3. **Zero secrets or session IDs on disk**: Profile artifacts are 100% session-agnostic and concurrency-safe. `SORAMUX_SOCKET`, `SORAMUX_SESSION_TOKEN`, `SORAMUX_SESSION_ID`, `SORAMUX_CLUSTER_ID`, and `SORAMUX_MANAGED_AGENT=1` live exclusively in process/MCP env.
4. **Fail-closed CLI authentication**: Whenever `SORAMUX_MANAGED_AGENT=1` or `SORAMUX_SESSION_ID` is present without a non-empty `SORAMUX_SESSION_TOKEN`, `soramux` MUST fail immediately with `unauthenticated` (existing shipped exit code `3`) and never fall back to an anonymous operator connection.
5. **Honest host-runtime threat model (applies to ALL modes)**: `SORAMUX_MANAGED_AGENT=1` prevents _accidental_ privilege escalation when a shell strips `*TOKEN*` env vars or in `DISABLED` mode. However, on `RUNTIME_KIND_HOST`, any process running as the same OS UID still shares host filesystem and socket privileges; **host runtime is never a security sandbox for untrusted code** — untrusted workloads MUST run inside `OciDriver` or `AppleContainerDriver`. In `TOOL_INTEGRATION_MODE_DISABLED` for non-Terminal sessions, `SessionActor` keeps `SORAMUX_MANAGED_AGENT=1` (non-secret marker), strips all other `SORAMUX_*` env vars (`SORAMUX_SOCKET`, `SORAMUX_SESSION_TOKEN`, `SORAMUX_SESSION_ID`, `SORAMUX_CLUSTER_ID`, `SORAMUX_OUTPUT`, `SORAMUX_MCP_*`, `SORAMUX_CALLER_DEPTH`), omits `<data_dir>/bin` from `PATH`, injects no MCP/prompt, and mints no session token. Standalone `AGENT_TRANSPORT_TERMINAL` sessions remain unmarked (human operator shells).
6. **Layering (`cargo xtask ledger`)**: Pure policy & bundled skill assets live in `soramux-core`; filesystem projection, installer, and ACP `SystemPrompt` live in `soramux-runtime`; persistence lives in `soramux-storage`; wiring lives in `soramux-daemon`; MCP server & `soramux integrate` live in `soramux-cli`.

---

## 2. Two Orthogonal Layers & Five Explicit Modes

```mermaid
flowchart LR
    subgraph Discovery["Knowledge / Discovery Layer"]
        S["Managed Agent Skills (SKILL.md)<br/>Progressive disclosure"]
        P1["Native ACP v1 SystemPrompt<br/>(sessionCapabilities.systemPrompt)"]
        P2["Compact First-Turn Primer<br/>(Universal fallback)"]
    end

    subgraph Execution["Tool Execution Layer"]
        M1["Lean Core MCP<br/>(3-6 core/blocking tools)"]
        M2["Deferred / Full MCP<br/>(core + tool_search/tool_call)"]
        CLI["soramux CLI (--json / --input-json)<br/>via <data_dir>/bin on PATH"]
    end

    subgraph Daemon["soramuxd (Scoped HMAC Token + UDS/Pipe)"]
        RPC["CoordinationService + WorkspaceService"]
    end

    S --> CLI
    P1 --> M1
    P1 --> CLI
    P2 --> M2
    P2 --> CLI
    M1 --> RPC
    M2 --> RPC
    CLI --> RPC
```

### 2.1 Explicit `ToolIntegrationMode` Definitions

| Proto Enum (`ToolIntegrationMode`)      | Config / CLI Slug | Execution Channel                                                                                                                                                                                     | Discovery / Guidance Channel                                                 | Target Schema Budget (verified by unit test)                 | Best For                                                                                          |
| :-------------------------------------- | :---------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------- | :----------------------------------------------------------- | :------------------------------------------------------------------------------------------------ |
| `TOOL_INTEGRATION_MODE_UNSPECIFIED` (0) | `auto`            | Resolves via precedence chain (§3.2)                                                                                                                                                                  | Same                                                                         | —                                                            | Default everywhere                                                                                |
| `TOOL_INTEGRATION_MODE_HYBRID` (1)      | `hybrid`          | **Lean Core MCP** (`--surface core`: 6 tools `full`, 3 `worker`) + **`soramux` CLI** for secondary/backend ops                                                                                        | **Managed `SKILL.md` bundle** (profile-level) + **Compact Primer**           | `<= 3 KiB` MCP schema JSON (`full`), `<= 1.5 KiB` (`worker`) | **Default for Claude Code, Antigravity, OpenCode**                                                |
| `TOOL_INTEGRATION_MODE_MCP` (2)         | `mcp`             | **MCP only** (`--surface deferred` or `--surface all`) via ACP `mcpServers`                                                                                                                           | **Compact Primer** referencing MCP tools                                     | `<= 4 KiB` (`deferred`), full 19-tool catalog (`all`)        | **Default for Codex** (`deferred`) and Registry/Custom ACP (`all`)                                |
| `TOOL_INTEGRATION_MODE_SKILL_CLI` (3)   | `skill-cli`       | **`soramux` CLI** on `$PATH` (`<data_dir>/bin/soramux`)                                                                                                                                               | **Managed `SKILL.md` bundle** + **Tiny Identity Primer**                     | `0 B` MCP schema                                             | Token-minimal workflows, bypassing buggy MCP adapters, or explicit host-skill Cursor setups       |
| `TOOL_INTEGRATION_MODE_PROMPT_CLI` (4)  | `prompt-cli`      | **`soramux` CLI** on `$PATH`                                                                                                                                                                          | **Prompt Append** (ACP `SystemPrompt` or first-turn CLI cheat-sheet + rules) | `0 B` MCP schema                                             | **100% universal baseline**; default for Cursor (until ACP/host skills configured) and legacy PTY |
| `TOOL_INTEGRATION_MODE_DISABLED` (5)    | `disabled`        | None (no `mcpServers`, no `<data_dir>/bin` on `PATH`, no session token minted; keeps only non-secret `SORAMUX_MANAGED_AGENT=1` marker on non-Terminal sessions and strips all other `SORAMUX_*` vars) | None (verbatim user prompt)                                                  | `0 B`                                                        | Solo coding, benchmarks, standalone `AGENT_TRANSPORT_TERMINAL`                                    |

### 2.2 Profile-Level Artifacts vs. Session-Level Overrides

Skills live on disk inside a profile's `isolated_config_dir`, whereas `CreateSessionRequest.tool_integration_mode` is per-session. To prevent races and broken concurrent sessions:

1. **Profile owns disk artifacts**: Managed skills are materialized/removed **only** according to the profile's own configured mode (`AccountProfile.tool_integration_mode` / `ApplyProviderIntegration`), serialized per `profile_id` via a per-profile async lock (`ProfileFsLocks`).
2. **Session owns per-process injection**: Per-session `CreateSessionRequest.tool_integration_mode` governs ACP `mcpServers`, ACP `SystemPrompt` / first-turn primer, `<data_dir>/bin` on `PATH`, and `SORAMUX_*` env vars — it **never** deletes profile skills out from under sibling sessions.
3. **Cross-mode coexistence semantics**:
   - If a session overrides mode to `DISABLED` or `PROMPT_CLI` on a profile whose configured mode is `HYBRID` or `SKILL_CLI`, profile-level `SKILL.md` files remain on disk for sibling sessions and may still be discovered by the agent (documented transparently; operators needing zero skill visibility use a dedicated `DISABLED` profile).
   - If a session overrides mode to `HYBRID` or `SKILL_CLI` on a profile whose configured mode does not install skills (and skills are not currently present), `SessionSupervisor` checks whether the profile is safe to auto-materialize (isolated, non-host-overlapping): if safe and `auto_install_profile_skills = true`, it materializes them under the profile lock; otherwise it degrades `HYBRID` → `MCP` / `SKILL_CLI` → `PROMPT_CLI` and records an `integration_warning`.

---

## 3. Verified Provider Capability Matrix & Resolution Precedence

### 3.1 Verified Per-Provider Configuration & Paths

Each built-in provider defines distinct `host_skill_subdir` (relative to `provider_home_dir`) and `isolated_skill_subdir` (relative to `isolated_config_dir`), verified against `crates/soramux-core/src/runtime.rs` and upstream provider docs:

| Provider (`provider_id`)                                      | Recommended Default | Default `McpSurface`       | Isolation Env / Flag (`runtime.rs`)                        | `provider_home_dir` Default | `host_skill_subdir` | `isolated_skill_subdir`                                                                                          | Rationale & Upstream Verification                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| :------------------------------------------------------------ | :------------------ | :------------------------- | :--------------------------------------------------------- | :-------------------------- | :------------------ | :--------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Claude Code** (`claude_code`)                               | **`HYBRID`**        | `CORE`                     | `CLAUDE_CONFIG_DIR=<isolated>`                             | `~/.claude`                 | `skills`            | `skills`                                                                                                         | Claude Code reads `$CLAUDE_CONFIG_DIR/skills/<name>/SKILL.md` (Anthropic docs), supports ACP `mcpServers` via `claude-agent-acp`, and supports `ENABLE_TOOL_SEARCH`. Keep `McpServerStdio.env` values strictly non-empty strings.                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| **Codex CLI** (`codex`)                                       | **`MCP`**           | `DEFERRED`                 | `CODEX_HOME=<isolated>`                                    | `~/.codex`                  | `skills`            | `skills`                                                                                                         | Codex's Linux Landlock/seccomp and macOS Seatbelt sandboxes deny `connect()` / network syscalls inside shell commands (depending on sandbox mode), blocking CLI access to `$SORAMUX_SOCKET`. Running `soramux mcp --surface deferred` via `codex-acp` runs outside the shell sandbox and exposes all 19 tools under the lean schema budget. If operator picks `SKILL_CLI`/`PROMPT_CLI` on Codex host runtime (unless `FULL_ACCESS`), emit an advisory warning. **Shipped caveat:** Codex also scans `$HOME/.agents/skills`, which `CODEX_HOME` does not relocate; host-scope installs target `~/.codex/skills` only, and `~/.agents/skills` stays a manual operator path. |
| **Antigravity** (`antigravity`)                               | **`HYBRID`**        | `CORE`                     | `--gemini-dir <gemini_dir> --app-data-dir antigravity-cli` | `~/.gemini`                 | `config/skills`     | `.gemini/config/skills` _(or `config/skills` if `isolated` ends with `.gemini`, subject to host-overlap guard!)_ | Per Antigravity Customization Guide (`agy-customizations/SKILL.md`), global customizations live under `<gemini_dir>/config/` with skills in `<gemini_dir>/config/skills/<name>/SKILL.md`. Note: if `isolated_config_dir` points directly at host `~/.gemini` (direct host-home import), auto-install skips with a warning and requires explicit `scope = HOST` consent (§5.2).                                                                                                                                                                                                                                                                                            |
| **OpenCode** (`opencode`)                                     | **`HYBRID`**        | `CORE`                     | `XDG_CONFIG_HOME=<isolated>`                               | `~/.config/opencode`        | `skills`            | `opencode/skills`                                                                                                | OpenCode reads `$XDG_CONFIG_HOME/opencode/skills/<name>/SKILL.md` (OpenCode docs), while `default_provider_home_rel_path` is `.config/opencode` (where host skills live at `skills/`). `profile_home.rs` is updated to project `~/.config/opencode/*` into `<isolated>/opencode/*` (fixing the pre-existing OpenCode nesting bug).                                                                                                                                                                                                                                                                                                                                        |
| **Cursor Agent** (`cursor`)                                   | **`PROMPT_CLI`**    | `CORE` (if ACP configured) | `XDG_*` (does not redirect `~/.cursor`)                    | `~/.cursor`                 | `skills`            | _(host-only until `HOME` isolation or ACP is configured)_                                                        | `DEFAULT_AGENTS` has `acp_command: None` for Cursor, and `cursor-agent` reads `~/.cursor/skills` relative to `HOME`. `PROMPT_CLI` works honestly out of the box over configured transport; operators who explicitly install `scope = HOST` skills can switch to `SKILL_CLI`, or `HYBRID`/`MCP` if they configure an ACP entrypoint.                                                                                                                                                                                                                                                                                                                                       |
| **Registry / Custom ACP** (`registry:*`, `custom:*` with ACP) | **`MCP`**           | `ALL`                      | `XDG_*` under `<isolated>/agents/<slug>/`                  | None                        | None                | Optional `skill_dir` from `[custom_agents.<slug>]` (default `skills`)                                            | Preserves ADR 0006 ACP-native contract and `acp_daemon_e2e`; degrades to `PROMPT_CLI` if `mcp_command` is absent.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| **Legacy PTY** (`AGENT_TRANSPORT_PTY`)                        | **`PROMPT_CLI`**    | N/A                        | Same as provider                                           | Same                        | Same                | Same                                                                                                             | No ACP `session/new` `mcpServers` channel in raw PTY.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| **Standalone Terminal** (`AGENT_TRANSPORT_TERMINAL`)          | **`DISABLED`**      | N/A                        | Optional profile isolation                                 | Same                        | N/A                 | N/A                                                                                                              | Non-overridable (ADR 0010 §5.1): explicit active mode rejected with `INVALID_ARGUMENT`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |

### 3.2 Precedence, Delegation & Degradation Rules

Pure resolution lives in `soramux_core::integration::resolve_tool_integration`:

1. **Transport hard gate**: `AGENT_TRANSPORT_TERMINAL` always resolves to `DISABLED`; requesting any other non-`UNSPECIFIED` mode fails with `INVALID_ARGUMENT`.
2. **Preference precedence** (first non-`UNSPECIFIED` wins):
   1. `CreateSessionRequest.tool_integration_mode`
   2. `AccountProfile.tool_integration_mode`
   3. `agents.toml` per-provider (`[providers.<id>].tool_integration_mode`) or custom-agent (`[custom_agents.<slug>].tool_integration_mode`) override
   4. `agents.toml` `[integration].default_mode`
   5. Built-in provider recommendation (`recommended_mode_for(provider_id, transport)`)
3. **Child sessions (`DelegateTask` & `LaunchSession`)**:
   - Both `DelegateTask` and `LaunchSession` resolve the child/launched session's mode from the **target** provider/profile precedence (they do **not** inherit the parent's provider-specific mode across providers, e.g., a Claude parent delegating to Codex gets Codex's `MCP (deferred)` default!).
   - _Delegated subagent safeguard_: For `DelegateTask` (`parent_session_id != ""`), if the target profile's default resolved to `DISABLED`, override to the target provider's built-in recommended mode with an `integration_warning` so the subagent can always report back via `report_task_status`.
4. **Runtime feasibility & explicit degradation** (never silent):
   - **WSL (`RUNTIME_KIND_WSL`)**: No per-session UDS proxy exists yet → degrade any active mode to `DISABLED` with warning `"WSL runtime does not yet expose a per-session soramux socket proxy; tool integration disabled"`.
   - **OCI / Apple Container without `SORAMUX_OCI_MCP_COMMAND`**: Neither `soramux mcp` nor `soramux` CLI is located inside the image → degrade to `DISABLED` with warning `"Configure SORAMUX_OCI_MCP_COMMAND to enable soramux tool integration inside containers"`.
   - **Host without resolved `mcp_command` (`soramux` binary)**: Degrade `MCP` / `HYBRID` → `PROMPT_CLI` (if `soramux` is on ambient `PATH`) or `DISABLED`, recording a warning.
   - **`AGENT_TRANSPORT_PTY` requesting `MCP` or `HYBRID`**: Dynamic ACP `mcpServers` is unavailable → degrade `HYBRID` → `SKILL_CLI` (when profile skills are available) or `PROMPT_CLI`; degrade `MCP` → `PROMPT_CLI`, recording a warning.
   - **Direct host-home profile requesting `SKILL_CLI` or `HYBRID` without host skills installed**: Auto-install refuses to touch host home (§5.2) → degrade `HYBRID` → `MCP`, `SKILL_CLI` → `PROMPT_CLI`, recording an actionable warning pointing to `soramux integrate install --scope host`.
   - **Codex + (`SKILL_CLI` or `PROMPT_CLI`) on Host (when `runtime_mode != FULL_ACCESS`)**: Allowed as requested, plus advisory warning: `"Codex shell sandbox may block Unix socket connect() to $SORAMUX_SOCKET; MCP (deferred) mode is recommended"`.

---

## 4. MCP Server Refactor, Block Tasks & Permission Safety

### 4.1 Role-Tiered & Deferred MCP Server (`soramux mcp` on `rmcp 3.12`)

`soramux mcp` accepts three orthogonal options (CLI flag overrides env var; ACP `McpServerStdio.args` stays `["mcp"]` and passes them via `env`):

- `--tier <full|worker>` / `SORAMUX_MCP_TIER` (default `full`)
  - Daemon sets `worker` iff `!session.parent_session_id.is_empty()` (`LaunchSession` creates top-level sessions with `parent_session_id == ""`, so they receive `full`).
- `--surface <all|core|deferred>` / `SORAMUX_MCP_SURFACE` (default `all`)
- `--caller-depth <0|1|2>` / `SORAMUX_CALLER_DEPTH` (default `0`, computed by `SessionSupervisor` from the parent chain)
  - Used only to decide whether a depth-1 `worker` in `deferred` mode may discover `soramux_delegate_task` on demand (while depth-2 workers cannot).
  - **Authority invariant:** `tier`, `surface`, and `caller_depth` in `soramux mcp` shape prompt/tool context **only** and grant zero authority — `CoordinationActor` and `soramux_core::auth` remain the sole security and depth (`MAX_DELEGATION_DEPTH = 2`) enforcement boundary.

| Tier × Surface                           | Eagerly Exposed Tools (`tools/list`)                                                                                                                                                                                                                                                                                                          | Secondary Tools (via `soramux_tool_search` / `soramux_tool_call` in `deferred`, or CLI in `HYBRID`)                                                                                                      |
| :--------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `full` × `all`                           | All 19 existing tools (backward-compatible bare `soramux mcp` default)                                                                                                                                                                                                                                                                        | None (all eager)                                                                                                                                                                                         |
| `full` × `core` _(HYBRID)_               | 6 tools: `soramux_orchestrator_capabilities`, `soramux_delegate_task`, `soramux_task_status`, `soramux_task_cancel`, `soramux_ask_human`, `soramux_report_task_status`                                                                                                                                                                        | CLI + `SKILL.md`                                                                                                                                                                                         |
| `full` × `deferred` _(Codex MCP)_        | Same 6 core tools + `soramux_tool_search` + `soramux_tool_call` (8 tools)                                                                                                                                                                                                                                                                     | All 13 secondary tools: `soramux_list_subagents`, `soramux_send_message`, `soramux_list_messages`, `soramux_session_{launch,list,read,send,cancel}`, `soramux_worktree_{list,analyze,prune,lock,unlock}` |
| `worker` × `core` _(HYBRID subagent)_    | 3 tools: `soramux_ask_human`, `soramux_report_task_status`, `soramux_send_message`                                                                                                                                                                                                                                                            | CLI if needed                                                                                                                                                                                            |
| `worker` × `deferred` _(Codex subagent)_ | 4 core (`soramux_ask_human`, `soramux_report_task_status`, `soramux_send_message`, `soramux_list_messages`) + `soramux_tool_search` + `soramux_tool_call` (depth 1 only; depth 2 omits search/call)                                                                                                                                           | Depth 1 only: `soramux_orchestrator_capabilities`, `soramux_delegate_task`, `soramux_task_status`, `soramux_task_cancel`, `soramux_list_subagents`                                                       |
| `worker` × `all`                         | Depth 2: 4 tools (`soramux_ask_human`, `soramux_report_task_status`, `soramux_send_message`, `soramux_list_messages`). Depth 1: same 4 + 5 delegation tools (`soramux_orchestrator_capabilities`, `soramux_delegate_task`, `soramux_task_status`, `soramux_task_cancel`, `soramux_list_subagents`, matching `worker` × `deferred` capability) | None                                                                                                                                                                                                     |

#### `soramux_tool_search` & `soramux_tool_call` Input Schemas

- `soramux_tool_search`:
  - `query: String` (required; case-insensitive substring match over tool name, description, and parameter names)
  - `category: Option<String>` (optional; `"coordination" | "session" | "worktree" | "all"`, default `"all"`)
  - Returns JSON `{ "tools": [{ "name": "...", "description": "...", "input_schema": { ... } }] }`.
- `soramux_tool_call`:
  - `name: String` (required; exact tool name from the tier/depth-allowed secondary catalog)
  - `arguments: serde_json::Map<String, serde_json::Value>` (optional, defaults to `{}`; validated against the target tool's typed `serde` params struct)
  - Dispatches through `self.full_router.call(...)` after verifying `name` is in `allowed_secondary`.

#### Exact `rmcp 3.12` Implementation Pattern (`crates/soramux-cli/src/mcp.rs`)

- `SoramuxMcpServer` stores two `ToolRouter<Self>` fields:
  - `tool_router: ToolRouter<Self>` — constructed from `Self::tool_router()`, then pruned with `remove_route(...)` according to `(tier, surface, caller_depth)` so `tools/list` exposes only the active surface.
  - `full_router: ToolRouter<Self>` — the unfiltered router (with an explicit `allowed_secondary: HashSet<&'static str>` guard) used by `soramux_tool_search` (inspects schemas via `list_all()`) and `soramux_tool_call` (dispatches to the exact typed handler via `full_router.call(...)`).
- Annotate `impl ServerHandler for SoramuxMcpServer` with `#[tool_handler(router = self.tool_router)]`.
- Keep existing `exposes_exactly_the_agent_tools` test asserting the 19-tool `full`/`all` surface, and add tests for every `(tier, surface, depth)` combination plus a **schema-size budget test** asserting serialized `tools/list` JSON stays within budget (`core` <= 3 KiB, `deferred` <= 4 KiB, `worker/core` <= 1.5 KiB).
- _Future note:_ Track `rmcp`'s SEP-2640 `skill_catalog` extension as a potential future channel for delivering skills over MCP once ACP agents support it.

### 4.2 Block Tasks: Fixing Blocking Asks, Bounded Waits, Heartbeats & Cancellation

#### 1. Fix `crates/soramux-cli/src/ask.rs` (Blocker Fix)

- Delete the `SessionService.WatchEvents` subscription in `ask_and_wait` (which fails with `permission_denied` for scoped agent tokens).
- Call `client.ask_human(AskHumanRequest { blocking: true, .. })` directly! `CoordinationActor` already parks a server-side `oneshot` waiter (`coordination.rs`) and returns `AskRequest` with `ask.resolution` populated when `ResolveAsk` fires — working seamlessly over scoped agent tokens!

#### 2. Reactive Wakeup for Unawaited / Timed-Out / Non-Blocking Asks (`CoordinationActor`)

- In `CoordinationActor::resolve()` / `announce()`:
  - When an `ASK_KIND_QUESTION` ask is resolved, check whether any attached waiter receiver actually received the `AskResolution` (`let mut delivered = false; if let Some(waiters) = self.waiters.remove(&res.ask_id) { for tx in waiters { if tx.send(res.clone()).is_ok() { delivered = true; } } }`; note that a non-blocking ask has no entry in `self.waiters`, so `remove` returns `None` and `delivered` stays `false`).
  - If `!delivered` (non-blocking ask, client hit its timeout, or MCP request was cancelled), **queue a reactive wakeup** into the owning **ACP** session via `SessionSupervisor` → `SessionMsg::AskResolvedWakeup { text }` (reusing `SessionState::pending_wakeups` just like `ChildTaskUpdate`!):
    - Rendered text: `[human answered ask <ask_id>] Question: <truncated> | Answer: <answer>` (or `Cancelled by human`).
    - If the ACP session is `IDLE`, delivered immediately as a new turn; if `RUNNING`, appended to `pending_wakeups` and delivered when the current turn ends.
    - _(Note: Legacy `AGENT_TRANSPORT_PTY` sessions do not support reactive prompt wakeups; PTY `PROMPT_CLI` instructions omit reactive-wakeup promises and `--timeout-secs`.)_

#### 3. Bounded MCP Waits, Progress Heartbeats & `CancellationToken` (`soramux mcp` + `rpc/coordination.rs`)

- **Server-side timeout (`AskHumanRequest.wait_timeout_ms`, proto field 5)**:
  - The blocking wait runs inside the ConnectRPC handler (`crates/soramux-daemon/src/rpc/coordination.rs`), **never** inside `CoordinationActor` (which would stall the coordination mailbox for all sessions!).
  - When `blocking = true` and `wait_timeout_ms > 0`, `rpc/coordination.rs` wraps `rx.await` in `tokio::time::timeout(Duration::from_millis(wait_timeout_ms.into()), rx)`. If the deadline elapses before `ResolveAsk`, the `oneshot::Receiver` drops automatically (no extra cleanup needed; `CoordinationActor::announce()` observes the dropped sender later and queues `AskResolvedWakeup`) and the handler returns `Ok(AskRequest { ask_id, resolved: false, resolution: None, .. })` with the exact `ask_id`.
- **MCP timeout budget (`45s` server / `50s` client backstop)**:
  - Codex and several MCP clients default to a ~60s per-tool timeout, and `resetTimeoutOnProgress` is optional in the MCP spec.
  - Inside `soramux mcp`, `server_timeout = SORAMUX_MCP_BLOCK_TIMEOUT_SECS` (default `45`; numeric values clamped to `1..=45`, non-numeric values rejected), and the MCP client backstop is `server_timeout + 5s` (default `50s`, still safely below 60s) so the server always returns `AskRequest { ask_id, resolved: false }` cleanly before the client gives up:
    - `soramux_ask_human(blocking=true)`: passes `wait_timeout_ms = server_timeout * 1000` in `AskHumanRequest`, while racing the RPC against `ct.cancelled()` (`rmcp` `CancellationToken` extractor), the `server_timeout + 5s` backstop, and a `15s` `tokio::time::interval` emitting `peer.notify_progress(...)` whenever `ctx.meta.get_progress_token()` is `Some`.
      - On `ask.resolved == true`: returns `{ "status": "resolved", "ask": ..., "resolution": ... }`.
      - On `ask.resolved == false` (deadline elapsed): returns `{ "status": "still_pending", "ask_id": ask.ask_id, "ask": ask, "next_hint": "The human has not answered yet. End your turn; soramux will wake you automatically when they answer." }`.
      - On `ct.cancelled()`: drops the RPC future cleanly (dropping the daemon waiter; the ask remains open in the Ask Inbox and delivers `AskResolvedWakeup` once resolved).
    - `soramux_delegate_task(mode="wait")`: clamps `timeout_ms` to `min(requested_or_default, server_timeout * 1000)` in MCP, races against `ct.cancelled()` and the `server_timeout + 5s` backstop while emitting `15s` `notifications/progress` heartbeats. On cancellation, the child continues running asynchronously unless cancelled via `soramux_task_cancel` and wakes the parent on completion.

#### 4. CLI Block-Task, Multiline & Fail-Closed Auth Ergonomics (`soramux-cli`)

- **Fail-closed auth guard (`crates/soramux-cli/src/lib.rs`, `client_for`)**:
  - If `SORAMUX_MANAGED_AGENT` is non-empty OR `SORAMUX_SESSION_ID` is non-empty, and `options.token` is `None` (or empty), **immediately return `SdkError::Unauthenticated`** (exit code `3`) before opening any connection — never fall back to the anonymous OS-authenticated operator socket! (This also ensures `cluster pair`, which clears `options.token`, fails closed inside managed agents.)
- **`SORAMUX_OUTPUT=json`**: Set by `SessionActor` for active integration modes. When `SORAMUX_OUTPUT=json`, CLI defaults to `--json` output unless `--json=false` is explicitly passed.
- **`--input-json <JSON|->`**: Supported on `soramux delegate`, `soramux ask`, `soramux task report`, `soramux msg send`, and `soramux orchestrator session launch`. Accepts raw JSON string or `-` (stdin heredoc), deserializing the exact same serde structs used by MCP — eliminating bash quoting hazards on multiline prompts!
- **`soramux ask --blocking --timeout-secs <N>`**: Maps directly to `AskHumanRequest.wait_timeout_ms` (default unbounded when omitted on CLI; when set and unresolved at deadline, prints `{ "status": "still_pending", "ask": ..., "next_hint": "..." }` and exits with code **`0`** so the agent reads the JSON and ends its turn cleanly!).
- **Preserved Shipped CLI Exit Codes (`crates/soramux-cli/src/output.rs`, unchanged)**:
  - `0`: success (including structured `still_pending` wait outcome)
  - `1`: generic / RPC error
  - `2`: `InvalidArgument` / clap usage / `--input-json` parse error
  - `3`: `Unauthenticated` (missing/forged/expired session token)
  - `4`: `PermissionDenied`
  - `5`: `NotFound`
  - `6`: `ResourceExhausted` (quota / rate limit)
  - `7`: `FailedPrecondition`
  - `8`: `OutOfRange`
  - `9`: `Unreachable` / `Unavailable` (daemon or peer unreachable)

### 4.3 Structured MCP Permission Classification (`soramux-core::orchestration`)

In `SessionActor`, ACP `session/request_permission` currently classifies only by ACP `ToolKind` (`session.rs:2019`). To avoid unnecessary approval prompts for safe read/report MCP tools under `AUTO_ACCEPT_EDITS` while preventing any security bypass:

1. **Strict eligibility gates**:
   - `APPROVAL_REQUIRED` ALWAYS asks (never overridden).
   - If ACP `ToolKind` is `execute`, `edit`, `delete`, or `move`, **NEVER** downgrade to `Read` (prevents any shell-command or file-edit masquerading!).
   - **Per-adapter MCP tool-name extraction order** (pure helper `extract_soramux_mcp_tool_name(tool_call_json: &Value) -> Option<&str>`):
     1. Structured `_meta` fields (`_meta.mcpToolName` or `_meta.toolName` if string matching exact `soramux_<tool>` or `mcp__soramux__<tool>`).
     2. Otherwise, exact match on `title` ONLY when `title` is a single canonical identifier (`mcp__soramux__<tool>` — Claude/Codex convention — or `soramux_<tool>` with no whitespace or shell metacharacters) AND `kind` is `other`, `read`, `search`, `fetch`, or absent.
     3. Strip optional `mcp__soramux__` prefix and verify exact membership in the 21-tool catalog below.
   - **Never** regex-match shell command strings starting with `soramux`!
2. **Complete 21-Tool Classification Table**:
   - **Read / Safe Coordination (`PermissionToolClass::Read` — auto-approved in `AUTO_ACCEPT_EDITS`, `AUTO`, `FULL_ACCESS`)**:
     - `soramux_orchestrator_capabilities`, `soramux_task_status`, `soramux_list_subagents`, `soramux_list_messages`, `soramux_report_task_status`, `soramux_ask_human`, `soramux_session_list`, `soramux_session_read`, `soramux_worktree_list`, `soramux_worktree_analyze`, `soramux_tool_search`
   - **State-Mutating / Side-Effecting (`PermissionToolClass::Other` — asks in `APPROVAL_REQUIRED`, `AUTO_ACCEPT_EDITS`, and `AUTO`; auto-approved only in `FULL_ACCESS`, matching existing `permission_decision` in `soramux-core::orchestration`)**:
     - `soramux_delegate_task`, `soramux_task_cancel`, `soramux_send_message`, `soramux_session_launch`, `soramux_session_send`, `soramux_session_cancel`, `soramux_worktree_prune`, `soramux_worktree_lock`, `soramux_worktree_unlock`
   - **Dispatcher (`soramux_tool_call`)**:
     - NEVER classified as `Read` on its own! Inspects structured `rawInput.name` (matching §4.1's `{ name, arguments }` schema): if `rawInput.name` is an exact string in the `Read` allowlist above, classifies as `Read`; otherwise (mutating tool, unknown name, or missing/unparseable `rawInput`) classifies as `Other` (asks in `APPROVAL_REQUIRED` / `AUTO_ACCEPT_EDITS` / `AUTO`)!

---

## 5. Skill Bundle, Merge-Directory Projection & Host/Container Portability

### 5.1 Bundled Skills (`soramux-core::integration::skills`)

Three modular `agentskills.io` skills are compiled into `soramux-core` with a deterministic SHA-256 `SKILL_BUNDLE_HASH` (~15 KiB total):

1. `soramux-orchestration/SKILL.md` (+ `references/cli-and-mcp-reference.md`): capability discovery, `delegate` (`async`/`wait`, `isolation=worktree`, `--input-json -`), reactive wakeup (never poll!), top-level `orchestrator session` lifecycle.
2. `soramux-tasks/SKILL.md`: block tasks (`ask --blocking`, `--timeout-secs`, `still_pending` + reactive human-reply wakeup), `task report` (`progress|done|blocked|failed`), `msg send/list`, standardized exit codes.
3. `soramux-worktree/SKILL.md`: `.worktree/` rules, `worktree list/analyze/prune/lock/unlock`, shared build caches.

### 5.2 Symlink-Safe Merge-Directory Projection & Host-Overlap Guard (`profile_home.rs`)

1. **Direct Host-Home & Intermediate-Symlink Overlap Guard (Blocker Fix — R1)**:
   - Before writing any profile skill artifact, canonicalize `isolated_config_dir` and compare it against:
     - `provider_home_dir` (if configured), AND
     - the user's real default host home (`$HOME/<default_provider_home_rel_path(provider)>`), AND
     - for Antigravity, `antigravity_gemini_dir(isolated_config_dir)` vs `$HOME/.gemini`.
   - If `isolated_config_dir` equals, is a parent of, or is nested inside any of those host directories, mark `is_host_overlapping = true`:
     - **Automatic profile preparation (`auto_install_profile_skills`) MUST SKIP writing skills** and emit an `integration_warning` (`"Profile uses host provider directory directly; run 'soramux integrate install --scope host' to explicitly install skills"`).
     - Only an explicit operator `ApplyProviderIntegration(scope = HOST)` may write into a host-overlapping directory.
   - **Ancestor Symlink Unwrapping & Confinement Verification (CRITICAL for existing Antigravity/OpenCode profiles)**:
     - Existing Antigravity profiles created before ADR 0015 have `<isolated>/.gemini/config` as a symlink pointing directly to host `~/.gemini/config` (`profile_home.rs:197-229`).
     - Before writing to `<isolated_config_dir>/<isolated_skill_subdir>`, walk **every intermediate directory component** from `isolated_config_dir` down to the target skill directory (e.g., `.gemini` → `.gemini/config` → `.gemini/config/skills`, or `opencode` → `opencode/skills`, or `skills`):
       1. Inspect each component with `tokio::fs::symlink_metadata`: if it is a symlink, remove ONLY the symlink via `tokio::fs::remove_file` (NEVER `remove_dir_all`!), create a real `0o700` directory in its place, and merge-link its non-overlapping sibling children from the host source directory!
       2. After unwrapping all ancestors, canonicalize the final target skill directory AND every ancestor component, and **assert** that every canonical path starts with `canonical(isolated_config_dir)` AND does NOT equal or lie inside `canonical(provider_home_dir)` or `canonical(host_default_home)`! Refuse to write if any assertion fails.
     - Slice 2 MUST include an explicit regression test where `<isolated>/.gemini/config` starts as a symlink to host `~/.gemini/config`, proving that preparing managed skills unwraps `.gemini/config` into a real merge directory, preserves host sibling files (e.g. `rules/`, `mcp_config.json`), and NEVER creates or modifies any file inside host `~/.gemini/config/skills/`!
2. **Copy-Materialized Managed Skills (Container + Windows Portability Fix)**:
   - Inside an isolated (non-host-overlapping) profile's verified `<isolated_config_dir>/<isolated_skill_subdir>/`:
     - Never symlink the skill directory (or any ancestor along the path to it) wholesale from `provider_home_dir`.
     - For OpenCode, project `provider_home_dir/*` into `<isolated_config_dir>/opencode/*` (fixing the pre-existing nesting mismatch where `XDG_CONFIG_HOME` is `<isolated_config_dir>` while `provider_home_dir` is `~/.config/opencode`).
     - For Antigravity, unwrap and merge-project `<isolated>/.gemini/config` (symlinking non-`skills` entries of host `~/.gemini/config/*` while merge-projecting `config/skills/`).
     - Symlink each non-managed user skill from `provider_home_dir/<host_skill_subdir>/*` (skipping `soramux-*` and `.DS_Store`).
     - **Copy** the 3 managed skill directories (`soramux-orchestration`, `soramux-tasks`, `soramux-worktree`, ~15 KiB total) atomically (write to sibling temp dir `.soramux-tmp-<uuid>` + rename) into `<isolated_config_dir>/<isolated_skill_subdir>/`, stamping `<skill>/.soramux-managed.json` with `{ "managed_by": "soramux", "bundle_hash": "..." }`.
     - **Why copy instead of symlink for managed skills?** Because `OciDriver` and `AppleContainerDriver` bind-mount only `isolated_config_dir` into the container! Copied skills work identically on Linux, macOS, Windows (no symlink privilege errors), OCI containers, and Apple Container microVMs with **zero dangling symlinks** and **zero extra bind mounts**!
   - **Per-profile serialization**: All profile filesystem mutations (`AccountQuotaActor` home sync, `ApplyProviderIntegration`, and `SessionSupervisor` pre-spawn prep) acquire a per-`profile_id` `Arc<tokio::sync::Mutex<()>>` from `SharedCtx::profile_fs_locks`.
   - **Documented behavioral notes**: (a) Host user skills added later appear on the next profile prepare/session start; (b) skills created by an agent inside an isolated session land in the isolated directory rather than mutating host home.

### 5.3 CLI Binary Path Shim (Host & Container)

- **Host**: `ensure_cli_bin_shim(data_dir, resolved_cli_binary)` atomically creates `<data_dir>/bin/soramux` (symlink on Unix; copy on Windows). `AccountEnvSpec.soramux_bin_dir` prepends `<data_dir>/bin` to child `PATH` in Layer 1 (added in Slice 4 alongside daemon wiring).
- **Container (`OciDriver` / `AppleContainerDriver`)**: When `SORAMUX_OCI_MCP_COMMAND` is configured (e.g., `/usr/local/bin/soramux`), prepend its parent directory to container `PATH` if not already present.
- **`DISABLED` mode**: Never prepends `<data_dir>/bin` to `PATH`.

### 5.4 Host Scope (`scope = HOST`) — Skills Only in v1

- `ApplyProviderIntegration(scope = HOST)` installs or uninstalls **only the managed `SKILL.md` directories** (with `.soramux-managed.json` ownership markers) inside the account home's `<default_provider_home_rel_path>/<host_skill_subdir>/` (for built-ins, resolved from `$HOME`; custom providers have no host skill directory).
- `UNINSTALL` verifies `.soramux-managed.json` before deleting any skill directory — it will never delete an unmanaged user skill (`state = UNMANAGED_CONFLICT` if a user-authored `soramux-*` folder exists without the marker).
- **Deferred from v1**: Static host-scope MCP config writes (`~/.codex/config.toml`, `~/.claude.json`, `~/.gemini/config/mcp_config.json`, etc.) are explicitly **out of scope for v1** because standalone host agents lack `SORAMUX_SESSION_ID`/`SORAMUX_SESSION_TOKEN` and symlinked `config.toml` files would leak duplicate unauthenticated MCP servers into managed sessions.

---

## 6. Native ACP `SystemPrompt` & Primer Delivery Truth Table

### 6.1 Native ACP v1 `SystemPrompt` (`soramux-runtime::acp`)

`agent-client-protocol-schema` 1.22 (already pinned in workspace) provides native `SystemPrompt` on v1 `NewSessionRequest` and `LoadSessionRequest`, gated by `InitializeResponse.agent_capabilities.session_capabilities.system_prompt`:

- Add `pub system_prompt: Option<String>` to `AcpSessionConfig`.
- Record `pub system_prompt_supported: bool` on `AcpInitInfo` (true iff `init.agent_capabilities.session_capabilities.system_prompt.is_some()`).
- In `AcpSessionHandle::open`:
  - **Probe guard**: When `config.probe_only == true`, NEVER attach `SystemPrompt` (even if `config.system_prompt` were somehow set).
  - If `!config.probe_only && system_prompt_supported && config.system_prompt.is_some()`, attach `.system_prompt(SystemPrompt::new(vec![ContentBlock::from(text)]))` (defaults to `SystemPromptMode::Append`) to BOTH `NewSessionRequest` and `LoadSessionRequest`!
  - Record `pub system_prompt_applied: bool` on `AcpInitInfo` so `SessionActor` knows authoritatively whether the agent accepted native system-prompt injection!
- Zero hand-rolled `_meta` workarounds (100% ADR 0006 compliant).

### 6.2 Mode-Aware Prompt Renderer (`soramux-core::prompt`)

```rust
pub struct PromptRenderSpec<'a> {
    pub ctx: OrchestratorPromptContext<'a>,
    pub mode: ToolIntegrationMode,
    pub mcp_surface: McpSurface,
    pub tier: PromptTier,
    pub caller_depth: u32,
    pub supports_reactive_wakeup: bool, // true for ACP, false for legacy PTY
}
```

- `HYBRID`: Identity + worktree rule + concise core MCP & reactive-wakeup rules + 1-line pointer to `soramux-{orchestration,tasks,worktree}` skills.
- `MCP`: Identity + worktree rule + concise MCP rules (+ `soramux_tool_search`/`soramux_tool_call` hint when `DEFERRED`).
- `SKILL_CLI`: Identity + worktree rule + 2-line pointer (`soramux` CLI on PATH, JSON output, activate `soramux-*` skills).
- `PROMPT_CLI`: Identity + worktree rule + compact CLI cheat-sheet (`ask --blocking`, `task report`, `delegate --input-json -`, `orchestrator`, `msg`, `worktree`, shipped exit codes `0..=9`). When `supports_reactive_wakeup == false` (legacy PTY), omit reactive-wakeup promises and `--timeout-secs`.
- `DISABLED`: `None`.

### 6.3 Authoritative Primer Delivery Truth Table

`SessionState` tracks `primer_delivered: bool` (persisted as `sessions.primer_delivered` in SQLite `0010`) so empty-`initial_prompt` sessions deliver the first-turn primer on the first `SendPrompt` and never duplicate on turn 2:

| Effective Mode                                | `native_acp_system_prompt` supported? | `inject_orchestrator_prompt` flag | `CreateSessionRequest.tool_integration_mode` | Turn 1 User Prompt Mutated?                                                                                     | How Guidance Is Delivered                                                                      |
| :-------------------------------------------- | :------------------------------------ | :-------------------------------- | :------------------------------------------- | :-------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------- |
| `DISABLED`                                    | any                                   | any                               | any                                          | **Never**                                                                                                       | None                                                                                           |
| `HYBRID` / `MCP` / `SKILL_CLI` / `PROMPT_CLI` | **Yes**                               | any                               | any                                          | **Never**                                                                                                       | Native ACP `SystemPrompt(Append)` on `session/new` & `session/load`; `primer_delivered = true` |
| `HYBRID` / `MCP` / `SKILL_CLI`                | No                                    | `true`                            | any                                          | **Yes** (compact `<soramux_context>` prefix on turn 1 — `initial_prompt` if non-empty, else first `SendPrompt`) | Compact primer + MCP/Skills                                                                    |
| `HYBRID` / `MCP` / `SKILL_CLI`                | No                                    | `false`                           | `UNSPECIFIED` (auto/legacy)                  | **No** (preserves verbatim user prompt for legacy callers/tests)                                                | MCP server and/or Skills work silently with zero prompt mutation                               |
| `HYBRID` / `MCP` / `SKILL_CLI`                | No                                    | `false`                           | Explicitly set by caller                     | **Yes** (compact `<soramux_context>` on turn 1)                                                                 | Explicit opt-in mode delivers its primer                                                       |
| `PROMPT_CLI`                                  | No                                    | any (`true` or `false`)           | any (explicit or auto-resolved)              | **Yes** (CLI cheat-sheet `<soramux_context>` on turn 1 — `initial_prompt` or first `SendPrompt`)                | Essential for `PROMPT_CLI` since no MCP/Skill channel exists                                   |

> **WebUI alignment:** The WebUI Home/Session composer sets `inject_orchestrator_prompt = true` (or explicit `tool_integration_mode`) for managed agent sessions so agents without native ACP `SystemPrompt` still receive their compact primer on turn 1, while existing raw RPC callers and `acp_daemon_e2e` tests (which leave `inject_orchestrator_prompt = false` and `tool_integration_mode = UNSPECIFIED` and resolve to `MCP`) keep 100% verbatim prompt text!

### 6.4 `SwitchSessionAccount` Lifecycle

When `SessionActor` handles `SwitchSessionAccount`:

1. Re-resolve `ResolvedIntegrationPlan` against the **new** `AccountProfile` (keeping the session's original requested `tool_integration_mode` if explicitly set, else resolving from the new profile).
2. Under `profile_fs_locks`, ensure skills are projected for the new profile if the new plan uses skills (respecting the host-overlap guard).
3. Update and persist `Session.tool_integration_mode`, `Session.effective_tool_integration_mode`, `Session.integration_warnings`.
4. Rebuild `McpServerStdio` env (`SORAMUX_MCP_TIER`, `SORAMUX_MCP_SURFACE`, `SORAMUX_CALLER_DEPTH`, `SORAMUX_OUTPUT=json`, `SORAMUX_MANAGED_AGENT=1`) and `AcpSessionConfig.system_prompt`.
5. On `session/load`: native `SystemPrompt` is re-sent automatically if supported. If the agent could not resume (`resumed == false`, fresh ACP session opened) and native `SystemPrompt` was not applied, reset `primer_delivered = false` so the next prompt re-establishes context!

---

## 7. Additive Protobuf Contract, `agents.toml` & Storage Schema

All proto changes are strictly additive (`buf lint` & `buf breaking --against '.git#branch=main'` clean).

### 7.1 `proto/soramux/v1/common.proto`

```protobuf
enum ToolIntegrationMode {
  TOOL_INTEGRATION_MODE_UNSPECIFIED = 0;
  TOOL_INTEGRATION_MODE_HYBRID = 1;
  TOOL_INTEGRATION_MODE_MCP = 2;
  TOOL_INTEGRATION_MODE_SKILL_CLI = 3;
  TOOL_INTEGRATION_MODE_PROMPT_CLI = 4;
  TOOL_INTEGRATION_MODE_DISABLED = 5;
}

enum McpSurface {
  MCP_SURFACE_UNSPECIFIED = 0;
  MCP_SURFACE_ALL = 1;
  MCP_SURFACE_CORE = 2;
  MCP_SURFACE_DEFERRED = 3;
}
```

### 7.2 `proto/soramux/v1/coordination.proto`

- Extend `AskHumanRequest`:
  - `uint32 wait_timeout_ms = 5;` // Optional deadline for `blocking = true`; 0 = unbounded. If elapsed before resolution, returns `AskRequest` with `resolved = false` and queues a reactive wakeup when later resolved.

### 7.3 `proto/soramux/v1/account.proto`

- Extend `AccountProfile`:
  - `ToolIntegrationMode tool_integration_mode = 17;`
  - `McpSurface mcp_surface = 18;`
- Extend `CreateAccountProfileRequest`:
  - `ToolIntegrationMode tool_integration_mode = 12;`
  - `McpSurface mcp_surface = 13;`
- Extend `UpdateAccountProfileRequest`:
  - `optional ToolIntegrationMode tool_integration_mode = 13;`
  - `optional McpSurface mcp_surface = 14;`
- Add operator-only RPCs on `AccountService`:

```protobuf
  rpc GetProviderIntegration(GetProviderIntegrationRequest) returns (ProviderIntegrationStatus);
  rpc ApplyProviderIntegration(ApplyProviderIntegrationRequest) returns (ProviderIntegrationStatus);
```

```protobuf
enum IntegrationScope {
  INTEGRATION_SCOPE_UNSPECIFIED = 0;
  INTEGRATION_SCOPE_PROFILE = 1; // Profile's isolated_config_dir (never mutates host home)
  INTEGRATION_SCOPE_HOST = 2; // Explicit host home skill install/uninstall (Skills only in v1)
}

enum IntegrationAction {
  INTEGRATION_ACTION_UNSPECIFIED = 0;
  INTEGRATION_ACTION_INSTALL_RECOMMENDED = 1; // Reset to provider recommended defaults & materialize skills
  INTEGRATION_ACTION_APPLY_MODE = 2; // Persist requested mode/surface & materialize skills
  INTEGRATION_ACTION_UNINSTALL = 3; // Remove soramux-managed artifacts in target scope
}

enum IntegrationArtifactKind {
  INTEGRATION_ARTIFACT_KIND_UNSPECIFIED = 0;
  INTEGRATION_ARTIFACT_KIND_SKILL = 1;
  INTEGRATION_ARTIFACT_KIND_CLI_SHIM = 2;
}

enum IntegrationArtifactState {
  INTEGRATION_ARTIFACT_STATE_UNSPECIFIED = 0;
  INTEGRATION_ARTIFACT_STATE_INSTALLED = 1;
  INTEGRATION_ARTIFACT_STATE_OUTDATED = 2;
  INTEGRATION_ARTIFACT_STATE_MISSING = 3;
  INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT = 4;
  INTEGRATION_ARTIFACT_STATE_NOT_APPLICABLE = 5;
  INTEGRATION_ARTIFACT_STATE_SKIPPED_HOST_OVERLAP = 6;
}

message IntegrationArtifactStatus {
  IntegrationArtifactKind kind = 1;
  string name = 2; // e.g. "soramux-orchestration", "soramux"
  string path = 3;
  IntegrationArtifactState state = 4;
  string detail = 5;
}

message ProviderIntegrationStatus {
  string profile_id = 1;
  string provider_id = 2;
  ToolIntegrationMode configured_mode = 3;
  ToolIntegrationMode recommended_mode = 4;
  ToolIntegrationMode effective_mode = 5;
  McpSurface configured_mcp_surface = 6;
  McpSurface recommended_mcp_surface = 7;
  McpSurface effective_mcp_surface = 8;
  repeated ToolIntegrationMode supported_modes = 9;
  string recommendation_reason = 10;
  string bundle_hash = 11;
  bool host_overlap = 12;
  repeated IntegrationArtifactStatus profile_artifacts = 13;
  repeated IntegrationArtifactStatus host_artifacts = 14;
  repeated string warnings = 15;
  repeated string planned_actions = 16; // Populated when dry_run = true
}

message GetProviderIntegrationRequest {
  string profile_id = 1;
}

message ApplyProviderIntegrationRequest {
  string profile_id = 1;
  IntegrationAction action = 2;
  IntegrationScope scope = 3; // UNSPECIFIED -> PROFILE
  ToolIntegrationMode mode = 4; // Used when action == APPLY_MODE
  optional McpSurface mcp_surface = 5; // Unset = unchanged on APPLY_MODE; UNSPECIFIED = reset to auto
  bool dry_run = 6;
}
```

### 7.4 `proto/soramux/v1/session.proto`

- Extend `Session`:
  - `ToolIntegrationMode tool_integration_mode = 25;`
  - `ToolIntegrationMode effective_tool_integration_mode = 26;`
  - `repeated string integration_warnings = 27;`
- Extend `CreateSessionRequest`:
  - `ToolIntegrationMode tool_integration_mode = 22;`

### 7.5 `agents.toml` Schema (`crates/soramux-daemon/src/agent_config.rs`)

- New `[integration]` section (`RawIntegrationSection` → `soramux_core::agent::IntegrationSettings`):
  - `default_mode: Option<String>` (`"auto" | "hybrid" | "mcp" | "skill-cli" | "prompt-cli" | "disabled"`)
  - `mcp_surface: Option<String>` (`"auto" | "all" | "core" | "deferred"`)
  - `auto_install_profile_skills: bool` (default `true`)
- Extend `RawProviderOverride` & `ProviderOverrideConfig` (`[providers.<provider_id>]`):
  - `tool_integration_mode: Option<String>` / `ToolIntegrationMode`
  - `mcp_surface: Option<String>` / `McpSurface`
- Extend `RawCustomAgent` & `CustomAgentConfig` (`[custom_agents.<slug>]`, NOT `[providers."custom:..."]`!):
  - `tool_integration_mode: Option<String>` / `ToolIntegrationMode`
  - `mcp_surface: Option<String>` / `McpSurface`
  - `skill_dir: Option<String>` (validated relative path inside `<isolated_config_dir>/agents/<slug>/`, rejecting `..` or absolute paths!)

### 7.6 SQLite Migration (`crates/soramux-storage/migrations/0010_tool_integration_modes.sql`)

Uses `INTEGER` enum columns consistent with `sessions.runtime_mode` in migration `0007`:

```sql
-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ADR 0015: Explicit multi-mode agent tool integration preferences and resolved session state.

ALTER TABLE account_profiles ADD COLUMN tool_integration_mode INTEGER NOT NULL DEFAULT 0;
ALTER TABLE account_profiles ADD COLUMN mcp_surface INTEGER NOT NULL DEFAULT 0;

ALTER TABLE sessions ADD COLUMN tool_integration_mode INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN effective_tool_integration_mode INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN integration_warnings_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE sessions ADD COLUMN primer_delivered INTEGER NOT NULL DEFAULT 0;
```

`sessions.tool_integration_mode`, `sessions.effective_tool_integration_mode`, and `sessions.integration_warnings_json` MUST be included in `upsert_session`'s `ON CONFLICT(session_id) DO UPDATE SET ...` clause.

**`sessions.primer_delivered` MUST NOT be touched by `upsert_session`'s `ON CONFLICT` update clause** (because the proto `Session` message intentionally omits internal `primer_delivered` state; updating it in `upsert_session` would reset it to `0` on every status change!). Instead, add dedicated async `SessionStore` methods in `crates/soramux-core/src/storage.rs` matching `set_session_archived`'s `impl Future<Output = Result<_, Self::Error>> + Send` signature (`get_primer_delivered(&self, session_id: &str)` and `set_primer_delivered(&self, session_id: &str, delivered: bool)`), loaded on session resume/startup. Document all columns in `docs/architecture/storage-hybrid.md`.

---

## 8. CLI & WebUI User Experience

### 8.1 Companion CLI (`soramux integrate ...`)

Operator-only commands (denied to scoped agent tokens):

```sh
soramux integrate status [--profile <id> | --provider-id <id> | --all] [--json]
soramux integrate install [--profile <id> | --provider-id <id> | --all] \
  [--mode auto|hybrid|mcp|skill-cli|prompt-cli|disabled] \
  [--mcp-surface auto|all|core|deferred] \
  [--scope profile|host] [--dry-run]
soramux integrate uninstall [--profile <id> | --provider-id <id>] [--scope profile|host] [--dry-run]
soramux integrate doctor [--profile <id>] [--json]
```

Shipped operator-facing behavior (as built):

- `soramux integrate doctor` exits **7** (`FailedPrecondition`) when blocking/corrective findings
  exist (outdated/missing/unmanaged artifacts); advisory warnings alone exit `0`.
- `--json=false` must use the `=` form: a bare `--json false` would parse `false` as a positional
  argument. `SORAMUX_OUTPUT=json` is the managed-agent default.
- `soramux mcp`'s `soramux_report_task_status.state` remains a validated string
  (`progress` / `done` / `blocked` / `failed`) at the MCP boundary; the proto `TaskState` enum is
  applied after validation.

### 8.2 WebUI Settings (`Settings → Agent Providers → ProviderDetailPanel`)

Keeping the primary chat workspace minimal (`AGENTS.md` Rule 8), tool integration lives in `packages/web-ui/src/features/settings/providers/provider-integration-card.tsx`, rendered inside `provider-detail-panel.tsx`:

- **Recommended badge & explanation** (`recommended_mode` + `recommendation_reason`).
- **Mode selector**: `Auto (Recommended)` · `Hybrid (MCP + Skill)` · `MCP` · `Skill + CLI` · `Prompt + CLI` · `Disabled`.
- **MCP Surface selector** (visible when effective mode is `HYBRID` or `MCP`): `Auto` · `Core` · `Deferred` · `All`.
- **Artifact Health & Warnings**: shows profile skill status, CLI shim status, host skill status, `host_overlap` notice, and Codex sandbox advisories.
- **Actions**: `Install Recommended Setup` (`PROFILE`), `Install Host Skills` (`HOST` with dry-run preview), and `Clean Managed Skills` (`UNINSTALL`).

---

## 9. Phased Delivery Plan (Dependency-Ordered, Independently Buildable Slices)

```mermaid
flowchart LR
    S1["Slice 1<br/>Proto + Core + Storage<br/>+ RPC Stubs"]
    S2["Slice 2<br/>Runtime Skills + Merge-Dir<br/>+ ACP SystemPrompt"]
    S3["Slice 3<br/>CLI + Tiered/Deferred MCP<br/>+ Block-Task Fixes + SDK"]
    S4["Slice 4<br/>Daemon Wiring + PATH Shim<br/>+ Wakeup + E2E"]
    S5["Slice 5<br/>WebUI Settings Card<br/>+ Docs Sync"]

    S1 --> S2
    S1 --> S3
    S2 --> S4
    S3 --> S4
    S4 --> S5
```

Every slice compiles cleanly and passes `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo xtask ledger`, and (where applicable) `pnpm proto:lint` / frontend gates on its own:

| Slice       | Parallelism                           | Owned Files (Strict Non-Overlapping Scope)                                                                                                                                                                                                                                                                                                                                                                                                                                           | Deliverables & Gate Tests                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| :---------- | :------------------------------------ | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Slice 1** | First                                 | `proto/soramux/v1/{common,account,session,coordination}.proto`, `crates/soramux-proto/`, `packages/proto-ts/`, `crates/soramux-core/src/{integration.rs,prompt.rs,agent.rs,orchestration.rs,auth.rs,storage.rs,lib.rs}`, `crates/soramux-storage/migrations/0010_tool_integration_modes.sql`, `crates/soramux-storage/src/sqlite.rs`, plus temporary `unimplemented` stubs for `get_provider_integration`/`apply_provider_integration` in `crates/soramux-daemon/src/rpc/account.rs` | Proto codegen + `buf lint` + `buf breaking`; pure integration resolver, bundled skills + hash, mode-aware prompt renderer, 21-tool MCP permission classifier, auth allowlist tests, migration `0010`, `upsert_session` roundtrip tests, and dedicated `SessionStore::{get,set}_primer_delivered` methods/tests. (Does NOT add `AccountEnvSpec.soramux_bin_dir` yet to avoid touching 22 struct literals prematurely.)                                                                                                                                                                                                                                                                                                                                                                 |
| **Slice 2** | Parallel with Slice 3 (after Slice 1) | `crates/soramux-runtime/src/{integration.rs,profile_home.rs,acp/mod.rs,lib.rs}` + `crates/soramux-runtime/tests/`                                                                                                                                                                                                                                                                                                                                                                    | Atomic copy-based skill materializer + `.soramux-managed.json` markers; merge-directory projection in `profile_home.rs` with full ancestor-symlink unwrapping & canonical confinement verification (OpenCode `opencode/skills`, Antigravity `.gemini/config/skills` regression test for pre-existing `.gemini/config` symlink, Claude/Codex `skills`, `remove_file` legacy symlink upgrade, host-overlap guard); host-scope Skills-only installer/uninstaller with `dry_run`; `<data_dir>/bin/soramux` shim helper; native ACP v1 `SystemPrompt` on `NewSessionRequest` & `LoadSessionRequest` (`!probe_only`) + tests.                                                                                                                                                               |
| **Slice 3** | Parallel with Slice 2 (after Slice 1) | `crates/soramux-sdk/src/`, `crates/soramux-cli/src/{ask.rs,mcp.rs,cli.rs,commands.rs,integrate.rs,lib.rs,output.rs}` + `crates/soramux-cli/tests/`                                                                                                                                                                                                                                                                                                                                   | Replace `WatchEvents` in `ask.rs` with blocking unary `AskHuman(blocking=true, wait_timeout_ms)`; fail-closed CLI auth in `lib.rs` (`client_for`) when `SORAMUX_MANAGED_AGENT`/`SORAMUX_SESSION_ID` set without token (exiting with shipped code `3`); `--input-json`, `SORAMUX_OUTPUT=json`, `ask --timeout-secs` (exit `0` on `still_pending`), `soramux integrate {status,install,uninstall,doctor}`; `rmcp 3.12` tiered/deferred `SoramuxMcpServer` (`tool_router` + `full_router`, `soramux_tool_search`/`soramux_tool_call`, 45s server / 50s client backstop, 15s `notifications/progress`, `CancellationToken` `select!`, consistent depth-1 worker tools across `all`/`deferred`, schema-size budget tests); SDK client methods.                                             |
| **Slice 4** | After Slices 2 & 3                    | `crates/soramux-core/src/runtime.rs` (`soramux_bin_dir`), `crates/soramux-daemon/src/{agent_config.rs,context.rs,actors/account.rs,actors/coordination.rs,actors/session_supervisor.rs,actors/session.rs,rpc/account.rs,rpc/coordination.rs}` + `crates/soramux-daemon/tests/` (and struct literal updates for `AccountEnvSpec.soramux_bin_dir`)                                                                                                                                     | `agents.toml` `[integration]` + provider/custom fields; per-profile `profile_fs_locks`; real `GetProviderIntegration`/`ApplyProviderIntegration` handlers; `rpc/coordination.rs` `tokio::time::timeout` for `AskHumanRequest.wait_timeout_ms` + `CoordinationActor` unawaited-ask reactive wakeup (`SessionMsg::AskResolvedWakeup`); `SessionSupervisor`/`SessionActor` full mode resolution, skill prep, PATH shim, `SORAMUX_MANAGED_AGENT=1` (retained in `DISABLED` for non-Terminal sessions!), `SORAMUX_OUTPUT=json`, `SORAMUX_MCP_{TIER,SURFACE}` + `SORAMUX_CALLER_DEPTH`, native ACP `SystemPrompt` + `SessionStore::{get,set}_primer_delivered` truth table, `SwitchSessionAccount` re-resolution, structured MCP permission classification; comprehensive daemon E2E tests. |
| **Slice 5** | After Slice 4                         | `packages/web-ui/src/api/accounts.ts`, `packages/web-ui/src/features/settings/providers/{provider-integration-card.tsx,provider-integration-card.test.tsx,provider-detail-panel.tsx}`, `docs/{SPEC.md,standards/agent-prompt-template.md,protocols/acp-integration.md,architecture/storage-hybrid.md,adr/0015-agent-tool-integration-modes.md}`                                                                                                                                      | Settings UI Tool Integration card with Vitest tests (`pnpm build && pnpm typecheck && pnpm lint && pnpm knip && pnpm test && pnpm format:check`); docs synchronized; mark ADR 0015 `Accepted` upon merge.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
