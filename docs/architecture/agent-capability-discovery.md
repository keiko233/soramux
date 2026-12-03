# Dynamic Agent Capability & Model Discovery

> Status: Proposed · Canonical source: docs/SPEC.md §2.5, §5 · Related: [ADR 0006](../adr/0006-acp-native-agent-integration.md), [ADR 0008](../adr/0008-model-effort-selection-and-host-browsing.md), [ADR 0009](../adr/0009-dynamic-agent-capability-discovery.md)

soramux **must not hardcode** model or reasoning-effort catalogs in source code. Available models, per-model reasoning efforts, and defaults vary by installed agent version, account subscription tier, custom API endpoint/proxy, and local provider configuration. This document specifies how `soramuxd` discovers, merges, caches, refreshes, and serves agent capabilities dynamically across built-in providers while preserving non-blocking UI reads, strict account isolation, ACP-native protocol compliance, and ConnectRPC wire compatibility.

> **Governance & accompanying doc updates:** [ADR 0009](../adr/0009-dynamic-agent-capability-discovery.md) (`Proposed`) supersedes [ADR 0008](../adr/0008-model-effort-selection-and-host-browsing.md) Decision §1 (static `DEFAULT_AGENTS` fallback and `SessionSupervisor` cache) and Alternative 1. Implementing this spec also updates `docs/SPEC.md` §2.5 / §5, `docs/protocols/acp-integration.md` §1.2, `docs/protocols/connectrpc-and-pty.md`, `docs/architecture/actor-supervision.md`, and `docs/architecture/storage-hybrid.md` in the same change. Note that `soramux_runtime::host::detect_agents` remains strictly spawn-free (`PATH` scan only); capability probing is a separate subsystem.

---

## 1. Problem Statement & Current Gaps

Today, model selection relies on static compile-time tables in `soramux-core::agent::DEFAULT_AGENTS` (`CLAUDE_MODELS`, `CODEX_MODELS`, `ANTIGRAVITY_MODELS`, and `*_EFFORTS`):

1. **Stale hardcoded catalogs:** Pre-session UI pickers display outdated model IDs (`gpt-5-codex`, `gemini-2.5-pro`) until an ACP session starts, and `OPENCODE` / `CURSOR` always show empty lists (`&[]`).
2. **Volatile in-memory cache:** `SessionSupervisor::observed_capabilities` is an in-memory `HashMap<AgentProvider, ObservedProviderCapabilities>` lost on every daemon restart.
3. **Provider-global instead of profile-scoped:** Capabilities are keyed only by `AgentProvider`, ignoring per-profile credentials, `extra_env`, and subscription tiers.
4. **Flat effort model:** Capabilities store one provider-wide `efforts[]` slice even though supported reasoning-effort levels vary per model (both in Codex metadata and in ACP `thought_level` options).
5. **PTY blind spot:** When an ACP adapter (`claude-agent-acp`, `codex-acp`) is not installed and soramux falls back to PTY, ACP `configOptions` is never observed, trapping the provider on static defaults permanently.
6. **Live session UI mismatch:** `SessionModelPicker` reads global `useAgentCapabilities()` instead of the running session's own `acp_init_json.configOptions`.
7. **Account isolation gaps in core:** `build_sanitized_env` currently sets `XDG_CONFIG_HOME` without `XDG_DATA_HOME` for OpenCode/Cursor (leaking OpenCode `auth.json` under ambient `HOME`), `CREDENTIAL_ENV_KEYS` omits `CURSOR_API_KEY`, and `agy` CLI subcommand isolation (`--gemini-dir` / `--app-data-dir` on `agy models`) is unverified against `agy --help`.

---

## 2. Design Principles (Aligned with T3 Code, Zed, and ACP)

1. **Zero hardcoded model lists:** Remove `CLAUDE_MODELS`, `CODEX_MODELS`, `ANTIGRAVITY_MODELS`, `*_EFFORTS`, and static `default_model_id` / `default_reasoning_effort` from `DEFAULT_AGENTS`. `AgentLaunchSpec` owns only launch commands, transport resolution, and CLI flag mapping.
2. **No hand-rolled JSON-RPC / undocumented internal protocols (ADR 0006):**
   - ACP probes strictly use `soramux_runtime::acp::AcpSessionHandle` built on the official `agent-client-protocol` v1 SDK (`configOptions` only; no raw transport interception and no `session/set_model`).
   - Non-ACP discovery uses only zero-spawn local cache reads or single-shot CLI commands returning stdout (`HostDriver::run_helper_bounded`). Custom JSON-RPC clients (e.g., `codex app-server`) and undocumented internal CLI handshakes (e.g., Claude `stream-json` control frames) are prohibited here.
3. **Non-blocking read path:** `ListAgentCapabilities` and `GetProfileCapabilities` never spawn subprocesses synchronously; they read cached `CapabilityRegistryActor` state (including cached binary-detection metadata so `detect_agents` does not re-scan `PATH` on every RPC). `RefreshAgentCapabilities` enqueues background probes and returns immediately with `in_flight = true`.
4. **Profile-, runtime-, and baseline-scoped truth:** Capabilities are keyed by `(resolved_profile_id, runtime_kind)` for built-ins and `(resolved_profile_id, runtime_kind, provider_id)` for `registry:*` / `custom:*` entries (ADR 0010 §3.6.5), so several catalog entries sharing one `AGENT_PROVIDER_CUSTOM` profile do not collide. Pre-session caches represent the **profile baseline** (probed in an isolated scratch cwd), not project-specific overrides.
5. **Field-level merge with per-model efforts:** Each `ModelOption` carries its own `supported_efforts` and `default_effort`. Higher-ranked sources merge field-by-field rather than discarding complementary fields (e.g., an ACP session observing effort levels for one model does not erase a CLI-probed model catalog).
6. **Honest degradation + PTY custom escape hatch:** Unauthenticated or unprobed providers return `models = []` with structured `auth_required` / `error_message` metadata. Custom model ID entry is surfaced **only for the UI-local custom command or a legacy explicit PTY transport** (ACP requires selecting an option advertised in `configOptions`).

---

## 3. Discovery Sources & Per-Provider Strategy

### 3.1 Precedence & Field-Level Merge

Capabilities track separate source attribution for the **model list** (`models_source`) and **per-model efforts** (`efforts_source`), mapped to `CapabilitySource`:

| Rank        | Enum (`CapabilitySource`)       | Legacy string   | Meaning                                                                                             |
| :---------- | :------------------------------ | :-------------- | :-------------------------------------------------------------------------------------------------- |
| 4 (highest) | `CAPABILITY_SOURCE_ACP_LIVE`    | `"acp_live"`    | Observed on a real `SessionActor` via ACP `session/new`, `session/load`, or `config_option_update`. |
| 3           | `CAPABILITY_SOURCE_ACP_PROBE`   | `"acp_probe"`   | Obtained from a non-prompting ACP probe (`initialize` + `session/new` in isolated scratch dir).     |
| 2           | `CAPABILITY_SOURCE_CLI_PROBE`   | `"cli_probe"`   | Obtained from a provider CLI catalog command (`codex debug models`, `opencode models`, etc.).       |
| 1           | `CAPABILITY_SOURCE_LOCAL_CACHE` | `"local_cache"` | Parsed directly from a provider's local disk cache (e.g., `$CODEX_HOME/models_cache.json`).         |
| 0           | `CAPABILITY_SOURCE_NONE`        | `"none"`        | No capability data observed (`auth_required`, not installed, or `AGENT_PROVIDER_CUSTOM`).           |

**Merge rules:**

- **Model catalog:** Replaced only when the incoming source has a non-empty `models` list **and** `(incoming_source_rank >= existing_models_source_rank)` (or the existing entry was invalidated by a binary upgrade or `RefreshAgentCapabilities(force = true)`).
- **Per-model efforts:** When an ACP session observes `thought_level` options for the active model `M`, it updates `M.supported_efforts` and `M.default_effort` on `M` (and provider-level `efforts` when `M == default_model_id`) without wiping other models' `supported_efforts` or replacing a fuller CLI-discovered model list unless the ACP source itself returned a non-empty model list at equal/higher rank.
- **Default model (`default_model_id`) stability:** Only recorded from `session/new` initial `configOptions` **before** soramux applies any `SetSessionModel` or `apply_initial_model_effort` override, or from a CLI/local-cache `default` marker. Mid-session `SetSessionModel` / `config_option_update` changes **must never** overwrite the composer's baseline `default_model_id`.
- **Project-override protection:** A session running inside a registered project with project-local config (`.claude/settings.json`, `.codex/config.toml`, `opencode.json`) may still contribute `supported_efforts` for known models, or update `acp_live` only if its `working_dir` has no project-local model override—or better, live `SessionActor` reports carry `is_scratch: bool`, and project-scoped sessions do **not** overwrite the profile baseline model list when a baseline already exists. (The running session itself always shows its own `session.acp_init_json.configOptions` in `SessionModelPicker`.)

### 3.2 Per-Provider Probe Pipeline

All CLI probes use `HostDriver::run_helper_bounded` (timeout **10 s**, stdout/stderr cap **4 MiB**, ADR 0011 §2.2 — `codex debug models` already emits ~920 KiB because every model embeds its `model_messages.instructions_template`). ACP probes use `AcpSessionHandle::probe` with a probe-only `AcpSessionConfig` (`client_capabilities`: `fs.readTextFile = false`, `fs.writeTextFile = false`, `terminal = false`; `mcp_servers = []`, since probes have no `SORAMUX_SESSION_TOKEN`). On teardown, ACP probes send `session/close` **only if** `InitializeResponse.agent_capabilities.session_capabilities.close` is advertised, then call `handle.shutdown()` + `HostDriver::teardown`. **No probe ever calls `session/prompt`.**

**Model metadata normalization:** every `ModelOption` leaving a probe (or ACP live observation, or persisted `redb` hydrate) carries a non-empty `short_name`: provider metadata (`short_name`/`shortName`) when advertised, otherwise `soramux_core::orchestration::derive_model_short_name(name)`. `CachedCapabilityEnvelopeV1::recompute_catalog_hash` is the single normalization point (it fills missing short names before hashing), and `catalog_hash` covers each model's `id`, `name`, `description`, `short_name`, `priority`, `default_effort`, and per-model efforts so UI caches refresh when any of them changes.

**Resolved entrypoint integration (ADR 0010 §3.6.2–§3.6.3):** Every ACP probe step launches `CapabilityProbeRequest.acp_entrypoint.argv` (+ profile-specific args such as `antigravity_isolation_args`) under the 6-layer `AccountEnvSpec` environment (`BASE_ENV_ALLOWLIST` + `node_bin_dir` → `acp_entrypoint.env` → config-dir isolation including per-agent `<isolated_config_dir>/agents/<provider_slug>/` for non-built-ins → `override_env` → profile `extra_env`; no `SORAMUX_*` token) instead of resolving adapters independently on `PATH`. CLI catalog steps (`codex debug models`, `opencode models`, Codex `models_cache.json`) continue resolving the provider's own CLI on the sanitized `PATH`, and a missing provider CLI is **not** fatal when `acp_entrypoint` is `Some`. When `acp_entrypoint` is `None`, ACP steps are skipped. **Tier 4 `RESOLUTION_SOURCE_RUNNER` entrypoints are never probed** (background, warm-up, or forced — rejected both before enqueueing and inside `HostCapabilityProbe`); their capabilities arrive via `acp_live` or after `InstallAgentAdapter` populates Tier 3. `redact_for_request` redacts values from `acp_entrypoint.env` and `override_env` in addition to `extra_env`.

Ordered probe chain per provider:

1. **Codex (`codex` / resolved ACP entrypoint)**
   - **Step 1 (`local_cache`):** Zero-spawn read of `$CODEX_HOME/models_cache.json` (streaming serde parser ignoring unknown fields such as embedded `model_messages` templates). Validate `client_version == codex_binary_version` (when known), `identity` matches current profile auth identity, and `fetched_at` is within TTL. Extract `slug`, `display_name`, `description`, `default_reasoning_level`, `supported_reasoning_levels[{effort, description}]`, filtering to `visibility == "list"`.
   - **Step 2 (`cli_probe`):** If `codex` is on the sanitized `PATH`, run `codex debug models` (with `CODEX_HOME` isolated; do **not** pass `--bundled` by default unless explicitly opted in as an offline fallback, because `--bundled` omits account-gated / refreshed models; pin parser against versioned fixture tests because `debug` is unstable). Also extract `priority` (`i32`, provider sort hint) and `short_name` when present. When any visible model carries a non-zero `priority`, models are stable-sorted ascending by priority; models with priority `0` / absent go last in their original relative order.
   - **Step 3 (`acp_probe`):** If `acp_entrypoint` is `Some` (and not `RUNNER`) and Steps 1–2 did not populate capabilities, launch `acp_entrypoint.argv` in a probe-only ACP session (a missing `codex` CLI is not fatal).

2. **Claude Code (`claude` / resolved ACP entrypoint)**
   - **ACP only (`acp_probe` / `acp_live`):** If `acp_entrypoint` is `Some` (and not `RUNNER`), launch `acp_entrypoint.argv` in a probe-only ACP session (`initialize` → `session/new` → close/teardown) with `CLAUDE_CONFIG_DIR` / `CLAUDE_SECURESTORAGE_CONFIG_DIR` / 6-layer env sanitized. Documented side effect: starting a `claude-agent-acp` session initializes the adapter's bundled SDK/CLI and runs configured profile `SessionStart` hooks/MCPs.
   - **No probeable ACP entrypoint (`None` or `RUNNER`):** Do **not** invoke `--bare` (breaks OAuth/keychain subscriptions) and do **not** use undocumented `stream-json` control handshakes. Report `CAPABILITY_SOURCE_NONE` and rely on `acp_live` or `InstallAgentAdapter`.
   - Note: Do **not** skip probing based solely on `detect_auth_ready` (`account.rs` treats `settings.json` / `.claude.json` as auth-ready and macOS uses Keychain); instead let ACP `initialize` (`authMethods`) / `session/new` auth error drive `auth_required`.

3. **Antigravity (`agy` / resolved ACP entrypoint)**
   - **Step 1 (`cli_probe` — fast path):** If `agy` is on the sanitized `PATH`, run `agy --output-format json models` (`--output-format json` is a **top-level** flag and must precede `models`). `agy models` does not accept `--gemini-dir` / `--app-data-dir` (unlike `agy acp`) and reads `$HOME/.gemini`, so the probe pins `HOME=<profile.isolated_config_dir>`. That makes `<HOME>/.gemini` identical to the `--gemini-dir` path `antigravity_isolation_args` passes to `agy acp`, so ambient `~/.gemini` credentials are never read and both tracks share one profile layout. The parser (`capability/parsers/antigravity.rs`) leniently accepts a top-level array or an object with `models`, ignores unknown fields, and accepts `id`, `name` / `display_name` / `displayName`, `description`, `supported_efforts` / `thought_levels` / `thoughtLevels` (strings or `{id, name}` objects), `default_effort` / `defaultThoughtLevel`, and `short_name` / `shortName`. A sign-in prompt (`"Please sign in to view available models"`, `"not logged in"`, …) or a JSON `error` object marks the outcome `auth_required = true` with no models, and no ACP probe runs; non-JSON / failing exit falls through to Step 2.
   - **Step 2 (`acp_probe` — fallback & effort enrichment):** When Step 1 is unavailable, failed, returned no models, or returned models without efforts, launch `acp_entrypoint.argv` with `antigravity_isolation_args(profile_dir)` appended. Use ACP `InitializeResponse.auth_methods` and structured JSON-RPC error responses from `session/new` to detect `auth_required` (no stderr string-scraping). If Step 1 produced a CLI catalog, merge the two outcomes field-by-field with the ADR 0009 merge machinery: the CLI keeps `models_source = cli_probe` (so a later CLI probe can still replace the catalog), ACP contributes the default model, per-model `supported_efforts` / `default_effort`, `supports_live_model_switch`, and effort provenance. Zero hardcoded Antigravity model tables.

4. **OpenCode (`opencode` / resolved ACP entrypoint)**
   - **Step 1 (`cli_probe`):** If `opencode` is on the sanitized `PATH`, run `opencode models` (pass `--refresh` when triggered by `RefreshAgentCapabilities(force = true)`) with all four `XDG_*` roots isolated and parse `<provider>/<model>` lines.
   - **Step 2 (`acp_probe`):** If `acp_entrypoint` is `Some` (and not `RUNNER`) and Step 1 did not populate capabilities, launch `acp_entrypoint.argv` in a probe-only ACP session to discover models (via `configOptions`) and any per-model `thought_level` options (a missing `opencode` CLI is not fatal).

5. **Cursor Agent (`cursor-agent`)**
   - **Gated on verification:** Cursor capability probing stays disabled (`UnsupportedProvider`) even after Tier 2 `cursor-agent acp` verification enables ACP launch, until empirical verification confirms profile isolation via `XDG_CONFIG_HOME`/`XDG_DATA_HOME`/`CURSOR_API_KEY`, `cursor-agent models` output format, and `cursor-agent acp` stability (bare `agent` is never auto-detected).

6. **Registry & Custom Agents (`registry:<id>` / `custom:<slug>`, ADR 0010 §3.6.2)**
   - **Generic `probe_custom` (`acp_probe` / `acp_live`):** Launches `acp_entrypoint.argv` under per-agent `<isolated_config_dir>/agents/<provider_slug>/` XDG + optional `config_dir_env` isolation. When `acp_entrypoint` is `None` (or `RUNNER`), returns `CAPABILITY_SOURCE_NONE`.

---

## 4. Storage, Cache Keying, Concurrency & Invalidation

### 4.1 Persistent Cache (`redb`)

Add `capabilities_cache_v1` in `soramux-storage` (see [storage-hybrid.md](./storage-hybrid.md)):

| Table                   | Key                                                                                    | Value                                                          | Bound                                                                                                   |
| :---------------------- | :------------------------------------------------------------------------------------- | :------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------ |
| `capabilities_cache_v1` | `"{profile_id}:{runtime_kind}"`, plus `":{provider_id}"` for `registry:*` / `custom:*` | Versioned JSON/bincode envelope (`CachedCapabilityEnvelopeV1`) | One entry per `(resolved_profile_uuid, runtime_kind)` (built-ins) or `(…, provider_id)` (non-built-ins) |

Note: `profile_id` is always the resolved `ProfileId` UUID (never the literal `"default"`), which uniquely determines `AgentProvider`. Including `runtime_kind` (`HOST`, `OCI`, `APPLE_CONTAINER`, `WSL`) prevents a container session's `acp_live` capabilities from polluting or being invalidated by the host binary's fingerprint.

```rust
pub struct CachedCapabilityEnvelopeV1 {
    pub schema_version: u32,           // 1
    pub provider: AgentProvider,
    pub profile_id: String,            // Resolved ProfileId UUID
    pub runtime_kind: RuntimeKind,
    pub generation: u64,               // Monotonic CAS counter per key
    pub models: Vec<ModelOption>,      // Each carries supported_efforts + default_effort
    pub default_model_id: String,
    pub efforts: Vec<EffortOption>,    // Efforts for default_model_id (convenience mirror)
    pub default_reasoning_effort: String,
    pub supports_live_model_switch: bool,
    pub models_source: CapabilitySource,
    pub efforts_source: CapabilitySource,
    pub binary_fingerprint: String,    // Empty for non-host runtimes; skipped on container entries
    pub auth_fingerprint: String,      // Sorted "<artifact>:<size>:<mtime_ns>" for profile auth files
    pub catalog_hash: u64,             // Hash of (models incl. short_name/priority, default_model_id, efforts, default_effort, auth_required)
    pub fetched_unix_ms: i64,
    pub auth_required: bool,
    pub error_message: String,         // Sanitized before truncation (max 512 bytes)
    pub consecutive_failures: u32,
    pub next_allowed_probe_unix_ms: i64,
}
```

### 4.2 Binary & Auth Fingerprinting, TTL, and Concurrency

- **Binary fingerprint (`Host` runtime, ADR 0010 §3.6.4):** Since `detect_agents` does not run binaries (`DetectedAgent.version` is empty), `soramux_runtime::resolver::compute_binary_fingerprint` encodes `"{source}|{adapter_identity}|{fingerprint_paths(acp fingerprint_paths ∪ CLI binaries)}|cfg={override_hash:016x}"`, where each path entry is `<canonical_path>:<file_size>:<mtime_ns>` (following symlinks, sorted and deduplicated) and `override_hash` is a 64-bit FNV-1a digest over `argv` plus sorted `(key, value)` pairs of `override_env` (never storing plaintext values). Tier switches, adapter installs/upgrades, CLI upgrades, and override argv/env edits therefore invalidate cached entries automatically through the existing `fingerprints_changed` rule. Container/WSL entries skip host binary fingerprint invalidation.
- **Auth fingerprint:** Stat known auth files inside `profile.isolated_config_dir` (e.g., `auth.json`, `.credentials.json`, omitting non-auth `config.toml` so `create_profile`'s initial `config.toml` does not look authenticated) plus hash of credential key names/presence in `extra_env`. Changing auth files (e.g. user logs in or a session transitions to `IDLE`) invalidates `auth_required` and triggers a fresh probe.
- **TTL & Backoff:**
  - `acp_live` entries do **not** expire on a time TTL (only invalidated by `binary_fingerprint` change, `auth_fingerprint` change, or explicit forced refresh).
  - Probed entries (`acp_probe`, `cli_probe`, `local_cache`) have a soft TTL of **1 hour** (`3_600_000 ms`).
  - Per-key forced-refresh floor: **15 s**. Failure backoff: `30 s -> 60 s -> 120 s ...` capped at **30 min** (`1_800_000 ms`).
- **Concurrency & CAS:**
  - Single-flight per `(profile_id, runtime_kind, provider_id)` (the provider component is implicit for built-ins): concurrent refresh triggers attach to the active probe instead of spawning duplicate processes.
  - Before spawning a probe, `CapabilityRegistryActor` records `expected_generation = entry.generation`. When the probe finishes, it applies the result only if `entry.generation == expected_generation` and merges field-by-field (`models_source`, `efforts_source`), preventing an earlier slow probe from overwriting a newer `acp_live` observation.
- **Startup warm-up:** On startup, `CapabilityRegistryActor` inspects installed agents and **existing** profiles (without creating missing default profiles!) and schedules bounded background probes (max 2 concurrent) for stale/missing entries that are not in failure backoff.
- **Change-only event publishing:** Persist to `redb` and publish `DaemonEvent.capability_updated` **only** when `catalog_hash` (or `auth_required` / `error_message` / `in_flight` state) changes, preventing event-ring flooding from repeated `config_option_update` notifications.

---

## 5. Crate Boundaries & Actor Supervision

To comply with [architecture-ledger.md](../standards/architecture-ledger.md) and [actor-supervision.md](./actor-supervision.md):

- **`soramux-core`**: Pure types (`CachedCapabilityEnvelopeV1`, `CapabilitySource`, `CapabilityProbeOutcome`, `CapabilityCacheStore` trait). Remove static model/effort tables from `agent.rs`. Tighten `is_valid_option_value` to reject ASCII whitespace in addition to leading `-` and control characters.
- **`soramux-storage`**: Implement `CapabilityCacheStore` on `HotStore` (`redb` table `capabilities_cache_v1`), including `delete_capabilities_cache_for_profile(profile_id)` (prefix/runtime sweep).
- **`soramux-runtime`**:
  - Define `CapabilityProbe` trait + `HostCapabilityProbe` using `HostDriver::run_helper_bounded` and `AcpSessionHandle` (with `ProbeOnly` client capabilities and `mcp_servers = []`).
  - Pure output parsers per provider; never depends on `soramux-storage`.
- **`soramux-daemon`**:
  - **New actor `CapabilityRegistryActor`** under `RootSupervisor` (`OneForOne`):
    - **Owns:** `HashMap<(String, RuntimeKind, String), CachedCapabilityEnvelopeV1>` (provider component canonical for every entry; built-ins keep their legacy two-part storage key), cached `Vec<DetectedAgent>` + `provider_id`-keyed binary fingerprints (refreshed lazily or on demand, keeping read RPCs fast), in-flight probe set, `redb` `CapabilityCacheStore`, `Arc<dyn CapabilityProbe>`.
    - **Reads default profile without side effects:** Calls a new read-only `AccountQuotaMsg::FindDefaultProfile { provider, reply }` (returning `Option<AccountProfile>`, **never** creating directories/rows like `DefaultProfile` does). When no profile exists yet, `ListAgentCapabilities` reports `source = "none"` (`CAPABILITY_SOURCE_NONE`).
    - **Profile deletion:** `AccountQuotaActor::delete_profile` deletes `capabilities_cache_v1` directly via `ctx.hot` alongside `delete_quota_cache`, keeping the actor supervision graph acyclic (`CapabilityRegistryActor -> AccountQuotaActor` only).
    - **Replaces `SessionSupervisor` cache:** Remove `ObservedProviderCapabilities`, `RecordProviderCapabilities`, and `ObservedCapabilities` from `SessionSupervisor`. `SessionActor::apply_config_options` sends `CapabilityRegistryMsg::RecordLiveCapabilities { profile_id, provider, runtime_kind, is_scratch, initial_handshake, options }` directly to `CapabilityRegistryActor`.
    - **EventBus integration:** Publishes `DaemonEvent.capability_updated`; `EventBusActor::concerned_sessions` returns `None` (broadcast to all subscribers, matching `AskResolved` unknown-session semantics, so session-filtered streams and UI global streams both receive updates) or UI maintains an unfiltered stream.

---

## 6. ConnectRPC Contract Changes (Additive)

All changes to `proto/soramux/v1/` are strictly additive (`buf breaking` clean):

### `proto/soramux/v1/cluster.proto`

1. Keep `rpc ListAgentCapabilities(Empty) returns (ListAgentCapabilitiesResponse);` unchanged in signature.
2. Add two admin-only RPCs to `ClusterService` (excluded from `AGENT_ALLOWED_PROCEDURES` in `soramux-core::auth`; paired `Caller::Peer` rate-limited by the per-key 15 s floor):
   ```protobuf
   rpc GetProfileCapabilities(GetProfileCapabilitiesRequest) returns (ListAgentCapabilitiesResponse);
   rpc RefreshAgentCapabilities(RefreshAgentCapabilitiesRequest) returns (ListAgentCapabilitiesResponse);
   ```
   ```protobuf
   message GetProfileCapabilitiesRequest {
     AgentProvider provider = 1; // Optional; UNSPECIFIED = all providers
     string profile_id = 2;      // Optional; empty = existing default profile (no auto-create)
     string provider_id = 3;     // Optional canonical id; takes precedence over provider
   }

   message RefreshAgentCapabilitiesRequest {
     AgentProvider provider = 1; // Optional; UNSPECIFIED = all installed providers
     string profile_id = 2;      // Optional; empty = existing default profile (no auto-create)
     bool force = 3;             // Bypass soft TTL (subject to 15 s floor)
     string provider_id = 4;     // Optional canonical id; takes precedence over provider
   }
   ```
   `RefreshAgentCapabilities` **never waits for subprocess probes to complete** (preventing `CALL_TIMEOUT = 60 s` timeouts across 5 providers): it validates arguments, enqueues background probes, and immediately returns the current `ListAgentCapabilitiesResponse` with `in_flight = true` on queued entries. Completion arrives via `DaemonEvent.capability_updated`.
3. Extend `ModelOption` and `AgentCapability` additively:
   ```protobuf
   enum CapabilitySource {
     CAPABILITY_SOURCE_UNSPECIFIED = 0;
     CAPABILITY_SOURCE_NONE = 1;
     CAPABILITY_SOURCE_LOCAL_CACHE = 2;
     CAPABILITY_SOURCE_CLI_PROBE = 3;
     CAPABILITY_SOURCE_ACP_PROBE = 4;
     CAPABILITY_SOURCE_ACP_LIVE = 5;
   }

   message ModelOption {
     string id = 1;
     string name = 2;
     string description = 3;
     repeated EffortOption supported_efforts = 4; // Per-model reasoning levels
     string default_effort = 5;
   }

   message AgentCapability {
     // Existing fields 1..12 preserved; field 12 (`source` string) kept populated for compatibility
     // ("acp_live" | "acp_probe" | "cli_probe" | "local_cache" | "none") and superseded by field 17.
     string profile_id = 13;
     int64 fetched_unix_ms = 14;
     bool auth_required = 15;
     string error_message = 16;
     CapabilitySource source_kind = 17;
     bool in_flight = 18;
   }
   ```

### `proto/soramux/v1/session.proto`

Add to `DaemonEvent.payload`:

```protobuf
AgentCapability capability_updated = 19;
```

---

## 7. Security & Isolation Invariants

1. **Zero ambient credential leakage:** Probes execute exclusively with `build_sanitized_env` (`AccountEnvSpec`). Host keys are never inherited unless explicitly stored on `AccountProfile.extra_env`.
2. **Per-probe isolated scratch cwd:** Each ACP or CLI probe creates a fresh `0700` directory `<data_dir>/probe/<uuidv7>` as its `cwd` and removes it immediately after teardown, preventing concurrent probes or profile runs from colliding on `.claude/` / `.opencode/` artifacts in a shared directory.
3. **Probe capability restriction:** ACP probes advertise `fs = false`, `terminal = false`, and `mcp_servers = []`, and never call `session/prompt`.
4. **Secret redaction before truncation:** Before truncating `error_message` to 512 bytes (or logging probe stderr), strip every exact `extra_env` value (for non-trivial values >= 4 chars) and match common token patterns (`sk-*`, `Bearer <token>`, `ghp_*`, `AIza*`, JWTs `eyJ...`), replacing them with `[REDACTED]`.
5. **Federation:** `GetProfileCapabilities` and `RefreshAgentCapabilities` route through `ClusterRouterLayer` via `x-cluster-id`. Frontend query keys and `capability_updated` handlers scope caches by `(cluster_id, providerId, profile_id)` (ADR 0010 §3.6.8); `providerId` is required in the UI so sibling `custom:*` rows sharing `AGENT_PROVIDER_CUSTOM` do not collide. A `capability_updated` event carries `provider_id`, and `EventStreamManager` patches every cache whose request selects that id (or, for older callers without `provider_id`, the matching `provider` enum).

---

## 8. Web UI & CLI Behavior

1. **Unified default-profile semantics (`AgentModelPicker`):**
   - Resolve empty `profile_id` consistently across both quota snapshots and capabilities (preferring the profile named `"default"`, or clearly reflecting the selected profile).
   - Query `GetProfileCapabilities` keyed by `(clusterId, providerId, effectiveProfileId)` and subscribe to `DaemonEvent.capability_updated` matching `(clusterId, providerId, profileId)`.
   - Show a compact **Refresh** icon button (triggers `RefreshAgentCapabilities(force = true)` and displays spinner while `in_flight == true`) and an inline login hint when `auth_required == true`.
   - Derive available effort options from the **currently selected model's** `supported_efforts` (falling back to `activeAgent.efforts` only when no model is selected).
   - Keep `"Agent default"` (`model_id = ""`). Surface the **"Custom model ID…"** input **only for a legacy explicit PTY transport** (the UI-local custom-command option has no model picker), validated against `is_valid_option_value` rules (no leading `-`, no whitespace, no control characters).
2. **Live Session Picker (`SessionModelPicker`):**
   - Stop reading global `useAgentCapabilities()`. Instead, parse the live session's own `session.acpInitJson` (`configOptions` for `Model` and `ThoughtLevel` categories) directly so live switching reflects the exact options negotiated by that session's running ACP agent in its project/container environment.
   - Omit the Refresh button and custom model ID input from `SessionModelPicker`.
3. **CLI (`soramux`):**
   - `soramux cluster capabilities [--provider <p>] [--profile <id>] [--refresh]` prints per-model efforts, `source_kind`, `in_flight`, `auth_required`, and `fetched_unix_ms`.

---

## 9. Testing & Verification Plan

1. **Core validation & isolation tests (`soramux-core`):**
   - `is_valid_option_value` rejects spaces/tabs in addition to leading `-` and control chars.
   - `build_sanitized_env` isolates `XDG_DATA_HOME` (and `XDG_STATE_HOME` / `XDG_CACHE_HOME`) for OpenCode and Cursor; `CREDENTIAL_ENV_KEYS` includes `CURSOR_API_KEY`.
2. **Parser & redaction tests (`soramux-runtime`):**
   - Fixture tests for Codex (`models_cache.json` streaming parser, `codex debug models`, and `priority` sort), OpenCode (`opencode models`), Antigravity (`agy --output-format json models` authenticated / unauthenticated / malformed), and Cursor (`cursor-agent models` once verified).
   - Host-probe integration tests verifying the `agy` CLI invocation uses `--output-format json models` with `HOME=<profile_dir>` (never ambient `~/.gemini`), that a CLI catalog with efforts skips ACP, that CLI models without efforts are enriched from `agy acp` (with `antigravity_isolation_args`), that auth-required CLI output never spawns ACP, and that malformed CLI output falls back to ACP.
   - Secret redaction tests verifying `extra_env` values and bearer/`sk-`/`ghp_`/JWT tokens are masked before truncation.
3. **Storage & auth tests (`soramux-storage`, `soramux-core`):**
   - `capabilities_cache_v1` round-trip, CAS generation handling, and cleanup on `delete_profile`.
   - `auth.rs` negative tests confirming `AGENT_ALLOWED_PROCEDURES` rejects `GetProfileCapabilities` and `RefreshAgentCapabilities` for scoped agent tokens.
4. **Actor & E2E tests (`soramux-daemon`):**
   - `CapabilityRegistryActor` tests with mock `CapabilityProbe`: cache hit, `binary_fingerprint` / `auth_fingerprint` invalidation, single-flight coalescing, `RefreshAgentCapabilities` immediate `in_flight` return, backoff, field-level merge (`cli_probe` models + `acp_live` efforts), and `generation` CAS preventing slow probe overwrite.
   - Mock ACP E2E test (`acp_daemon_e2e.rs`) verifying an ACP probe sends `initialize` + `session/new`, **never** sends `session/prompt`, advertises `fs = false` / `terminal = false` / `mcpServers = []`, and updates capabilities in `redb`; verify existing `acp_daemon_e2e.rs` tests pass after removing hardcoded `DEFAULT_AGENTS` models.
   - Update `daemon_e2e.rs` assertions that previously expected hardcoded `"sonnet"`.
5. **Repo gates:** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo xtask ledger`, `pnpm proto:lint && pnpm proto:gen`, and frontend checks.
