# ADR 0022: Direct CLI Protocol Adapters for Codex and Claude Code

## Context

[ADR 0006](./0006-acp-native-agent-integration.md) made soramux ACP-native and prohibited hand-rolled JSON-RPC clients. [ADR 0010](./0010-acp-provider-resolution-and-terminal-mode.md) replaced silent PTY fallback with a four-tier resolver (`USER_OVERRIDE` → `NATIVE_PATH` → `REGISTRY_CACHE` → pinned `RUNNER`) and retired `AGENT_TRANSPORT_UNSPECIFIED → PTY` in Milestone 2.

In practice, this leaves a major out-of-the-box gap for the two highest-usage providers (`codex` and `claude_code`):

1. **Neither CLI ships a native `acp` subcommand.** Both require external Node/npm adapter packages (`@agentclientprotocol/codex-acp`, `@agentclientprotocol/claude-agent-acp`).
2. **Many developer environments lack `npm`/`npx`.** Machines using `pnpm`, `bun`, or standalone native installers for `codex` and `claude` (including the environment in which this ADR was authored: `codex-cli 0.178.0`, `claude 2.1.352`, `node`/`pnpm`/`bun` present, no `npm`/`npx`) cannot run Tier 4 `npx` runners and fail `AdapterInstaller` with missing `npm`.
3. **ADR 0010 explicitly deferred this option.** Alternatives considered #5 noted that an embedded Rust ACP shim over `codex app-server` could be revisited behind the same resolver without changing the daemon contract.
4. **Both CLIs now expose rich structured stdio protocols** (verified directly against local `codex-cli 0.178.0` and `claude 2.1.352`):
   - **`codex app-server`** (JSON-RPC 2.0 over `--listen stdio://`): self-describing schema via `codex app-server generate-json-schema` / `generate-ts`. Exposes `initialize`, `thread/start`, `thread/resume`, `thread/fork`, `thread/revert`, `turn/start`, `turn/steer`, `turn/interrupt`, `model/list`, `config/read`, `config/value/write`, `account/read`, `account/rateLimits/read`, `account/usage/read`, streaming deltas (`item/agentMessage/delta`, `item/reasoning/*`, `item/commandExecution/outputDelta`, `item/fileChange/patchUpdated`, `turn/plan/updated`, `turn/diff/updated`), structured approvals (`item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval`, `item/tool/requestUserInput`, `mcpServer/elicitation/request`), token usage (`thread/tokenUsage/updated`), and per-thread `config` overrides for MCP injection.
   - **`claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages`** (NDJSON over stdio): supports streaming text/tool deltas, `--mcp-config` + `--strict-mcp-config`, `--model`, `--effort`, `--permission-mode` (`acceptEdits`, `auto`, `bypassPermissions`, `manual`, `dontAsk`, `plan`), `--permission-prompts host`, `--resume` / `--session-id` / `--fork-session`, `--append-system-prompt`, and the Agent SDK bidirectional control messages (`control_request` / `control_response` for `can_use_tool`, `interrupt`, `set_model`, `set_permission_mode`). Unlike `codex app-server`, the bidirectional control frames are not documented by `--help` or a built-in schema generator, so version-drift risk is higher.

At the same time, soramux's existing integration boundary in `soramux-runtime` is already compact: `SessionActor` talks to ACP sessions exclusively through `AcpSessionHandle` (`connect`, `prompt_with_attachments`, `cancel`, `set_mode`, `set_config_option`, `close_if_supported`, `shutdown`, `reserve_transcript_indices`) and consumes `AcpInitInfo`, `AcpClientEvent` (`Update`, `PermissionRequested`, `Disconnected`), and `PromptTurnEnded`.

## Decision

We will add **direct CLI protocol adapters** inside `soramux-runtime` as an explicit, narrowly scoped exception to ADR 0006 §2 (no hand-rolled JSON-RPC) and ADR 0009 §3 / ADR 0010 Alternatives #5, strictly limited to providers that do not ship a native `acp` entrypoint (`codex` and `claude_code`). Providers with native ACP entrypoints (`agy acp`, `opencode acp`, verified `cursor-agent acp`, and registry/custom ACP agents) continue to use only the official `agent-client-protocol` SDK.

### 1. In-process protocol bridge inside `soramux-runtime` (zero breaking proto changes)

- **Architecture:** Implement direct CLI adapters inside `crates/soramux-runtime/src/direct/` behind an internal backend enum inside `AcpSessionHandle`:
  - `AcpBackend::NativeAcp(...)` — existing official `agent-client-protocol` v1 client (unchanged).
  - `AcpBackend::CodexAppServer(...)` — Phase 1 bridge translating `codex app-server` JSON-RPC 2.0 to/from `AcpInitInfo`, `AcpClientEvent`, `AcpPermissionPrompt`, `SessionConfigOption`, and `PromptTurnEnded`.
  - `AcpBackend::ClaudeStreamJson(...)` — Phase 2 bridge translating Claude Code `stream-json` NDJSON control frames to/from the same types.
- **No new `AgentChannel` trait in `soramux-daemon`:** `SessionActor`, `acp_pump`, `CoordinationActor`, `UsageScannerActor`, and the Web UI remain single-path consumers of ACP `session/update` JSON, `AskRequest`, and `PromptTurnEnded`.
- **No extra shim subprocess:** running the bridge in-process inside `AcpSessionHandle` avoids spawning an extra `soramux` child process per session, avoids double JSON-RPC serialization, and works identically across `HostDriver` and container runtimes where `soramux` may not exist on `PATH`.
- **Schema discipline (community-first / low drift):**
  - For `codex app-server`, pin wire struct tests against a fixture generated from `codex app-server generate-json-schema`, deserializing unknown fields permissively (`#[serde(default)]` / ignore unknown) so minor CLI upgrades do not break sessions.
  - For `claude` `stream-json`, gate behind strict frame parsing with explicit fallback diagnostics when the CLI emits an unrecognized control subtype or exits before handshake.
  - Do **not** build a generic custom JSON-RPC framework; keep each bridge self-contained using `tokio::io::BufReader` + `serde_json` line framing.
- **Protobuf contract:** Zero breaking changes. Add an additive enum value `RESOLUTION_SOURCE_DIRECT_CLI = 6` in `proto/soramux/v1/common.proto` (regenerated via `pnpm proto:gen` and committed with generated Rust + TS) so the UI and CLI explicitly distinguish built-in direct CLI bridges from global `codex-acp` / native `agy acp` entrypoints.

### 2. Resolver precedence (extending ADR 0010's 4-tier chain)

Host resolution order for `codex` and `claude_code`:

1. **Tier 1 (`USER_OVERRIDE`):** `[providers.<id>].acp_command` / `container_acp_command` in `agents.toml` (always wins).
2. **Tier 2 (`NATIVE_PATH`):** external native/global ACP adapter on `PATH` (e.g. `codex-acp`, `claude-agent-acp`) — kept ahead of the direct bridge so users who explicitly installed an official adapter continue to get it.
3. **Tier 2.5 (`DIRECT_CLI`):** host `codex` / `claude` binary found on `PATH` (or `[acp].node_bin_dir`), taking precedence **ahead of Tier 3 (`REGISTRY_CACHE`)** so local CLIs are driven directly with zero Node/npm dependency even if an older adapter cache exists. Users can opt out per provider with `[providers.<id>].direct_cli = false` in `agents.toml`.
   - Stat-only in `resolve_acp_entrypoint` (no subprocess spawned during detection/resolution).
   - Marked with `ResolvedAcpEntrypoint` carrying `flavor: AcpTransportFlavor` (`NativeAcp`, `CodexAppServer`, `ClaudeStreamJson`), `source: RESOLUTION_SOURCE_DIRECT_CLI`, `adapter_identity = "direct-cli:<kind>"`, and `fingerprint_paths = [resolved_cli_bin]`, so upgrading `codex`/`claude` automatically invalidates `capabilities_cache_v1` via ADR 0010's existing fingerprint formula.
   - `ProfileExecutable::Replaces` applies, because `argv[0]` is the provider's own binary (`codex` / `claude`).
4. **Tier 3 (`REGISTRY_CACHE`):** verified install under `<data_dir>/tools/` (used when direct CLI is absent or opted out via `direct_cli = false`).
5. **Tier 4 (`RUNNER`):** exact-pinned `npx` fallback when neither direct CLI nor Tier 3 cache is available.

Container runtimes (`Podman`/`Docker`/`Apple Container`/`WSL`) honor the same precedence using `container_acp_command` (Tier 1) → native adapter on container `PATH` (Tier 2) → direct CLI binary (`codex` / `claude`) inside the container (Tier 2.5), never leaking host Tier 3/4 paths.

### 3. Capability discovery alignment (extending ADR 0009 & ADR 0010)

- **Codex:** Existing Steps 1–2 (`$CODEX_HOME/models_cache.json` and `codex debug models`) remain the primary zero-handshake catalog path. `model/list` inside a live `CodexAppServer` session reports `CAPABILITY_SOURCE_ACP_LIVE` via the existing `config_options_to_probe_outcome` path. Direct CLI `CodexAppServer` stays eligible for `probe_entrypoint_for_resolution` only as a fallback when Steps 1–2 fail/are absent.
- **Claude:** `ClaudeStreamJson` is **not** used for cold background probing if it requires an undocumented control handshake that risks version drift; instead, keep `CAPABILITY_SOURCE_NONE` until `acp_live` (from the first live session) populates capabilities, matching ADR 0009's conservative rule.

### 4. Protocol alignment: approvals, MCP, sandbox isolation, modes, and usage

| Concern | `CodexAppServer` (`codex app-server --listen stdio://`) | `ClaudeStreamJson` (`claude -p --input-format stream-json --output-format stream-json`) |
| :--- | :--- | :--- |
| **Streaming output** | `item/agentMessage/delta`, `item/reasoning/{summaryTextDelta,textDelta}`, `item/plan/delta`, `item/started`, `item/completed`, `item/commandExecution/outputDelta`, `item/fileChange/patchUpdated`, `turn/diff/updated`, `turn/plan/updated` → ACP `session/update` (`agent_message_chunk`, `agent_thought_chunk`, `plan`, `tool_call`, `tool_call_update`) | `stream_event` deltas + `assistant`/`user` tool blocks + `result` → same ACP `session/update` kinds |
| **Permission approval / Ask** | `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval` → `AcpClientEvent::PermissionRequested` (`AskKind::PERMISSION`); `accept` / `acceptForSession` / `decline` / `cancel` map to `allow_once` / `allow_always` / `reject_once` / `reject_always`. `item/tool/requestUserInput` & `mcpServer/elicitation/request` map to `AskRequest` or structured cancel until elicitation UI is wired. | `control_request` (`subtype = "can_use_tool"`) → `AcpClientEvent::PermissionRequested`; `control_response` (`allow` / `deny`). Uses `--permission-prompts host`. |
| **Modes (`set_mode`)** | Map ACP modes to `approvalPolicy` + `sandbox` (`read-only` / `workspace-write` / `danger-full-access`, `on-request` / `untrusted` / `never`) on subsequent `turn/start` (and `thread/start`). | Map ACP modes to `--permission-mode` / `control_request` `set_permission_mode` (`manual`, `acceptEdits`, `auto`, `plan`, `dontAsk`, `bypassPermissions`). |
| **Model & effort (`set_config_option`)** | Populate `configOptions` from `model/list` (`model`, `thought_level`). Apply overrides on next `turn/start.{model, effort}` and emit `config_option_update`. | Pass initial `--model` / `--effort`; live switch via `control_request` `set_model` (effort fallback to session restart or documented limitation if CLI lacks live `set_effort`). |
| **MCP injection (`soramux mcp`)** | Pass `[mcp_servers.soramux]` via `thread/start.config` / `thread/resume.config` (or `-c` startup overrides) with `SORAMUX_*` env vars. **Never** edit the user's `config.toml`. | Pass `--mcp-config <inline-json>` (without `--strict-mcp-config` unless configured) with `soramux mcp` and `SORAMUX_*` env vars. |
| **Sandbox & account isolation** | `HostDriver` / container driver spawns `codex app-server` with `build_sanitized_env` (`CODEX_HOME=<isolated_config_dir>`) and `cwd = working_dir`. Zero ambient credentials leaked. | Same `build_sanitized_env` (`CLAUDE_CONFIG_DIR=<isolated_config_dir>`, macOS `CLAUDE_SECURESTORAGE_CONFIG_DIR=""`) and `cwd = working_dir`. |
| **Cancel & steering** | `turn/interrupt { threadId, turnId }` (and optional future `turn/steer` integration). Pending `AcpPermissionPrompt`s resolve as `cancel` on cancel. | `control_request` / `{"type": "interrupt"}` frame; pending prompts resolve as `deny`/cancelled. |
| **Session resume** | `thread/resume { threadId }` when `resume_acp_session_id` is present (`load_session_supported = true`). | `--resume <session_id>` (persisted `acp_session_id`) on spawn. |
| **Usage & quota** | `thread/tokenUsage/updated` → ACP `usage_update` (fed to `UsageScannerActor`); `account/rateLimits/updated` remains optional supplemental signal alongside existing `quota/codex.rs`. | `result.usage` / `total_cost_usd` → ACP `usage_update` (fed to `UsageScannerActor`). |
| **System prompt (ADR 0015)** | Pass primer via `developerInstructions` on `thread/start` / `thread/resume` (`system_prompt_supported = true`). | Pass primer via `--append-system-prompt` on spawn (`system_prompt_supported = true`). |

### 5. Phased rollout

- **Phase 1 — `codex app-server` bridge (lowest protocol risk, schema-verified):**
  1. Add `AcpTransportFlavor` on `ResolvedAcpEntrypoint` (`soramux-core`) and Tier 2.5 resolution + opt-out flag (`[providers.codex].direct_cli`) in `soramux-runtime/src/resolver.rs`.
  2. Implement `crates/soramux-runtime/src/direct/codex.rs` (NDJSON JSON-RPC framing, handshake, `thread/start`/`thread/resume`, `model/list`, `turn/start`/`turn/interrupt`, approval mapping, `item/*` → ACP `session/update`, `usage_update`, MCP config injection).
  3. Wire `AcpBackend` dispatch inside `crates/soramux-runtime/src/acp/mod.rs` and update `HostCapabilityProbe` / `detect_single_entry` / `SessionSupervisor` to propagate the flavor and `ProfileExecutable`.
  4. Unit tests for every translation direction + a mock `codex app-server` stdio integration test covering streaming, tool call, permission approval/cancel, mode/model switch, resume, MCP injection, and usage.
- **Phase 2 — `claude` `stream-json` bridge:**
  1. Implement `crates/soramux-runtime/src/direct/claude.rs` behind `[providers.claude_code].direct_cli` (default enabled once integration-tested against real CLI behavior).
  2. Add unit + mock `claude` stdio E2E tests covering partial deltas, `can_use_tool`, `interrupt`, `set_model`, `set_permission_mode`, `--mcp-config`, `--resume`, and cost/usage reporting.
- **Phase 3 (optional follow-up):**
  - Expose `RESOLUTION_SOURCE_DIRECT_CLI` in `proto/` + Web UI badge (if approved).
  - Consider `pnpm`/`bun` support in `AdapterInstaller` as a separate PR for environments that still need npm-distributed registry adapters.

## Alternatives considered

1. **Keep requiring `@agentclientprotocol/*` npm adapters and only improve `AdapterInstaller` error messages / add `pnpm`/`bun` runner support.**
   - _Plausible because:_ keeps ADR 0006 strict with zero custom protocol code.
   - _Why it lost:_ still downloads large Node packages (Codex's adapter bundles its own `@openai/codex`), still requires a JS package manager, and duplicates a binary the user already installed and authenticated locally.
2. **Spawn a separate `soramux internal-acp-shim` subprocess that translates CLI protocols into stdio ACP.**
   - _Plausible because:_ leaves `AcpSessionHandle` and the official SDK code path completely unmodified.
   - _Why it lost:_ adds an extra process per session, double JSON-RPC serialization, orphan-process lifecycle risk, and breaks in container runtimes without a matching `soramux` binary inside the container.
3. **Introduce a new provider-agnostic `AgentChannel` trait in `soramux-core` / `soramux-daemon`.**
   - _Plausible because:_ cleanly separates ACP from direct CLI protocols.
   - _Why it lost:_ forces `SessionActor`, `CoordinationActor`, `UsageScannerActor`, and the Web UI to maintain two event models when ACP `session/update` + `AskRequest` + `SessionConfigOption` already express everything soramux needs.
4. **Drive `codex` and `claude` via PTY / TUI screen scraping.**
   - _Plausible because:_ works with any interactive CLI.
   - _Why it lost:_ explicitly rejected by ADR 0006 and ADR 0010 — loses structured transcripts, permission approvals, live model switching, and reliable turn boundaries.
5. **Embed the Node-based `@agentclientprotocol/*` adapters inside soramux releases.**
   - _Plausible because:_ no custom protocol translation in Rust.
   - _Why it lost:_ requires bundling Node.js runtime or multi-hundred-MB native packages per platform, inflates binary/image size, and ties soramux's release cadence to adapter releases.

## Consequences

- **Positive:**
  - Zero-Node, out-of-the-box structured sessions for locally installed `codex` (Phase 1) and `claude` (Phase 2), including on hosts with no `npm`/`npx`.
  - No breaking changes to `soramux.v1` protobufs, `SessionActor`, `CoordinationActor`, `UsageScannerActor`, or the Web UI.
  - Existing `AccountEnvSpec` isolation, worktree confinement, and `soramux mcp` coordination remain intact.
  - Codex CLI upgrades automatically invalidate capability caches via `fingerprint_paths`.
  - Users can still pin/override any external ACP adapter via Tier 1 (`agents.toml`) or Tier 2/3.
- **Negative / Obligations:**
  - soramux takes on maintenance responsibility for two direct wire adapters (`codex app-server`, `claude stream-json`) as those CLIs evolve; `codex`'s generated JSON Schema mitigates drift, while `claude`'s control frames require extra defensive parsing and integration testing across CLI versions.
  - Amends ADR 0006 §2 (and ADR 0009 §3 / ADR 0010 Alternatives #5) once accepted; those ADRs receive `Amended by: 0022` status-line annotations without editing their bodies.
  - `docs/protocols/acp-integration.md`, `docs/architecture/acp-provider-resolution-and-terminal-mode.md`, and `docs/architecture/agent-capability-discovery.md` must be updated when Phase 1 lands.
- **Neutral:**
  - `AdapterInstaller`, Tier 3 registry cache, and Tier 4 `npx`/`uvx` runners remain unchanged for third-party registry agents and as fallbacks when a direct CLI binary is absent.
  - No new Rust crates are required in `soramux-runtime` (`tokio`, `serde`, `serde_json`, `thiserror`, `tracing` are already dependencies); `cargo xtask ledger` boundaries stay clean.

## Status

`Accepted` (2026-12-20) — Tier 2.5 `DIRECT_CLI` precedes Tier 3 `REGISTRY_CACHE`, `RESOLUTION_SOURCE_DIRECT_CLI = 6` added to `proto/soramux/v1/common.proto`, and both `codex app-server` and `claude stream-json` bridges ship together. Amends [ADR 0006](./0006-acp-native-agent-integration.md) §2 and [ADR 0010](./0010-acp-provider-resolution-and-terminal-mode.md) Alternatives #5; extends [ADR 0009](./0009-dynamic-agent-capability-discovery.md).

## Date

`2026-12-19`
