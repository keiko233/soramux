# ACP Integration (Agent Client Protocol)

> Status: Draft (Phase 1 scaffolding) · Canonical source: docs/SPEC.md §2.5, §6.5 · Decision: [ADR 0006](../adr/0006-acp-native-agent-integration.md)

soramux speaks ACP in two directions:

```mermaid
flowchart LR
    subgraph Editors["ACP editors (Zed, JetBrains, Neovim)"]
        ED[Editor]
    end
    subgraph SM["soramux"]
        BR["soramux acp (northbound ACP agent)"]
        D["soramuxd"]
        AC["AcpClientActor (southbound ACP client)"]
    end
    subgraph Agents["ACP agents"]
        A1["agy acp"]
        A2["claude-agent-acp"]
        A3["codex-acp / opencode acp"]
    end
    UI["Web UI / native clients"] -- "ConnectRPC + WatchEvents" --> D
    ED -- "ACP over stdio" --> BR
    BR -- "ConnectRPC over UDS" --> D
    D --> AC
    AC -- "ACP over stdio (via RuntimeDriver)" --> A1
    AC --> A2
    AC --> A3
```

## 1. Southbound: soramuxd as ACP client

### 1.1 Library & versions

- Rust: `agent-client-protocol = "5.6"` (official SDK). Protocol **v1** (stable). v2 is Preview and
  will be enabled behind a cargo feature once stable.
- We do **not** use `AcpAgent::from_args` process spawning: the agent process is spawned by the
  session's `RuntimeDriver` (host or container) and the ACP connection runs over its stdio pipes.
- Implementation (`soramux_runtime::acp`): `Client.v1()` builder over `ByteStreams` on the agent's
  stdio, driven as an ordinary (`Send`) tokio task; `AcpSessionHandle` is `Send + Sync` and owns a
  cloned `ConnectionTo<Agent>`. SDK handlers run inside the dispatch loop, so anything that waits
  (permission asks, `terminal/wait_for_exit`) is moved off it with `ConnectionTo::spawn`.
  `session/update` is decoded only to `{sessionId, update: Value}` so `update_json` is the agent's
  object verbatim. `session/cancel` also answers pending permission asks with `cancelled`.
- **Native `SystemPrompt`** (ADR 0015 §6.1): `AcpSessionConfig.system_prompt` is attached as ACP v1
  `SystemPrompt { mode: Append, content }` to **both** `session/new` and `session/load` when the
  agent's `InitializeResponse` advertises `sessionCapabilities.systemPrompt`. `AcpInitInfo` records
  `system_prompt_supported` (capability advertised) and `system_prompt_applied` (actually sent) so
  `SessionActor` can decide whether the first-turn primer is still needed. **Probe guard**:
  `config.probe_only == true` never attaches a `SystemPrompt`, even if one was set, and capability
  probes disable all client capabilities. No `_meta` workarounds and no custom schema (ADR 0006).

### 1.2 Agent & adapter resolution

ACP entrypoints are resolved through a pure, stat-only chain in `soramux_runtime::resolver::resolve_acp_entrypoint` ([ADR 0010](../adr/0010-acp-provider-resolution-and-terminal-mode.md), [ADR 0022](../adr/0022-direct-cli-protocol-adapters.md), [ACP Provider Resolution](../architecture/acp-provider-resolution-and-terminal-mode.md) §3.2):

1. **Tier 1 (`RESOLUTION_SOURCE_USER_OVERRIDE`):** Explicit `acp_command` / `env` override from `<data_dir>/agents.toml` or RPC-managed `custom:<slug>` entries.
2. **Tier 2 (`RESOLUTION_SOURCE_NATIVE_PATH`):** Native ACP binary on `PATH` (or `[acp].node_bin_dir`): `agy acp`, `opencode acp`, globally installed `claude-agent-acp` / `codex-acp`, and `cursor-agent acp` only once verified in-memory (bare `agent` is never auto-detected).
3. **Tier 2.5 (`RESOLUTION_SOURCE_DIRECT_CLI`):** Built-in direct CLI protocol bridges for locally installed `codex` (`codex app-server --listen stdio://`) and `claude` (`-p --input-format stream-json --output-format stream-json`), taking precedence ahead of Tier 3 `REGISTRY_CACHE` with zero Node/npm dependency (opt out per provider with `[providers.<id>].direct_cli = false`).
4. **Tier 3 (`RESOLUTION_SOURCE_REGISTRY_CACHE`):** Verified adapters installed under `<data_dir>/tools/<id>/<version>/` (`binary`, `npx` launched directly as `node <entry.js>`, or `uvx` venv binary). Built-in providers require the installed version to match the expected version pin.
5. **Tier 4 (`RESOLUTION_SOURCE_RUNNER`):** Exact-pinned `npx --yes --prefer-offline <pkg>@<version>` (or `node <npm-cli.js> exec --yes --prefer-offline -- <pkg>@<version>` on Windows, never `npx.cmd`) / `uvx <pkg>==<version>` fallback when `[acp].auto_runner_fallback` is enabled, with isolated `npm_config_*` / `UV_*` caches and `NO_BROWSER=1` for Codex. Never pulls unpinned `@latest`. Container runtimes never use host Tier 3 caches or host runners; they resolve only `container_acp_command` or built-in container entrypoints.

Detection (`ClusterInfoResponse.detected_agents`, driven by `detect_agents_with_catalog`) stays **spawn-free** and **network-free**: it performs only `stat` checks and populates `provider_id`, `resolution_source`, `cli_installed`, `runner_available`, `install_hint`, `registry_version`, `display_name`, and `default_transport`. With the default `[acp].allow_pty_fallback = false`, `AGENT_TRANSPORT_UNSPECIFIED` resolves to the catalog entry's `default_transport`: ACP for agent entries (or `FAILED_PRECONDITION` with `install_hint` and `runner_available`), and `AGENT_TRANSPORT_TERMINAL` for `"terminal"` / terminal-transport `custom:<slug>` entries. `AGENT_TRANSPORT_PTY` remains a deprecated explicit opt-in (and `default_transport` reports `PTY` only when an operator explicitly sets `allow_pty_fallback = true`).

Discovering the models and reasoning efforts an installed agent actually offers is a separate, profile-scoped concern (ADR 0009, extended by ADR 0010): `ClusterService.GetProfileCapabilities` serves cached `AgentCapability` records, and `ClusterService.RefreshAgentCapabilities` enqueues bounded background probes (`cli_probe`, `acp_probe`) that launch the same resolved `ResolvedAcpEntrypoint` under the profile's 6-layer sanitized environment and report completion through `DaemonEvent.capability_updated`. Tier 4 `RUNNER` entrypoints are never probed (background, warm-up, or forced); they contribute capabilities via `acp_live` once a session runs or after `InstallAgentAdapter` populates Tier 3. See `docs/architecture/agent-capability-discovery.md` for probe pipelines, fingerprinting, and merge/precedence rules.

### 1.3 Lifecycle

```mermaid
sequenceDiagram
    participant UI as Client (Web UI / CLI)
    participant D as soramuxd SessionActor
    participant AC as AcpClientActor
    participant AG as ACP agent process
    UI->>D: CreateSession(provider, transport=UNSPECIFIED)
    D->>D: resolve transport = ACP (provider registry)
    D->>AG: RuntimeDriver.spawn_agent(argv, piped stdio, isolated env)
    AC->>AG: initialize(protocolVersion=1, clientCapabilities{fs, terminal})
    AG-->>AC: InitializeResponse(agentInfo, agentCapabilities, authMethods)
    AC->>AG: session/new(cwd=worktree, mcpServers=[soramux mcp], systemPrompt?)
    AG-->>AC: sessionId, modes
    D-->>UI: Session{status=IDLE, acp_session_id}
    UI->>D: SendPrompt(text)
    AC->>AG: session/prompt
    AG-->>AC: session/update (chunks, tool_call, plan...)
    AC-->>UI: DaemonEvent.acp_update (via WatchEvents)
    AG->>AC: session/request_permission(toolCall, options)
    AC-->>UI: DaemonEvent.ask_created (kind=PERMISSION)
    UI->>D: ResolveAsk(selected_option_id)
    AC-->>AG: RequestPermissionResponse(selected optionId)
    AG-->>AC: PromptResponse(stopReason=end_turn)
    AC-->>UI: DaemonEvent.turn_ended, session_upserted(status=IDLE)
```

- **Resume**: on daemon restart or account switch, if `agentCapabilities.loadSession` is true the
  actor calls `session/load` with the stored `acp_session_id`; otherwise a new ACP session is created
  and the transcript continues with a notice entry.
- **Auth**: if `initialize` returns `authMethods` and `session/new` fails with an auth error, the
  session moves to `FAILED` with a message pointing to the account profile login flow
  (`AccountProfile.auth_ready = false`). Interactive login stays outside ACP (Proposed).

### 1.4 Method mapping

| soramux                   | ACP                                                          | Notes                                                                                                                                                                                                                                     |
| :------------------------ | :----------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CreateSession`           | `initialize` → `session/new` (+ `session/set_config_option`) | `cwd` = `Session.working_dir`; `mcpServers` includes `soramux mcp` only when the resolved `ToolIntegrationMode` uses MCP; native `SystemPrompt` when advertised; applies requested `model_id` then `reasoning_effort` via `configOptions` |
| `SendPrompt`              | `session/prompt`                                             | `text` → text block; `resource_paths` → `resource_link`; `content_json` verbatim                                                                                                                                                          |
| `CancelPrompt`            | `session/cancel` (notification)                              | Turn ends with `PROMPT_STOP_REASON_CANCELLED`                                                                                                                                                                                             |
| `SetSessionMode`          | `session/set_mode`                                           | Valid ids come from the agent's advertised modes                                                                                                                                                                                          |
| `SetSessionModel`         | `session/set_config_option`                                  | Targets `Model` and `ThoughtLevel` `configOptions` categories (model first, then effort)                                                                                                                                                  |
| `StopSession`             | `session/close` if supported, then `RuntimeDriver.teardown`  |                                                                                                                                                                                                                                           |
| `GetTranscript`           | —                                                            | Served from storage                                                                                                                                                                                                                       |
| `DaemonEvent.acp_update`  | `session/update`                                             | Verbatim `params.update` JSON                                                                                                                                                                                                             |
| `DaemonEvent.turn_ended`  | `session/prompt` response                                    | `stopReason` → `PromptStopReason`                                                                                                                                                                                                         |
| `AskRequest{PERMISSION}`  | `session/request_permission` (agent → client)                | `options[]` ↔ `AskOption`                                                                                                                                                                                                                 |
| `AskRequest{ELICITATION}` | `elicitation/create` (agent → client)                        | Schema in `acp_schema_json`; answer JSON in `ResolveAskRequest.answer`                                                                                                                                                                    |
| —                         | `fs/read_text_file`, `fs/write_text_file`                    | Implemented by soramuxd, worktree-confined                                                                                                                                                                                                |
| —                         | `terminal/*`                                                 | `AcpTerminalActor` via `RuntimeDriver::exec_helper`                                                                                                                                                                                       |

### 1.5 Session status derivation

| ACP state                                       | `SessionStatus` |
| :---------------------------------------------- | :-------------- |
| process spawned, before `session/new` completes | `STARTING`      |
| no prompt in flight                             | `IDLE`          |
| `session/prompt` in flight                      | `RUNNING`       |
| pending `request_permission` / `elicitation`    | `WAITING_ASK`   |
| agent reports rate limit (error / notice)       | `RATE_LIMITED`  |
| process exited cleanly after `StopSession`      | `STOPPED`       |
| process crashed / protocol error                | `FAILED`        |

### 1.6 Transcript persistence

- `AcpUpdate.index` is a per-session monotonic counter starting at 1 (so `GetTranscript` with
  `after_index = 0` reads everything). Phase 1 stores every update as its own item; coalescing
  consecutive `*_chunk` updates (≈50 ms window) is Proposed. Live `WatchEvents` subscribers
  always receive each chunk.
- Stored in SQLite table `transcript_items(session_id, idx, kind, update_json, unix_ms)` (Proposed;
  add to docs/architecture/storage-hybrid.md when implemented).
- `tool_call_update` items are stored as-is; clients fold them onto their `tool_call` by `toolCallId`.

### 1.6.1 Daemon implementation (Phase 1)

- `SessionActor` owns the `AcpSessionHandle` plus a managed **ACP pump task** (the
  `AcpClientActor` role): it forwards `session/update` / permission events into the actor's
  mailbox and runs `session/prompt` turns, draining already-queued updates before reporting
  `turn_ended`.
- A permission request becomes an `AskRequest{PERMISSION}` registered with `CoordinationActor`
  (persist → `ask_created`); `ResolveAsk` persists and announces `ask_resolved`, **then**
  forwards the decision to the session, which answers the pending ACP request. Only offered
  `option_id`s are accepted (`invalid_argument` otherwise). `CancelPrompt` answers pending
  requests `cancelled` and records their asks as resolved/cancelled.
- `current_mode_update` notifications update `Session.current_mode_id`; `config_option_update`
  notifications refresh `Session.model_id`, `Session.reasoning_effort`, the verbatim
  `"configOptions"` entry in `Session.acp_init_json`, and the profile-scoped capability cache
  owned by `CapabilityRegistryActor` (reported as `CAPABILITY_SOURCE_ACP_LIVE` through
  `GetProfileCapabilities`, persisted to `redb`, and announced via
  `DaemonEvent.capability_updated`, ADR 0009); `usage_update` notifications feed
  `UsageScannerActor` (USD cost deltas into `usage_turns`).
- The live in-session model/effort picker reads **only** the running session's own
  `session.acp_init_json.configOptions` (`model` and `thought_level` categories) rather than
  the provider-wide cache, so it reflects exactly the options that session negotiated; it
  offers no refresh button and no custom model input.
- Custom commands (`CreateSessionRequest.custom_command`) are split on whitespace; under
  the default (`allow_pty_fallback = false`), `AGENT_TRANSPORT_UNSPECIFIED` with an ad-hoc
  `custom_command` and no matching ACP `custom_agents` entry fails with `FAILED_PRECONDITION`
  (`"specify AGENT_TRANSPORT_ACP or AGENT_TRANSPORT_TERMINAL for custom commands"`). Standalone
  Terminal sessions (`AGENT_TRANSPORT_TERMINAL`, or `AGENT_TRANSPORT_UNSPECIFIED` with
  `provider_id = "terminal"` or a terminal-transport `custom:<slug>`) launch the configured
  command or synthesized shell without a session token, accept an optional profile of any provider
  (applying its isolation), reject `initial_prompt`/`inject_orchestrator_prompt`
  (`INVALID_ARGUMENT`) and `SendPrompt`/`SwitchSessionAccount` (`FAILED_PRECONDITION`), and
  transition to `SESSION_STATUS_STOPPED` when the shell exits. For explicit legacy
  `AGENT_TRANSPORT_PTY` sessions, `model_id` / `reasoning_effort` are mapped to CLI flags only
  for built-in providers where soramux constructs argv, and ignored with a logged warning for
  custom commands.

### 1.6.2 `mcpServers` environment contract (ADR 0015)

When the resolved `ToolIntegrationMode` uses MCP, `SessionActor` injects one stdio server:
`name = "soramux"`, `command = <resolved soramux binary>`, `args = ["mcp"]`, and an `env` carrying
`SORAMUX_SOCKET`, `SORAMUX_SESSION_TOKEN`, `SORAMUX_SESSION_ID`, `SORAMUX_CLUSTER_ID`,
`SORAMUX_MANAGED_AGENT=1`, `SORAMUX_OUTPUT=json`, `SORAMUX_MCP_TIER` (`full`/`worker`),
`SORAMUX_MCP_SURFACE` (`all`/`core`/`deferred`), `SORAMUX_CALLER_DEPTH` (`0..=2`), and
`SORAMUX_MCP_BLOCK_TIMEOUT_SECS` only when configured. The command resolves from
`soramuxd --mcp-command`, a sibling `soramux`, or `SORAMUX_OCI_MCP_COMMAND` in containers; WSL has
no reachable socket proxy yet and therefore injects no server. `HYBRID`/`SKILL_CLI`/`PROMPT_CLI`
also prepend the `<data_dir>/bin/soramux` shim to the host `PATH`; `DISABLED` injects none of it.
`session/load` reuses the same env and re-sends the native `SystemPrompt` when supported.

### 1.7 Permission policy

**Default: `ask`** — every permission request becomes an Ask in Needs Attention (decided 2026-12-01).
Optional per-project overrides (Proposed): `allow_reads` (auto-select an `allow_once` option for `read`/`search`
tool kinds) · `allow_all_in_container` (only when `RuntimeKind` is an OCI/microVM runtime). Auto
decisions are still recorded as resolved Asks for auditability.

### 1.8 Sandboxing rules (SPEC §6.5)

- `fs/*`: canonicalize, reject anything outside `working_dir` (including symlink escapes) with a
  JSON-RPC error. Never silently redirect.
- `terminal/*`: always via the session's driver; output capped (e.g. 1 MiB ring per terminal).
- The scoped `SORAMUX_SESSION_TOKEN` is passed to the injected `soramux mcp` server only.

## 2. Northbound: `soramux acp` (Phase 2)

A stdio ACP **agent** implemented with the same SDK in `soramux-cli`:

| ACP (from editor)                         | soramux RPC                                                                   |
| :---------------------------------------- | :---------------------------------------------------------------------------- |
| `initialize`                              | `ClusterService.GetClusterInfo` (advertise modes = detected providers)        |
| `session/new`                             | `SessionService.CreateSession` (cwd → project lookup, worktree optional)      |
| `session/load`                            | `GetSession` + `GetTranscript` replay as `session/update`s                    |
| `session/prompt`                          | `SendPrompt`, then stream `WatchEvents` → `session/update` until `turn_ended` |
| `session/cancel`                          | `CancelPrompt`                                                                |
| `session/set_mode`                        | `SetSessionMode`                                                              |
| agent→client `session/request_permission` | forwarded from `ask_created{PERMISSION}`; answer via `ResolveAsk`             |

Because transcript items are verbatim ACP, the bridge forwards them without translation.

## 3. Testing

- Unit: transport resolution (`soramux-core::agent`), fs path confinement, option mapping.
- E2E (Phase 1 gate): mock ACP agent built from the SDK examples — prompt → updates → permission →
  Ask → `ResolveAsk` → agent observes chosen option; fs write outside worktree is rejected.

## Open Questions

- Exact Cursor ACP entrypoint and Claude/Codex adapter auth flows under isolated `CLAUDE_CONFIG_DIR` / `CODEX_HOME`.
- Whether to surface ACP `available_commands_update` (slash commands) in the Web UI prompt box.
- Retention policy for transcripts of archived sessions.
