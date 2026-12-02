# ADR 0009: Dynamic agent capability discovery and profile-scoped caching

## Context

[ADR 0008](./0008-model-effort-selection-and-host-browsing.md) introduced model and reasoning-effort selection (`ClusterService.ListAgentCapabilities`, `CreateSessionRequest.{model_id, reasoning_effort}`, `SessionService.SetSessionModel`) using static default catalogs in `soramux-core::agent::DEFAULT_AGENTS` (`CLAUDE_MODELS`, `CODEX_MODELS`, `ANTIGRAVITY_MODELS`, and `*_EFFORTS`), upgraded in memory inside `SessionSupervisor` only after an ACP session ran.

In practice, that design leaves several gaps:

1. **Hardcoded catalogs rot immediately:** Providers release new models frequently (for example, `codex-cli` shipping models newer than the static `gpt-5-codex` list), while `OPENCODE` and `CURSOR` have empty `&[]` lists in `DEFAULT_AGENTS`.
2. **Volatile, provider-global cache:** `SessionSupervisor::observed_capabilities` is lost on daemon restart and ignores differences across `AccountProfile`s (API keys, custom base URLs, subscription tiers) and across runtimes (host vs OCI/WSL).
3. **PTY blind spot:** When an ACP adapter (`claude-agent-acp`, `codex-acp`) is not installed and sessions fall back to PTY, ACP `configOptions` never fire, trapping users on stale hardcoded lists.
4. **Per-model effort variance:** Reasoning-effort levels depend on the selected model, which a flat provider-wide `efforts[]` list cannot represent cleanly.
5. **Live session UI vs pre-session picker:** `SessionModelPicker` currently reads the provider-global `useAgentCapabilities()` cache instead of the running session's own `acp_init_json.configOptions`.

At the same time, [ADR 0006](./0006-acp-native-agent-integration.md) prohibits hand-rolling ACP JSON-RPC or inventing custom RPC clients, and `docs/adr/README.md` requires an ADR for any additive protobuf change (`proto/soramux/v1/`).

## Decision

We will remove all hardcoded model and effort catalogs from `soramux-core::agent::DEFAULT_AGENTS`, supersede [ADR 0008](./0008-model-effort-selection-and-host-browsing.md) Decision §1 (static fallback and `SessionSupervisor` cache) and Alternative 1, and implement asynchronous, persistent, profile-scoped capability discovery in `soramuxd` (specified in detail in [docs/architecture/agent-capability-discovery.md](../architecture/agent-capability-discovery.md)):

1. **Additive protobuf contract (`proto/soramux/v1/cluster.proto`, `session.proto`):**
   - Preserve `ClusterService.ListAgentCapabilities(Empty)` unchanged in signature.
   - Add admin-only `ClusterService.GetProfileCapabilities` and `ClusterService.RefreshAgentCapabilities` (non-blocking: enqueues background probes and immediately returns cached entries with `in_flight = true`).
   - Add `CapabilitySource` enum (`NONE`, `LOCAL_CACHE`, `CLI_PROBE`, `ACP_PROBE`, `ACP_LIVE`), per-model `supported_efforts` and `default_effort` on `ModelOption`, and `profile_id`, `fetched_unix_ms`, `auth_required`, `error_message`, `source_kind`, `in_flight` on `AgentCapability`.
   - Add `AgentCapability capability_updated = 19` to `DaemonEvent.payload` (`concern` = broadcast `None` in `EventBusActor`).
2. **No hand-rolled protocols (ADR 0006 preserved):**
   - ACP capability probes use `soramux_runtime::acp::AcpSessionHandle` on the official `agent-client-protocol` v1 SDK with a probe-only `ClientCapabilities` mode (`fs = false`, `terminal = false`, `mcp_servers = []`, `cwd = <data_dir>/probe/<uuidv7>`, no `session/prompt`, `session/close` when advertised).
   - Non-ACP probes use only zero-spawn local cache reads (`$CODEX_HOME/models_cache.json`) or single-shot CLI catalog commands (`codex debug models`, `opencode models`; `agy models` and `cursor-agent models` strictly gated on verifying per-profile isolation). We explicitly forbid hand-rolling JSON-RPC clients (such as `codex app-server`) or undocumented internal CLI handshakes (such as Claude `stream-json` control frames).
3. **`CapabilityRegistryActor` + `redb` cache (`capabilities_cache_v1`):**
   - Keyed by `(resolved_profile_uuid, runtime_kind)` with monotonic CAS `generation`, binary/auth fingerprinting, soft TTL (1 h for probes; no time TTL for `acp_live`), 15 s forced-refresh floor, exponential failure backoff, single-flight probe deduplication, and field-level merge (`models_source`, `efforts_source`) so `acp_live` effort updates do not discard fuller CLI-probed model lists and `SetSessionModel` does not drift `default_model_id`.
   - Warm-up probes run bounded in the background on daemon startup using existing profiles via a read-only `AccountQuotaMsg::FindDefaultProfile` (never auto-creating profiles on read).
4. **Isolation & UI correctness:**
   - Fix `build_sanitized_env` in `soramux-core::runtime` to isolate `XDG_DATA_HOME` / `XDG_STATE_HOME` / `XDG_CACHE_HOME` for OpenCode and Cursor, add `CURSOR_API_KEY` to `CREDENTIAL_ENV_KEYS`, and tighten `is_valid_option_value` to reject ASCII whitespace.
   - Redact `extra_env` values and token patterns before truncating `error_message`.
   - Update `SessionModelPicker` to read directly from the running session's `acpInitJson.configOptions`, and restrict custom model ID input in `AgentModelPicker` to PTY transport.

## Alternatives considered

1. **Keep static fallback lists in `DEFAULT_AGENTS` and update them manually per release (current ADR 0008 state):**
   - _Plausible because_: zero startup subprocesses and predictable initial UI options.
   - _Why it lost_: hardcoded lists go stale immediately, misrepresent per-account/proxy availability, and leave OpenCode, Cursor, and PTY-only Claude/Codex sessions permanently without accurate model lists.
2. **Eagerly block `GetClusterInfo` / `ListAgentCapabilities` on live CLI/ACP probes:**
   - _Plausible because_: guarantees fresh capabilities on the very first RPC without needing `DaemonEvent` updates.
   - _Why it lost_: multi-second blocking per RPC violates UI responsiveness and blows past `CALL_TIMEOUT` (60 s) when multiple providers are installed. Returning cached state immediately + background `in_flight` probing + `capability_updated` events resolves ADR 0008 Alternative 1's latency concern without sacrificing freshness.
3. **Implement a custom JSON-RPC client for `codex app-server` (`model/list`) and Claude's undocumented `stream-json` control handshake:**
   - _Plausible because_: T3 Code uses those channels directly for Codex and Claude.
   - _Why it lost_: violates ADR 0006's ban on hand-rolled JSON-RPC and relies on experimental/undocumented internal protocols (`codex app-server` is marked `[experimental]`; Claude's control frame is private to the JS/Python Agent SDK). Codex already exposes `$CODEX_HOME/models_cache.json` and `codex debug models`, while Claude is served over `claude-agent-acp` (or PTY `"Agent default"` / custom model ID when unadapted).
4. **Deserialize ACP's legacy `models` (`availableModels`) / `session/set_model` via raw transport interception:**
   - _Plausible because_: some older ACP agents emitted top-level `models`.
   - _Why it lost_: `agent-client-protocol-schema = 1.22.0` drops unknown fields on `NewSessionResponse` and omits `session/set_model`; intercepting the byte stream outside the SDK violates ADR 0006. Mainstream ACP adapters (`claude-agent-acp`, `codex-acp`, `opencode acp`, `agy acp`) support stable `configOptions`.

## Consequences

- **Positive:**
  - Zero hardcoded model or effort lists in soramux source code; newly released and account-specific models appear automatically across daemon restarts and across ACP/PTY transports.
  - Read RPCs (`ListAgentCapabilities`, `GetProfileCapabilities`) stay non-blocking, and `RefreshAgentCapabilities` never hits `CALL_TIMEOUT`.
  - Per-model reasoning efforts (`ModelOption.supported_efforts`) accurately match provider reality, and `SessionModelPicker` reflects the true live session options.
  - Fixes pre-existing OpenCode/Cursor `XDG_DATA_HOME` and `CURSOR_API_KEY` profile-isolation gaps.
- **Negative / Obligations:**
  - Introduces a new `redb` table (`capabilities_cache_v1`), a new supervised actor (`CapabilityRegistryActor`), and additive protobuf fields/RPCs (`pnpm proto:lint && pnpm proto:gen` required).
  - CLI output parsers (`codex debug models`, `opencode models`, and eventually `agy models` / `cursor-agent models`) require versioned fixture tests because CLI output formats can evolve across upstream releases.
  - Updates are required in `docs/SPEC.md`, `docs/protocols/acp-integration.md`, `docs/protocols/connectrpc-and-pty.md`, `docs/architecture/actor-supervision.md`, `docs/architecture/storage-hybrid.md`, and `daemon_e2e.rs` / `acp_daemon_e2e.rs`.

## Status

`Accepted` — supersedes [ADR 0008](./0008-model-effort-selection-and-host-browsing.md) Decision §1 (static `DEFAULT_AGENTS` catalogs and `SessionSupervisor` capability cache) and Alternative 1. Extended by: [ADR 0010](./0010-acp-provider-resolution-and-terminal-mode.md).

## Date

`2026-12-03`
