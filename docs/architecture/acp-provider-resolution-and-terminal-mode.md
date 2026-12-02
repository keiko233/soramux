# Dynamic ACP Provider Resolution & Terminal Mode Architecture

> Status: Proposed · Canonical source: docs/SPEC.md §2.1, §2.5, §5, §6 · Related: [ADR 0006](../adr/0006-acp-native-agent-integration.md), [ADR 0009](../adr/0009-dynamic-agent-capability-discovery.md), [ADR 0010](../adr/0010-acp-provider-resolution-and-terminal-mode.md), [ACP Integration](../protocols/acp-integration.md), [ConnectRPC & PTY Protocols](../protocols/connectrpc-and-pty.md), [Agent Capability Discovery](./agent-capability-discovery.md)

soramux is ACP-native ([ADR 0006](../adr/0006-acp-native-agent-integration.md)), yet today its agent launcher is hardcoded, fails to drive `claude` / `codex` over ACP without manual global adapter installation, and silently falls back to a degraded Agent-PTY transport that conflates **agent orchestration** with **interactive terminal access**.

This specification defines:

1. A **configurable, ACP-Registry-aware provider resolution chain** that drives `claude`, `codex`, `agy`, `opencode`, `cursor`, and arbitrary custom/registry ACP agents over ACP deterministically without polluting global `PATH`.
2. **Retiring silent Agent-PTY fallback** in favor of an explicit, operator-only **Terminal mode** (interactive workspace/sandbox shell PTY available across all sessions, including active and failed ACP sessions, plus standalone Terminal sessions).

> **Governance note:** Changing `AGENT_TRANSPORT_UNSPECIFIED` semantics (retiring silent PTY fallback) and allowing an ACP session to own an optional operator shell PTY amends [ADR 0006](../adr/0006-acp-native-agent-integration.md) and [SPEC.md](../SPEC.md) §2.1 / §2.5. Keying non-built-in agents' capability cache entries by `provider_id` and driving capability probes from the resolved launch plan extends (does not reverse) the **Accepted** [ADR 0009](../adr/0009-dynamic-agent-capability-discovery.md). [ADR 0010](../adr/0010-acp-provider-resolution-and-terminal-mode.md) records both decisions; it **must be Accepted before Milestone 1 modifies `proto/soramux/v1/` and before Milestone 2 flips `allow_pty_fallback = false`**, and all referencing docs/proto comments listed in §8.1 must be updated in the same change.
>
> **Baseline:** This revision is written against `main` after ADR 0009 landed (`CapabilityRegistryActor`, redb `capabilities_cache_v1`, `HostCapabilityProbe`, static model/effort tables removed). Every proposed protobuf tag below was re-derived from `proto/soramux/v1/*.proto` on that baseline (§6).

---

## 1. Problem Statement & Current Gaps

1. **Compile-time hardcoded launch table:**
   ADR 0009 removed the static model/effort catalogs, but `soramux_core::agent::DEFAULT_AGENTS` still hardcodes the **launch** table (`acp_command` / `tui_command` per provider; Cursor has `acp_command: None`). `DaemonConfig`, `soramux_runtime::host::detect_agents_in`, `CapabilityRegistryActor` (`SystemCapabilityHostEnv::detect_agents_and_fingerprints`), and `SessionSupervisor::resolve_launch` all read the static slice directly. There is no user config file, no ACP Registry support, and no way to register third-party ACP agents (e.g., Goose, Cline, Grok, Pi, or internal agents).
2. **`claude` and `codex` cannot use ACP out-of-the-box:**
   Neither `claude` nor `codex` CLI provides a native `acp` subcommand (`claude` exposes `-p --output-format stream-json --input-format stream-json`; `codex` exposes `codex app-server`). Meanwhile `host::detect_agents_in` only checks `PATH` for bare `claude-agent-acp` / `codex-acp` binaries. On machines where `claude`, `codex`, and `node`/`npx` are installed without globally installing the `@agentclientprotocol/*` adapter packages, `detect_agents()` reports `acp_available = false`, `pty_available = true`, and `SessionSupervisor` silently launches them in PTY mode.
3. **Custom & Registry ACP discovery gaps:**
   While `SessionSupervisor::resolve_launch` already honors `custom_command` with an explicit `AGENT_TRANSPORT_ACP`, `CapabilityRegistryActor` (`custom_capability` in `crates/soramux-daemon/src/actors/capability.rs`) hardcodes a single `AGENT_PROVIDER_CUSTOM` row with `acp_available = false, pty_available = true`, `HostCapabilityProbe` rejects `AGENT_PROVIDER_CUSTOM` with `UnsupportedProvider`, and `CreateSessionRequest` has no canonical string `provider_id` for Registry/custom ACP agents. Because `capabilities_cache_v1` is keyed by `(profile_id, runtime_kind)` and every custom agent shares `AGENT_PROVIDER_CUSTOM`, two custom agents on the same profile would collide on one cache entry.
4. **Conflation of Agent Transport PTY and Interactive Terminal:**
   - Main UI (`SessionView` in `packages/web-ui/src/routes/(main)/_main/_modules/session-view.tsx`) renders `PtyTerminalPanel` only when `session.transport == PTY`.
   - Inspector's Terminal tab (`packages/web-ui/src/routes/(inspector)/inspector/$sessionId/terminal.tsx`) unconditionally opens `/ws/pty?session_id=<id>`, which `ws_pty.rs` rejects on ACP sessions (`"not a PTY session; ACP sessions stream through WatchEvents"`).
   - Running an agent TUI inside a PTY loses structured transcripts, permission prompts (`AskKind::PERMISSION`), live model/effort switching, usage accounting, and ADR 0009 `acp_live` capability observation, while still leaving ACP users without a working Terminal tab.
5. **Capability probes and sessions resolve agents independently:**
   `HostCapabilityProbe` (`crates/soramux-runtime/src/capability/host.rs`) looks up `claude-agent-acp` / `codex-acp` / `agy` / `opencode` on the sanitized `PATH` itself (`resolve_binary`), while sessions use `SessionSupervisor::resolve_launch`, and `CapabilityRegistryActor`'s host `binary_fingerprint` stats only the `DEFAULT_AGENTS` `acp_command[0]` / `tui_command[0]` programs found on `PATH`. Once adapters can come from overrides, the tool cache, or a pinned runner, the probe would discover a different agent (or none) than the session actually launches, and installing/upgrading an adapter would not invalidate the cached capabilities.

---

## 2. Design Principles (Aligned with T3 Code, Zed, JetBrains, and ACP Registry)

Drawing from **T3 Code** (`pingdotgg/t3code`: native drivers + `acpRegistry` tool cache + Local ACP command + separate shell terminal), **Zed** (`external_agents/` cache + `agent_servers` overrides), and **JetBrains** (`~/.jetbrains/acp.json` + Registry):

1. **ACP-first, no silent PTY downgrade:**
   An AI agent session must use ACP (or a native structured protocol adapted behind soramux's ACP/transcript interface). Once Terminal mode and UI remediation land in Milestone 2, if no ACP entrypoint can be resolved, `AGENT_TRANSPORT_UNSPECIFIED` **fails with `FAILED_PRECONDITION` and structured remediation hints** rather than silently spawning a degraded PTY agent session.
2. **Exact-pinned, lockfile-deterministic adapter resolution:**
   `claude` and `codex` adapters (`@agentclientprotocol/claude-agent-acp`, `@agentclientprotocol/codex-acp`) resolve via exact pinned versions and bundled lockfiles shipped with soramux (or explicitly overridden by the operator), preferring pre-installed Tier 3 tool caches over on-the-fly `npx` execution. **Never pull unpinned `@latest` automatically.**
3. **Registry-standard distribution without polluting global `PATH`:**
   Support the canonical ACP Registry (`https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json`, supporting `binary`, `npx`, and `uvx` distributions) with explicit operator-triggered sync/install, HTTPS + SHA-256 verification, and version-pinned local tool storage confined strictly inside `<data_dir>/tools/`.
4. **Decouple Terminal Mode from Agent Transport:**
   Every session owns a `working_dir` (and optional sandbox); **Terminal mode** is an on-demand, **operator-only** interactive shell PTY inside that session's `RuntimeDriver`, independent of `AcpClientActor`. Standalone Terminal sessions (`AGENT_TRANSPORT_TERMINAL = 3`) let operators open a shell in a project/worktree without starting an AI agent or needing an `AccountProfile`.
5. **Preserve ADR 0006 & Architecture Ledger boundaries:**
   Southbound ACP communication stays strictly on `agent-client-protocol` (`v1`, `v2` behind a future cargo feature); `soramux-core` stays pure (it already depends on `serde` since ADR 0009, but takes no `toml`/`tokio`/network deps); `soramux-runtime` makes no in-process network calls and never touches SQLite or daemon actors directly.
6. **One resolution, two consumers (ADR 0009 integration):**
   A session launch and a capability probe for the same `(provider_id, profile, runtime)` must use the **same** resolved ACP entrypoint, and the capability cache must be invalidated whenever that resolution changes (§3.6).

---

## 3. Tiered Provider & ACP Resolution Chain

### 3.1 Built-in Provider Catalog & Dynamic `provider_id`

Keep `AgentProvider` enum values (`1..=5, 99`) for wire compatibility, and introduce a canonical string `provider_id`:

- Built-ins map 1:1 to canonical IDs: `"claude_code"`, `"codex"`, `"antigravity"`, `"opencode"`, `"cursor"`.
- Registry-installed agents use `"registry:<agent_id>"` (e.g., `"registry:goose"`).
- User-defined custom agents use `"custom:<slug>"` (e.g., `"custom:my-agent"`).
- Standalone terminal sessions use `"terminal"`.

When `provider_id` is supplied on `CreateSessionRequest`, it takes precedence over `AgentProvider`; for `registry:*`, `custom:*`, and `"terminal"`, `Session.provider` is stored as `AGENT_PROVIDER_CUSTOM`.

| `provider_id` | Native ACP on `PATH`             | Pinned Official ACP Adapter                                                  | Underlying CLI (Terminal / Auth)                                                                                                            |
| :------------ | :------------------------------- | :--------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------ |
| `claude_code` | `claude-agent-acp`               | `@agentclientprotocol/claude-agent-acp@0.114.0` (Tier 3/4)                   | `claude` (optional; adapter bundles `@anthropic-ai/claude-agent-sdk` `0.3.333` and shares `CLAUDE_CONFIG_DIR` / `~/.claude` auth)           |
| `codex`       | `codex-acp`                      | `@agentclientprotocol/codex-acp@2.13.0` (Tier 3/4; wraps `codex app-server`) | `codex` (optional; adapter bundles `@openai/codex` via npm and uses `CODEX_PATH` only if overridden; shares `CODEX_HOME` / `~/.codex` auth) |
| `antigravity` | `agy acp`                        | Registry `antigravity-acp` (`agy acp`)                                       | `agy`                                                                                                                                       |
| `opencode`    | `opencode acp`                   | `opencode acp` (binary)                                                      | `opencode`                                                                                                                                  |
| `cursor`      | `cursor-agent acp` / `agent acp` | Config override / verified native `acp` subcommand                           | `cursor-agent` / `agent`                                                                                                                    |

> **Important upstream package behavior (verified on npm 2026-12-03):**
>
> - `@agentclientprotocol/claude-agent-acp@0.114.0` bundles `@anthropic-ai/claude-agent-sdk` (`0.3.333`) directly rather than executing the user's `claude` binary (expect version skew vs standalone `claude`, though both share `CLAUDE_CONFIG_DIR`).
> - `@agentclientprotocol/codex-acp@2.13.0` depends on `@openai/codex ^0.172.0` (`CODEX_PATH` is optional, entrypoint `dist/index.js`) and downloads a large native Codex binary on install. It also depends on `open` for browser login; soramux **must** inject `NO_BROWSER=1` in headless daemon launches so auth prompts return `AcpAuthRequired` / URL notices instead of attempting to open a GUI browser.
> - Because `codex-acp`'s transitive dependencies use caret/tilde ranges (`^0.172.0`, `~2.12.0`), running `npm install @agentclientprotocol/codex-acp@2.13.0` without a lockfile is non-deterministic. soramux ships bundled lockfiles (`package-lock.json` under `crates/soramux-daemon/assets/locks/`) for built-in pinned npm adapters and installs Tier 3 via `npm ci` (or `--before` timestamp fallback when installing arbitrary Registry `npx` entries without a bundled lockfile).
> - If zero-Node environments for Codex become a priority later, a lightweight Rust ACP shim over `codex app-server` can be added as an internal Tier 2.5 adapter without changing the daemon contract.

### 3.2 Four-Tier Resolution Priority (Daemon Resolver → Runtime)

The daemon builds one immutable, versioned **`AgentCatalog`** snapshot (built-in defaults + `agents.toml` + SQLite `custom_agents` + SQLite `installed_adapters` + cached Tier 2 verification flags) and publishes it through `SharedCtx` (`Arc<std::sync::RwLock<Arc<AgentCatalog>>>`, swapped atomically; readers clone the inner `Arc` and never hold the lock across `.await`). `SessionSupervisor`, `CapabilityRegistryActor`, and `ClusterRpc` all read the same snapshot, and pass pre-merged data into the pure `soramux-runtime` resolver — `soramux-runtime` never reads SQLite or daemon actors directly. Each snapshot carries a monotonically increasing `catalog_generation`; every rebuild (`ReloadAgentConfig`, `SIGHUP`, `UpsertCustomAgent`, `RemoveCustomAgent`, a completed `InstallAgentAdapter` job, a finished Tier 2 verification) sends `CapabilityRegistryMsg::CatalogChanged` so the registry re-runs detection and fingerprinting (§3.6).

For any requested `provider_id`, `resolve_acp_launch` evaluates tiers in strict order:

1. **Tier 1 — User Config (`agents.toml`) & SQLite `custom_agents` Override:**
   Explicit `acp_command` / `args` / `env` for `provider_id`. Allows pinning local builds, setting `CLAUDE_AGENT_ACP_EXPERIMENTAL_V2=0`, or configuring custom ACP agents.
2. **Tier 2 — Native `PATH` Entrypoint:**
   Probe native ACP binary/subcommand (`agy acp`, `opencode acp`, `cursor-agent acp` / `agent acp`, or globally installed `claude-agent-acp` / `codex-acp`).
   - **Probing separation:** `detect_agents()` (called by `GetClusterInfo`, and by `CapabilityRegistryActor::refresh_detection` behind `ListAgentCapabilities` / `GetProfileCapabilities`) **never spawns subprocesses or hits the network** — it performs pure `< 5 ms` `PATH` / filesystem `stat` checks. For CLIs where the `acp` subcommand depends on version (`cursor-agent`, `agy`, `opencode`), `<bin> --help` subcommand verification runs as a background `HostDriver::run_helper_bounded` task owned by `CapabilityRegistryActor` (in-memory, keyed by the same `<canonical_path>:<size>:<mtime_ns>` string `fingerprint_paths` already produces; not persisted), and the verification flags are folded into the next `AgentCatalog` snapshot. A bare `agent` binary is never auto-detected (too generic; ADR 0009 §3.2) — only via an `agents.toml` override.
3. **Tier 3 — Managed ACP Registry Tool Cache (`<data_dir>/tools/<agent_id>/<version>/<target>/`):** _(Recommended path)_
   Resolves adapters installed via `InstallAgentAdapter` (from SQLite `installed_adapters` passed by daemon):
   - **`binary` distribution:** resolves `<install_dir>/<cmd>` directly.
   - **`npx` distribution** (including bundled-lockfile installs of `claude-agent-acp@0.114.0` and `codex-acp@2.13.0` under `<data_dir>/tools/<agent_id>/<version>/npm/`): resolves **`node <package_bin_entrypoint.js>`** directly (e.g., `dist/index.js`) instead of `npx` / `npx.cmd`. This gives instant offline startup and completely avoids Windows `.cmd` shell-escaping hazards (CVE-2024-24576).
   - **`uvx` distribution:** resolves the tool binary inside `<data_dir>/tools/<agent_id>/<version>/venv/bin/<cmd>` on Unix or `<data_dir>/tools/<agent_id>/<version>/venv/Scripts/<cmd>.exe` on Windows (created via `uv venv` + `uv pip install` or isolated `UV_TOOL_DIR`).
4. **Tier 4 — Pinned Runner Fallback (`npx` / `uvx`):** _(Convenience bootstrap when Tier 3 is not yet installed)_
   Active only when `auto_runner_fallback = true` (default **true**) and `npx` + `node` (or `uvx`) are found on `PATH` (or `[acp].node_bin_dir`):
   - **Strict version pinning:** Invokes exact pinned coordinates compiled into soramux (`@agentclientprotocol/claude-agent-acp@0.114.0`, `@agentclientprotocol/codex-acp@2.13.0`, or `pkg==ver` for `uvx`) unless overridden by an exact pin in `agents.toml`.
   - **Non-interactive & no stdout pollution:**
     - Always pass `--yes` (`npm_config_yes=true`) to `npx` because child `stdin` is bound to the ACP JSON-RPC pipe (`npx` must never wait on an install prompt).
     - Pass `--prefer-offline` so `npx` reuses soramux's isolated `npm_config_cache` without network traffic whenever already cached, without relying on fragile npm cache index probing.
     - Always set `npm_config_loglevel=error`, `npm_config_foreground_scripts=false`, `npm_config_update_notifier=false`, `npm_config_audit=false`, `npm_config_fund=false` (never rely on `--quiet` on `npx`, and suppress install-script stdout pollution).
   - **Windows `.cmd` safety:** When Tier 4 must run `npx` on Windows, resolve `npm`'s JS CLI and launch `node.exe <npm-cli.js> exec --yes --prefer-offline -- <pinned_pkg>` directly rather than spawning `npx.cmd` via `cmd.exe`, eliminating `.cmd` argument-injection risks entirely.
   - **Profile-agnostic detection:** `detect_agents()` reports `acp_available = true` when a Tier 1–4 entrypoint/runner is present; auth readiness continues to be tracked per profile in `AccountQuotaActor` / `CapabilityRegistryActor` (`AgentCapability.auth_required`).

> **Mandatory Async Adapter Preparation for Large Packages:**
> Because `@agentclientprotocol/codex-acp` downloads `@openai/codex` on first install and routinely exceeds `CALL_TIMEOUT` / `agent_start_timeout` (`60 s`, `crates/soramux-daemon/src/context.rs:37`), the UI must invoke the async `InstallAgentAdapter` job (§6) to populate Tier 3 _before_ `CreateSession` whenever `resolution_source == RESOLUTION_SOURCE_RUNNER` (Tier 4), displaying live download/install progress from `DaemonEvent`.

### 3.3 Environment Isolation, Proxies & Version Managers

Update `build_sanitized_env` in `soramux-core::runtime`:

1. **Proxy & TLS CA passthrough (`BASE_ENV_ALLOWLIST`):**
   Add `HTTPS_PROXY`, `HTTP_PROXY`, `NO_PROXY`, `https_proxy`, `http_proxy`, `no_proxy`, `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE` so `InstallAgentAdapter` and Tier 4 runners work behind corporate proxies and custom CAs.
2. **Isolated npm & uv caches/configs (`HostDriver` runner launches only):**
   - **npm:** Set `npm_config_cache=<data_dir>/cache/npm` and `npm_config_userconfig=<data_dir>/cache/npmrc` (generated empty, or populated with `[acp].npm_registry` if configured) so host `~/.npm` and `~/.npmrc` auth tokens never leak into isolated profiles while enterprise npm mirrors remain supported.
   - **uv:** Set `UV_CACHE_DIR=<data_dir>/cache/uv`, `UV_PYTHON_INSTALL_DIR=<data_dir>/cache/uv-python`, `UV_TOOL_DIR=<data_dir>/tools/<id>/<version>/uv-tools`, and `UV_TOOL_BIN_DIR=<data_dir>/tools/<id>/<version>/bin` (never touching `~/.local/bin` or `~/.local/share/uv/tools`).
   - Never inject host `<data_dir>` paths into OCI/Apple/WSL containers.
3. **`CODEX_PATH` & `NO_BROWSER`:**
   Inject `NO_BROWSER=1` for `codex` ACP launches. Optionally pass `CODEX_PATH=<resolved codex>` only when the user opts in via `agents.toml` (`use_host_codex_binary = true`).
4. **Version managers (`nvm` / `fnm` / `volta`):**
   Daemon services often start without interactive shell `PATH`. Allow `[acp].node_bin_dir` in `agents.toml` so operators can point soramux directly at their Node runtime without altering system `PATH`.

### 3.4 Profile, Capability Discovery & Env Isolation for `registry:*` and `custom:*`

1. Any `registry:*` or `custom:*` `provider_id` maps to `AgentProvider::AGENT_PROVIDER_CUSTOM` on `AccountProfile` (`resolve_profile` selects the matching `profile_id` or default `CUSTOM` profile).
2. Custom/Registry agent specs may declare `config_dir_env` (defaulting to `"XDG_CONFIG_HOME"` when omitted); `build_sanitized_env` maps `config_dir_env -> isolated_config_dir` alongside profile `extra_env`.
3. **Capability discovery:** `registry:*` and `custom:*` agents participate in ADR 0009 discovery through a `provider_id`-qualified cache key and the shared resolved entrypoint; see §3.6.

### 3.5 Container / Sandbox Runtimes (`OciDriver`, `AppleContainerDriver`, `WslDriver`)

- Host `npx` and host Tier 3 caches are **never** assumed available inside OCI containers.
- Container sessions resolve Tiers 1–2 against `container_acp_command` in `agents.toml` (or built-in image entrypoints), with optional read-only bind-mount of `<data_dir>/tools/` only when target OS/arch matches (`linux/<arch>`) and explicitly enabled. `OciDriver` keeps its own `oci::cache_env` (`PNPM_STORE_DIR` / `npm_config_store_dir` in `crates/soramux-runtime/src/oci.rs:471-480`) without host path leakage.
- `WslDriver` probes inside the target WSL distro (`wsl -d <distro> -- which ...`) rather than Windows host `PATH`.

### 3.6 Integration with Dynamic Capability Discovery (ADR 0009)

[ADR 0009](../adr/0009-dynamic-agent-capability-discovery.md) is Accepted and implemented; this spec extends it without changing its read-path, merge, TTL, CAS, or event semantics.

1. **Shared resolved entrypoint.** `soramux-runtime` exposes a pure resolver `resolve_acp_entrypoint(&AgentCatalog-derived inputs, provider_id, runtime_kind, &ResolverEnv) -> AcpResolution` that returns either `Unavailable { install_hint, runner_available }` or a `ResolvedAcpEntrypoint`:
   ```rust
   pub struct ResolvedAcpEntrypoint {        // soramux-core (pure data)
       pub provider_id: String,              // "claude_code", "registry:goose", "custom:my-agent"
       pub argv: Vec<String>,                // profile-independent; e.g. ["node", "<tools>/.../dist/index.js"]
       pub env: BTreeMap<String, String>,    // resolver-owned vars (NO_BROWSER, npm_config_*, UV_*), merged after build_sanitized_env
       pub source: ResolutionSource,         // USER_OVERRIDE | NATIVE_PATH | REGISTRY_CACHE | RUNNER
       pub adapter_identity: String,         // e.g. "npm:@agentclientprotocol/claude-agent-acp@0.114.0", "binary:goose@1.2.0", "path"
       pub fingerprint_paths: Vec<PathBuf>,  // files whose stat feeds binary_fingerprint (entry script, node, binary)
   }
   ```
   Profile-specific arguments (e.g. `antigravity_isolation_args(profile_dir)`) are still appended by the caller, exactly as `SessionSupervisor::resolve_launch` and `HostCapabilityProbe::probe_antigravity` do today. `SessionSupervisor::resolve_launch` and `CapabilityRegistryActor::maybe_enqueue_probe` both call this resolver against the same `AgentCatalog` snapshot.
2. **Probe uses the resolved entrypoint.** `CapabilityProbeRequest` (`crates/soramux-runtime/src/capability/mod.rs`) gains `provider_id: String` and `acp_entrypoint: Option<ResolvedAcpEntrypoint>`. Every ACP step in `HostCapabilityProbe` (`probe_codex` step 3, `probe_claude`, `probe_antigravity`, `probe_opencode` step 2, and the new generic `probe_custom` for `registry:*` / `custom:*`) launches `acp_entrypoint.argv` (+ `env`) instead of calling `resolve_binary("claude-agent-acp" | "codex-acp" | …)`. CLI catalog steps (`codex debug models`, `opencode models`, Codex `models_cache.json`) keep resolving the provider's own CLI on the sanitized `PATH` — they describe the CLI's catalog, not the adapter. When `acp_entrypoint` is `None`, ACP steps are skipped (Claude reports `CAPABILITY_SOURCE_NONE`; other chains fall through as today).
3. **Runner entrypoints are never auto-probed.** If the resolution `source == RESOLUTION_SOURCE_RUNNER` (Tier 4), the daemon sets `acp_entrypoint = None` for **background/warm-up probes** and for non-forced refreshes, because a first `npx` run can download hundreds of MB and would blow `ACP_PROBE_TIMEOUT`; the capability row carries `resolution_source = RUNNER` and `install_hint` instead. `RefreshAgentCapabilities(force = true)` also does not probe a runner — the UI's remedy is `InstallAgentAdapter` (§4.2). Sessions launched via a runner still contribute `CAPABILITY_SOURCE_ACP_LIVE` through the existing `RecordLiveCapabilities` path.
4. **Fingerprint covers the resolution.** The host `binary_fingerprint` stored in `CachedCapabilityEnvelopeV1` becomes `"{source}|{adapter_identity}|{fingerprint_paths(acp fingerprint_paths ∪ CLI binaries)}|cfg={override_hash:016x}"`, where `override_hash` is an FNV-1a hash of the Tier 1 override argv + env **key names** (never values). Consequently `ReloadAgentConfig`, an adapter install/upgrade (Tier 3 version dir changes), a switch between tiers, or a CLI upgrade all invalidate cached entries through the existing `fingerprints_changed` rule; no new invalidation mechanism is introduced. `SystemCapabilityHostEnv::detect_agents_and_fingerprints` / `binary_fingerprint` are reimplemented on top of the catalog + resolver instead of `DEFAULT_AGENTS` + `find_on_path`. Container/WSL entries continue to skip host binary fingerprinting (ADR 0009).
5. **Cache key for non-built-in agents.** Built-in providers keep the ADR 0009 key `"{profile_id}:{runtime_kind}"` unchanged (no data migration). `registry:*` and `custom:*` agents use `"{profile_id}:{runtime_kind}:{provider_id}"` so several custom agents sharing an `AGENT_PROVIDER_CUSTOM` profile no longer collide. `capability_cache_key` gains a `provider_id` parameter (empty / built-in id → legacy two-part key); `CachedCapabilityEnvelopeV1` gains `#[serde(default)] provider_id: String` (`schema_version` stays `1`; old rows deserialize with `""`, meaning "built-in, implied by `provider`"). `delete_capabilities_cache_for_profile` already sweeps by the `"{profile_id}:"` prefix and covers the new keys. The registry's in-memory map, single-flight set, and CAS `generation` are re-keyed to `(profile_id, runtime_kind, provider_id)`.
6. **Read/refresh scoping.** `GetProfileCapabilitiesRequest.provider_id` / `RefreshAgentCapabilitiesRequest.provider_id` (§6) select one agent; when set, they take precedence over `provider`. `ListAgentCapabilities` returns one row per catalog entry (built-ins plus each `registry:*` / `custom:*` entry) instead of the single hardcoded `custom_capability` row. `DaemonEvent.capability_updated` rows carry `provider_id`, so the UI scopes caches by `(cluster_id, provider_id, profile_id)`.

---

## 4. Configuration, SQLite Storage & ACP Registry Specification

### 4.1 Read-Only User Config (`<data_dir>/agents.toml`) vs SQLite State

To prevent overwriting user comments or racing reloads when RPCs add/edit agents:

- **`<data_dir>/agents.toml` is strictly read-only to the daemon**, edited by humans and reloaded via `ReloadAgentConfig` RPC (or `SIGHUP` on Unix; ignored on Windows).
- **RPC-managed custom agents (`UpsertCustomAgent`, `RemoveCustomAgent`) and installed Registry tool metadata live in SQLite** (`custom_agents` and `installed_adapters` tables in migration `0004`), layered underneath `agents.toml` overrides.

Example `<data_dir>/agents.toml` (Milestone 1 defaults shown):

```toml
[acp]
registry_url = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json"
auto_runner_fallback = true
allow_pty_fallback = true    # Milestone 1 default; flips to false in Milestone 2
# node_bin_dir = "/home/user/.nvm/versions/node/v22.14.0/bin"
# npm_registry = "https://registry.npmmirror.com"

[providers.claude_code]
# acp_command = ["/opt/bin/claude-agent-acp"]
# env = { CLAUDE_AGENT_ACP_EXPERIMENTAL_V2 = "0" }

[providers.codex]
# adapter_version = "2.13.0"
# use_host_codex_binary = false

[custom_agents.my-internal-agent]
display_name = "Internal ACP Agent"
transport = "acp"             # "acp" | "terminal"
command = ["/usr/local/bin/my-agent", "--acp"]
config_dir_env = "MY_AGENT_HOME"
```

### 4.2 Official ACP Registry Sync & Verified Asynchronous Installation

- **Schema & Fetch (`SyncAcpRegistry` / `ListAcpRegistry`):**
  - Never runs automatically in `detect_agents()` or in `CapabilityRegistryActor` warm-up. Fetches `registry.json` over HTTPS (`hyper` + `hyper-util` + `tokio-rustls` + `webpki-roots` in `soramux-daemon`) only on explicit operator action, saving atomically to `<data_dir>/cache/acp-registry/registry.json`.
  - Parses canonical ACP Registry `agent.json` entries (`id`, `name`, `version`, `description`, `distribution.{binary, npx, uvx}`).
- **Asynchronous Installation (`InstallAgentAdapter`):**
  - Because binary downloads and `npm ci` / `codex-acp` installs can exceed `CALL_TIMEOUT = 60 s` (`crates/soramux-daemon/src/context.rs:37`), `InstallAgentAdapter` **validates inputs, starts a background installation task (single-flight per `(agent_id, version)`), and returns immediately** with an `InstallAgentAdapterResponse` (`job_id`, initial status). Progress (`downloading`, `verifying`, `extracting`, `installing`), completion, and failures stream over `DaemonEvent.adapter_install_updated`.
  - **`binary` distribution:** Matches `distribution.binary.<target>`, enforces `https://` for `archive`, extracts `.tar.gz`/`.tgz`/`.tar.bz2`/`.zip`/raw binary via mature crates (`tar`, `flate2`, `zip` — never hand-rolled) with strict Zip-Slip (`..`, absolute paths) and symlink-escape rejection into staging, then atomically renames into `<data_dir>/tools/<id>/<version>/<target>/`.
  - **Checksum policy:** `distribution.binary.<target>.sha256` is optional in the upstream ACP Registry schema. By default `InstallAgentAdapter` **requires `sha256`** and verifies the digest (`sha2`) before extraction; entries omitting `sha256` fail unless the operator passes `allow_unverified = true` (operator-only; rejected for agent tokens).
  - **Completion hooks:** On `ADAPTER_INSTALL_STATE_COMPLETED`, the daemon upserts `installed_adapters`, rebuilds the `AgentCatalog` snapshot, and sends `CapabilityRegistryMsg::CatalogChanged`; the changed `binary_fingerprint` (§3.6.4) marks affected cache entries stale, and the registry enqueues a bounded background probe for existing profiles of that `provider_id` (respecting the 15 s floor and backoff).
  - **`npx` / `uvx` distribution:** Installs deterministically into `<data_dir>/tools/<id>/<version>/npm/` (`npm ci` with bundled lockfile when available, else `npm install --prefix ... --before <registry_release_date>` with isolated `npm_config_cache`, `npm_config_userconfig`, `npm_config_foreground_scripts=false`, `npm_config_loglevel=error`) or isolated `uv venv` + `uv pip install` (`pkg==ver`), persisting the resolved entrypoint in SQLite `installed_adapters`.

### 4.3 SQLite Migration `0004_provider_id_and_terminal_sessions.sql`

Storage encodes enum columns using protobuf names via `.proto_name()` (`crates/soramux-storage/src/sqlite.rs:150-163,735`), e.g. `'AGENT_PROVIDER_CUSTOM'`, `'AGENT_TRANSPORT_ACP'`, `'AGENT_TRANSPORT_TERMINAL'`, and enforces `PRAGMA foreign_keys = ON` on the pool (`sqlite.rs:60-75`), with 5 foreign keys pointing at `sessions(session_id)` (`0001_initial.sql:67,87,101,113,152`).

Because `sqlx` (`0.9.1`) runs migrations inside transactions by default (where `PRAGMA foreign_keys = OFF` has no effect and `DROP TABLE sessions` fails with active FKs), migration `0004` **must start with `-- no-transaction` on line 1 (before the `-- SPDX-License-Identifier` header on line 2, per `sqlx-core` `sql.starts_with("-- no-transaction")`)** and perform an explicit FK-safe rebuild:

1. `PRAGMA foreign_keys = OFF;` → `BEGIN IMMEDIATE;`
2. Create `sessions_new` identical to `sessions` (`0001_initial.sql:54-76` + `0003` columns), keeping the self-referential FK written as `parent_session_id TEXT REFERENCES sessions (session_id)` (not `sessions_new`) so it still resolves after the rename, and changing/adding:
   - `profile_id TEXT REFERENCES account_profiles (profile_id)` (**nullable** for standalone Terminal sessions);
   - `provider_id TEXT NOT NULL DEFAULT ''` added.
3. Copy rows from `sessions` into `sessions_new`, backfilling `provider_id`:
   - `'AGENT_PROVIDER_CLAUDE_CODE'` → `'claude_code'`
   - `'AGENT_PROVIDER_CODEX'` → `'codex'`
   - `'AGENT_PROVIDER_ANTIGRAVITY'` → `'antigravity'`
   - `'AGENT_PROVIDER_OPENCODE'` → `'opencode'`
   - `'AGENT_PROVIDER_CURSOR'` → `'cursor'`
   - `'AGENT_PROVIDER_CUSTOM'` / `'AGENT_PROVIDER_UNSPECIFIED'` → `''` (empty string for legacy ad-hoc `custom_command` rows; on resume, empty `provider_id` falls back to `Session.provider` + `custom_command`).
4. `DROP TABLE sessions;` → `ALTER TABLE sessions_new RENAME TO sessions;` → recreate `idx_sessions_cluster_status_updated` and `idx_sessions_project_status`.
5. Create `custom_agents` and `installed_adapters` tables.
6. `COMMIT;` → `PRAGMA foreign_keys = ON;` → execute `PRAGMA foreign_key_check;` and **fail/abort the migration if it returns any rows** (note `PRAGMA foreign_key_check` reports violations as result rows without raising an error on its own).
7. Update `sqlite.rs` session row readers/writers to handle `Option<String>` for `profile_id` (mapping SQL `NULL` ↔ empty `Session.profile_id` on the wire) and persist/read `provider_id`.

---

## 5. Terminal Mode Separation (Retiring Agent-PTY Fallback)

### 5.1 Three Explicit Roles & Standalone Terminal Persistence

| Mode / `AgentTransport`                      | Purpose                                                                                                                   | SQLite `sessions` Encoding                                                                                                                                                  | `SessionView` Rendering                                         | Backing Channel                                          |
| :------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------ | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------- | :------------------------------------------------------- |
| **`AGENT_TRANSPORT_ACP = 1`**                | Primary AI coding session (transcript, tool calls, diffs, permission asks, live model/effort, MCP)                        | `transport = 'AGENT_TRANSPORT_ACP'`, `provider_id` set, `profile_id` NOT NULL                                                                                               | `AcpTranscriptPanel` + toggleable Terminal drawer/Inspector tab | `AcpClientActor` + optional on-demand Operator Shell PTY |
| **`AGENT_TRANSPORT_TERMINAL = 3`**           | Standalone operator shell session in a project/worktree/scratch dir (no AI agent process)                                 | `transport = 'AGENT_TRANSPORT_TERMINAL'`, `provider = 'AGENT_PROVIDER_CUSTOM'`, `provider_id = 'terminal'`, `profile_id = NULL` (or optional `profile_id` for manual login) | `PtyTerminalPanel` (`kind = PTY_KIND_TERMINAL`)                 | `PtyIoActor` (`$SHELL`)                                  |
| **`AGENT_TRANSPORT_PTY = 2`** _(Deprecated)_ | Legacy explicit raw-TUI escape hatch (only when explicitly requested or while `allow_pty_fallback = true` in Milestone 1) | `transport = 'AGENT_TRANSPORT_PTY'`                                                                                                                                         | `PtyTerminalPanel` (`kind = PTY_KIND_AGENT`)                    | `PtyIoActor` (TUI process)                               |

### 5.2 Transport Resolution & Validation Matrix

| `CreateSessionRequest.transport`                           | Milestone 1 (`allow_pty_fallback = true`)                                                      | Milestone 2 (`allow_pty_fallback = false`)                                                                                                                                                                                                                               |
| :--------------------------------------------------------- | :--------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `AGENT_TRANSPORT_UNSPECIFIED` (built-in / `provider_id`)   | ACP if resolvable (Tiers 1–4); else PTY if `tui_command` exists                                | **ACP only**; if unresolvable, fail with `FAILED_PRECONDITION` + remediation (`install_hint`, `runner_available`)                                                                                                                                                        |
| `AGENT_TRANSPORT_UNSPECIFIED` (`custom_command` non-empty) | Legacy PTY (unless `custom_agents` entry sets `transport = "acp"`)                             | If matching `custom_agents` entry sets `"acp"` → ACP; otherwise fail with `FAILED_PRECONDITION` (_"specify `AGENT_TRANSPORT_ACP` or `AGENT_TRANSPORT_TERMINAL` for custom commands"_)                                                                                    |
| `AGENT_TRANSPORT_ACP`                                      | ACP if resolvable (or `custom_command` non-empty); else `FAILED_PRECONDITION`                  | Same                                                                                                                                                                                                                                                                     |
| `AGENT_TRANSPORT_TERMINAL`                                 | **Rejected** (`UNIMPLEMENTED` / `FAILED_PRECONDITION`: _"Terminal mode ships in Milestone 2"_) | Allowed with empty `custom_command` (`$SHELL`) or non-empty `custom_command`; `profile_id` optional (if supplied with built-in `provider` or `provider_id`, applies that profile's isolated env; otherwise workspace-only sanitized env). Rejects unknown `provider_id`. |
| `AGENT_TRANSPORT_PTY`                                      | Legacy PTY (explicit opt-in)                                                                   | Legacy PTY (explicit opt-in only; deprecated)                                                                                                                                                                                                                            |

**UI & Code Cleanup in Milestone 2:**

- Remove PTY as a co-equal transport badge in [agent-model-picker.tsx](<file:///home/keiko/Code/soramux/packages/web-ui/src/routes/(main)/_main/_modules/agent-model-picker.tsx>) and [agents-settings-section.tsx](file:///home/keiko/Code/soramux/packages/web-ui/src/features/settings/agents-settings-section.tsx).
- When an agent lacks ACP, present two explicit actions:
  1. **"Install / Prepare ACP adapter"** (triggers async `InstallAgentAdapter` or opens Settings → Agents);
  2. **"Switch to Terminal mode"** (creates a standalone `AGENT_TRANSPORT_TERMINAL` session in the chosen project/worktree, passing `profile_id` if the user wants to run `claude auth login` / `codex login` for a profile).
- Remove/unify `AgentLaunchSpec::resolve_transport` in `crates/soramux-core/src/agent.rs` (exercised only by its own unit tests; the daemon uses `SessionSupervisor::resolve_launch`) and update `falls_back_to_pty_without_acp` / `every_builtin_provider_is_launchable` tests in Milestone 2.

### 5.3 Per-Session Operator Terminal & `/ws/pty` Protocol Details

1. **`AuthHandshake.kind` & Web-Token Federation Relay (`pty.proto`, `ws_pty.rs`, `soramux-sdk`):**
   - Do **not** use a URL query param (`?kind=terminal`), because the federation relay (`crates/soramux-daemon/src/rpc/ws_pty.rs`, the `format!("/ws/pty?session_id={}&cluster_id={}")` upstream URL) and `crates/soramux-sdk/src/pty.rs` reconstruct `/ws/pty?session_id=...&cluster_id=...`.
   - Add `PtyKind kind = 3;` to `AuthHandshake` in `proto/soramux/v1/pty.proto`.
   - **Critical relay fix:** In `upstream_auth` (`crates/soramux-daemon/src/rpc/ws_pty.rs`), when `ctx.is_web_token(token)` rebuilds a stripped `AuthHandshake` for a paired peer, it **must copy `kind: handshake.kind`** (currently `..Default::default()` resets extra fields to 0).
   - **`PTY_KIND_UNSPECIFIED` resolution:** When a legacy client sends `kind == PTY_KIND_UNSPECIFIED`, `ws_pty.rs` resolves it from the target session's transport: `AGENT_TRANSPORT_TERMINAL` → `PTY_KIND_TERMINAL`; `AGENT_TRANSPORT_PTY` → `PTY_KIND_AGENT`; `AGENT_TRANSPORT_ACP` → **reject** (`"specify PTY_KIND_TERMINAL to open an operator shell on an ACP session"`).
2. **Operator-Only Authorization for `PTY_KIND_TERMINAL` (Critical Security Rule):**
   - In `ws_pty.rs`'s handshake authorization (the `Caller` resolution before the `"not a PTY session"` check), scoped agent tokens (`Caller::Agent` / `SORAMUX_SESSION_TOKEN`) **must be rejected** (`auth_ack{ok=false}` + close `1008`) whenever `resolved_kind == PTY_KIND_TERMINAL` (whether targeting an `AGENT_TRANSPORT_TERMINAL` session or an `AGENT_TRANSPORT_ACP` session's Terminal mode). Only OS-authenticated local IPC operators, `--web` loopback `web_token` callers, or verified federation peer operators may open `PTY_KIND_TERMINAL`.
   - **Threat-model caveat:** Rejecting `SORAMUX_SESSION_TOKEN` on `PTY_KIND_TERMINAL` is **defense-in-depth**. On `HostDriver` (where an agent runs under the same OS user UID) or inside an OCI container that mounts the local UDS socket without TCP/token-only isolation, a compromised agent process could connect directly to the local UDS with an empty bearer token and pass `SO_PEERCRED` (`cred.uid() == getuid()`) as an operator. Full OS-level isolation between agent and operator shell requires container/UID separation (such as `OciDriver` with the restricted per-session proxy socket that rejects non-agent procedures).
3. **On-Demand Lifecycle (Including `FAILED` ACP Sessions):**
   - `SessionActor` owns an optional `terminal_io: Option<ActorRef<PtyIoMsg>>` completely separate from `Channel::Acp`.
   - When `/ws/pty` requests `PTY_KIND_TERMINAL`, `SessionActor` lazily spawns an interactive shell via `RuntimeDriver` in `working_dir` (allowed for `IDLE`, `RUNNING`, `WAITING_ASK`, `RATE_LIMITED`, **and `FAILED`** ACP sessions — so operators can run `claude auth login` or inspect files immediately after an auth failure — and torn down on `StopSession`).
   - Naming: this operator shell PTY is distinct from ACP `terminal/*` helper commands handled by `AcpTerminalActor` ([docs/protocols/acp-integration.md](../protocols/acp-integration.md)).
4. **Shell Environment & Scrollback Hygiene:**
   - **No `redb` scrollback persistence for `PTY_KIND_TERMINAL`:** Unlike legacy `PTY_KIND_AGENT`, `PTY_KIND_TERMINAL` never persists output to `redb` `pty_scrollback_v1` (avoiding writing shell history, OAuth codes, or env output to disk); it streams live output only (with an optional small ephemeral in-memory ring discarded on exit).
   - **Host vs Sandbox confinement:** On `HostDriver`, the operator shell runs as the daemon user's UID with `cwd = working_dir` and is **not** filesystem-sandboxed (`fs/*` confinement applies to ACP capabilities; OCI/Apple/WSL drivers enforce container/VM isolation).
   - **rc-file isolation trade-off:** Interactive shells (`$SHELL`) and login shells (`$SHELL -l`) source `~/.bashrc`, `~/.zshrc`, `~/.profile`, which can overwrite sanitized `CLAUDE_CONFIG_DIR` / `ANTHROPIC_API_KEY`. When `profile_id` is set on a Terminal session (e.g., for profile login), launch a non-login shell with rc-skipping flags where supported (`bash --norc --noprofile`, `zsh -f`, or `sh`) so profile isolation holds; when no `profile_id` is set (workspace convenience shell), allow normal interactive `$SHELL` startup.
   - Omit `SORAMUX_SESSION_TOKEN` from the Terminal shell environment.

---

## 6. ConnectRPC & Protobuf Contract Changes (Additive)

All updates to `proto/soramux/v1/` are strictly additive (`buf breaking` clean).

### Field Registry (re-derived from `main` after ADR 0009)

| Message / enum                                      | Tags in use on `main`                                                                                    | Added by this spec                                                                                                         |
| :-------------------------------------------------- | :------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------- |
| `AgentTransport` (`common.proto`)                   | `0..=2`                                                                                                  | `3` (`AGENT_TRANSPORT_TERMINAL`)                                                                                           |
| `ResolutionSource` (`common.proto`)                 | — (new)                                                                                                  | `0..=5`                                                                                                                    |
| `Session` (`session.proto`)                         | `1..=21` (`20`/`21` = `model_id`/`reasoning_effort`)                                                     | `22` (`provider_id`)                                                                                                       |
| `CreateSessionRequest` (`session.proto`)            | `1..=16`                                                                                                 | `17` (`provider_id`)                                                                                                       |
| `DaemonEvent.payload` (`session.proto`)             | `10..=19` (`19` = `capability_updated`, ADR 0009)                                                        | `20` (`adapter_install_updated`)                                                                                           |
| `DetectedAgent` (`cluster.proto`)                   | `1..=5`                                                                                                  | `6..=11`                                                                                                                   |
| `AgentCapability` (`cluster.proto`)                 | `1..=18` (`13..=18` = ADR 0009 `profile_id` … `in_flight`)                                               | `19..=24` (mirror of `DetectedAgent` `6..=11`)                                                                             |
| `ModelOption` (`cluster.proto`)                     | `1..=5` (ADR 0009)                                                                                       | —                                                                                                                          |
| `CapabilitySource` (`cluster.proto`)                | `0..=5` (ADR 0009)                                                                                       | —                                                                                                                          |
| `GetProfileCapabilitiesRequest` (`cluster.proto`)   | `1..=2` (ADR 0009)                                                                                       | `3` (`provider_id`)                                                                                                        |
| `RefreshAgentCapabilitiesRequest` (`cluster.proto`) | `1..=3` (ADR 0009)                                                                                       | `4` (`provider_id`)                                                                                                        |
| `ClusterService` (`cluster.proto`)                  | 8 RPCs (`GetClusterInfo` … `Ping`, incl. ADR 0009 `GetProfileCapabilities` / `RefreshAgentCapabilities`) | `SyncAcpRegistry`, `ListAcpRegistry`, `InstallAgentAdapter`, `UpsertCustomAgent`, `RemoveCustomAgent`, `ReloadAgentConfig` |
| `AuthHandshake` (`pty.proto`)                       | `1..=2`                                                                                                  | `3` (`kind`)                                                                                                               |
| `PtyKind` (`pty.proto`)                             | — (new)                                                                                                  | `0..=2`                                                                                                                    |

The implementer must re-run this derivation against `proto/soramux/v1/` immediately before landing Milestone 1; if any tag listed as free has been taken, allocate the next free tag and update this table and ADR 0010 in the same change.

### `proto/soramux/v1/common.proto`

_(Update `AGENT_TRANSPORT_UNSPECIFIED` comment in Milestone 2 when `allow_pty_fallback` flips to `false`; keep Milestone 1 comment accurate during Milestone 1.)_

```protobuf
enum AgentTransport {
  AGENT_TRANSPORT_UNSPECIFIED = 0; // Milestone 2+: resolve ACP entrypoint (FAILED_PRECONDITION if unavailable)
  AGENT_TRANSPORT_ACP = 1;         // Agent Client Protocol over stdio
  AGENT_TRANSPORT_PTY = 2;         // Deprecated raw TUI PTY escape hatch
  AGENT_TRANSPORT_TERMINAL = 3;    // Standalone operator interactive shell PTY (rejected in Milestone 1)
}

enum ResolutionSource {
  RESOLUTION_SOURCE_UNSPECIFIED = 0;
  RESOLUTION_SOURCE_USER_OVERRIDE = 1;  // agents.toml / SQLite custom_agents
  RESOLUTION_SOURCE_NATIVE_PATH = 2;    // e.g. agy acp, opencode acp, global adapter
  RESOLUTION_SOURCE_REGISTRY_CACHE = 3; // <data_dir>/tools/ verified install
  RESOLUTION_SOURCE_RUNNER = 4;         // pinned npx / uvx fallback
  RESOLUTION_SOURCE_UNAVAILABLE = 5;    // no ACP entrypoint resolved
}
```

### `proto/soramux/v1/pty.proto`

```protobuf
enum PtyKind {
  PTY_KIND_UNSPECIFIED = 0; // Resolved from session transport (AGENT for PTY, TERMINAL for TERMINAL; rejected on ACP)
  PTY_KIND_AGENT = 1;
  PTY_KIND_TERMINAL = 2;    // Operator-only interactive shell PTY (scoped agent tokens rejected)
}

message AuthHandshake {
  string bearer_token = 1;
  bool replay_scrollback = 2;
  PtyKind kind = 3;
}
```

### `proto/soramux/v1/cluster.proto`

1. Extend `DetectedAgent` (`6..=11`) and mirror identically onto `AgentCapability` (`19..=24`):
   ```protobuf
   string provider_id = 6;                 // (19 on AgentCapability)
   ResolutionSource resolution_source = 7; // (20 on AgentCapability)
   bool cli_installed = 8;                 // (21 on AgentCapability)
   bool runner_available = 9;              // (22 on AgentCapability)
   string install_hint = 10;               // (23 on AgentCapability)
   string registry_version = 11;           // (24 on AgentCapability)
   ```
2. Coordinate `GetProfileCapabilitiesRequest` / `RefreshAgentCapabilitiesRequest` (from `agent-capability-discovery.md`) to add `string provider_id = 3;` (on `GetProfileCapabilitiesRequest`) and `string provider_id = 4;` (on `RefreshAgentCapabilitiesRequest`).
3. Operator-only management RPCs on `ClusterService` (**must not be added** to `AGENT_ALLOWED_PROCEDURES` allowlist in `crates/soramux-core/src/auth.rs:20`):
   ```protobuf
   rpc SyncAcpRegistry(Empty) returns (ListAcpRegistryResponse);
   rpc ListAcpRegistry(ListAcpRegistryRequest) returns (ListAcpRegistryResponse);
   rpc InstallAgentAdapter(InstallAgentAdapterRequest) returns (InstallAgentAdapterResponse);
   rpc UpsertCustomAgent(UpsertCustomAgentRequest) returns (AgentCapability);
   rpc RemoveCustomAgent(RemoveCustomAgentRequest) returns (Empty);
   rpc ReloadAgentConfig(Empty) returns (ListAgentCapabilitiesResponse);

   enum AdapterInstallState {
     ADAPTER_INSTALL_STATE_UNSPECIFIED = 0;
     ADAPTER_INSTALL_STATE_QUEUED = 1;
     ADAPTER_INSTALL_STATE_DOWNLOADING = 2;
     ADAPTER_INSTALL_STATE_VERIFYING = 3;
     ADAPTER_INSTALL_STATE_EXTRACTING = 4;
     ADAPTER_INSTALL_STATE_INSTALLING_DEPS = 5;
     ADAPTER_INSTALL_STATE_COMPLETED = 6;
     ADAPTER_INSTALL_STATE_FAILED = 7;
   }

   message AcpRegistryEntry {
     string id = 1;            // Registry id (maps to provider_id "registry:<id>")
     string name = 2;
     string version = 3;
     string description = 4;
     string distribution_kind = 5; // "binary" | "npx" | "uvx"
     bool sha256_present = 6;
     bool installed = 7;
     string installed_version = 8;
   }

   message ListAcpRegistryRequest {
     string query = 1; // Optional substring filter
   }

   message ListAcpRegistryResponse {
     repeated AcpRegistryEntry entries = 1;
     int64 synced_unix_ms = 2;
   }

   message InstallAgentAdapterRequest {
     string agent_id = 1; // Built-in id ("claude_code", "codex") or registry id
     string version = 2;  // Optional exact version; empty = pinned/registry latest
     bool allow_unverified = 3; // Required when upstream binary omits sha256
   }

   message AdapterInstallEvent {
     string job_id = 1;
     string agent_id = 2;
     string version = 3;
     AdapterInstallState state = 4;
     string message = 5; // Status or sanitized error
   }

   message InstallAgentAdapterResponse {
     AdapterInstallEvent job = 1;
   }

   message UpsertCustomAgentRequest {
     string slug = 1;           // Produces provider_id "custom:<slug>"
     string display_name = 2;
     AgentTransport transport = 3; // AGENT_TRANSPORT_ACP or AGENT_TRANSPORT_TERMINAL
     repeated string command = 4;
     map<string, string> env = 5;
     string config_dir_env = 6; // Defaults to "XDG_CONFIG_HOME"
   }

   message RemoveCustomAgentRequest {
     string slug = 1;
   }
   ```

### `proto/soramux/v1/session.proto`

- On `CreateSessionRequest`: `string provider_id = 17;` (reuse existing `transport` for ACP vs Terminal).
- On `Session`: `string provider_id = 22;` (fields `1..=21` preserved).
- On `DaemonEvent.payload`: `AdapterInstallEvent adapter_install_updated = 20;` (`19` reserved by `agent-capability-discovery.md`).

---

## 7. Crate Boundaries & Dependencies

Following [architecture-ledger.md](../standards/architecture-ledger.md):

| Crate                                           | Responsibilities                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | Dependency Impact                                                                                                                                                                                                                                                                          |
| :---------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `soramux-core`                                  | Pure structs (`AgentCatalog`, `AgentLaunchConfig`, `ResolvedAcpEntrypoint`, `RegistryEntry`), `ResolutionSource`, `build_sanitized_env` updates (`BASE_ENV_ALLOWLIST` proxy/CA vars, `npm_config_*` / `UV_*` isolation), `capability_cache_key(profile_id, runtime_kind, provider_id)` and `CachedCapabilityEnvelopeV1.provider_id` (§3.6.5).                                                                                                                                                                                                                    | **No new deps** (keeps existing `soramux-proto`, `serde`, `thiserror`, `uuid`; no `toml`, `tokio`, or network crates).                                                                                                                                                                     |
| `soramux-storage`                               | Migration `0004_provider_id_and_terminal_sessions.sql` (`sessions.provider_id`, nullable `sessions.profile_id`, `custom_agents`, `installed_adapters`), updated `sqlite.rs` session mappers, `HotStore` `CapabilityCacheStore` honoring the `provider_id`-qualified key (no redb table change).                                                                                                                                                                                                                                                                  | Existing `sqlx` / `redb`.                                                                                                                                                                                                                                                                  |
| `soramux-runtime`                               | Pure `stat`-only `detect_agents` (using pre-merged daemon inputs & cached capability/adapter records), Tier 1–4 `resolve_acp_entrypoint`, `HostCapabilityProbe` consuming `CapabilityProbeRequest.acp_entrypoint` + generic `probe_custom`, `node <entrypoint>` / Windows `node <npm-cli.js>` launch, safe archive extraction (Zip-Slip/symlink safe), on-demand shell PTY spawn, container/WSL probing. **No in-process network calls** (no HTTP client in runtime; subprocess `npm`/`uv`/`npx`/`uvx` runs only under daemon-invoked install or Tier 4 launch). | Add `tar`, `flate2`, `zip` (mature community crates per AGENTS.md Rule 1).                                                                                                                                                                                                                 |
| `soramux-daemon`                                | `AgentCatalog` snapshot in `SharedCtx`, `agents.toml` TOML parsing, `SyncAcpRegistry` HTTPS client + SHA-256 verification, async `InstallAgentAdapter` job manager + `DaemonEvent` emission, `SessionSupervisor` resolver, `CapabilityRegistryActor` catalog-driven detection/fingerprints + `CatalogChanged` + `provider_id`-keyed entries, `SessionActor` dual `AcpClientActor` + optional operator `terminal_io`, `ws_pty.rs` operator-only `PTY_KIND_TERMINAL` + `upstream_auth` `kind` copy.                                                                | Add `toml` and `webpki-roots` (or `rustls-native-certs`); wire existing workspace `rustls`, `tokio-rustls`, `hyper-util`, and `sha2` into `soramux-daemon/Cargo.toml` (reusing `soramux-transport` HTTPS/TLS client helpers where practical instead of introducing redundant HTTP stacks). |
| `soramux-sdk`, `soramux-cli`, `packages/web-ui` | SDK `PtyConnection::connect_with_kind`, `soramux agents` CLI commands, Web UI ACP-first picker, async adapter install progress, Terminal tab/mode across all sessions.                                                                                                                                                                                                                                                                                                                                                                                           | Existing deps.                                                                                                                                                                                                                                                                             |

---

## 8. Migration, Doc Sync & Verification Plan

### 8.1 Mandatory Documentation & Comment Sync

Any implementation PR altering `AGENT_TRANSPORT_UNSPECIFIED` semantics or Terminal mode must simultaneously update:

- [docs/SPEC.md](../SPEC.md): Core Principle 5 (header), §1.3 Minimalist UX, §2.1 (`PtyIoActor` "FALLBACK channel" tree entry and the "Exactly one agent channel per session" bullet → "one agent channel + optional operator shell PTY"), §2.2 (`pty_scrollback` exclusion for `PTY_KIND_TERMINAL`), §2.5 (provider table & adapter policy), §4.1 (`toml` daemon dependency, `tar`/`flate2`/`zip` runtime dependencies), §5 (the `common.proto` row `AgentTransport` values + `ResolutionSource`; the `cluster.proto` row for `SyncAcpRegistry` / `InstallAgentAdapter` / custom-agent RPCs and `provider_id` on the capability requests; the `session.proto` row for `provider_id` and `adapter_install_updated`; the `pty.proto` row scope "PTY-transport sessions only" → `PtyKind`), §6 (security model & threat caveat), and §8 (phased implementation plan).
- [docs/adr/0006-acp-native-agent-integration.md](../adr/0006-acp-native-agent-integration.md) (amended/superseded by **ADR 0010**).
- [docs/protocols/acp-integration.md](../protocols/acp-integration.md) (§1.2 installation/resolution, §1.6.1 custom command & transport resolution).
- [docs/protocols/connectrpc-and-pty.md](../protocols/connectrpc-and-pty.md) (`/ws/pty` `PtyKind`, operator-only `PTY_KIND_TERMINAL` auth, `upstream_auth` `kind` forwarding, ACP-session Terminal support).
- [docs/architecture/agent-capability-discovery.md](./agent-capability-discovery.md): §3.2 (ACP steps launch the resolved entrypoint, not a `PATH` lookup; Tier 4 runners not probed), §4.1 (`provider_id`-qualified key for `registry:*` / `custom:*` and envelope `provider_id`), §4.2 (binary fingerprint composition from §3.6.4), §6 (`provider_id` on `GetProfileCapabilitiesRequest` / `RefreshAgentCapabilitiesRequest`). [ADR 0009](../adr/0009-dynamic-agent-capability-discovery.md) itself is **not** edited (Accepted ADRs are immutable); ADR 0010 records the extension.
- [docs/architecture/storage-hybrid.md](./storage-hybrid.md) (`capabilities_cache_v1` key format; SQLite `0004` tables) and [docs/architecture/actor-supervision.md](./actor-supervision.md) (`AgentCatalog` snapshot, `CapabilityRegistryMsg::CatalogChanged`, adapter install job task).
- `proto/soramux/v1/common.proto` and `proto/soramux/v1/session.proto` inline comments (updating `AGENT_TRANSPORT_UNSPECIFIED` comment in Milestone 2 when behavior flips).

### 8.2 Phased Rollout (Zero-Regression Sequencing)

1. **Milestone 1 (ADR 0010 + Config + Pinned Adapter Resolution + Async `InstallAgentAdapter`; `allow_pty_fallback = true` temporarily):**
   - Accept **ADR 0010** and land additive proto (`AGENT_TRANSPORT_TERMINAL` present on enum, rejected on `CreateSession` with `UNIMPLEMENTED` until Milestone 2) + SQLite `0004` migration (`-- no-transaction` on line 1 before SPDX header).
   - `UpsertCustomAgent` and `agents.toml` (`ReloadAgentConfig`) accept and persist `transport = "terminal"` definitions in Milestone 1, while `CreateSession` rejects `AGENT_TRANSPORT_TERMINAL` (and `detect_agents` reports those custom entries as unavailable for launch) until Milestone 2 enables Terminal mode.
   - Introduce the `AgentCatalog` snapshot + shared `resolve_acp_entrypoint`, and switch `HostCapabilityProbe` / `CapabilityRegistryActor` detection and fingerprints onto it (§3.6) **in the same milestone** that adds Tier 1/3/4, so probes and sessions never disagree.
   - Implement `agents.toml` + `soramux-daemon` Registry sync/async install (`Tier 3`) + exact-pinned `Tier 4` (`npx --yes --prefer-offline` / `NO_BROWSER=1` / `npm_config_cache` / proxy allowlist) so `claude` and `codex` immediately run over ACP on machines with `node`/`npx` or after `InstallAgentAdapter`.
   - Keep `allow_pty_fallback = true` temporarily in Milestone 1 so Cursor (while `acp_command` is unverified) and existing PTY tests/UI do not regress mid-flight.
2. **Milestone 2 (Operator Terminal Mode + Retire Silent Agent-PTY Fallback):**
   - Ship `SessionActor` on-demand `terminal_io`, `PTY_KIND_TERMINAL` operator-only enforcement + `upstream_auth` `kind` copy in `ws_pty.rs`, Web UI `SessionView` / Inspector Terminal tab / "Install adapter" & "Switch to Terminal mode" flows, and `AGENT_TRANSPORT_TERMINAL` standalone sessions.
   - Flip `allow_pty_fallback` default to **`false`**, remove/unify duplicate `AgentLaunchSpec::resolve_transport`, and update doc/proto comments (§8.1) in the same PR.

### 8.3 Verification Gates

- **Unit & Integration Tests:**
  - 4-tier resolution precedence (`override > native > registry_cache > pinned_runner > unavailable`), exact version/lockfile pin enforcement (never `@latest`), `npm_config_cache` + `npm_config_userconfig` + `UV_*` isolation, `[acp].npm_registry`, proxy/CA env passthrough, `NO_BROWSER=1`, Windows `node <npm-cli.js>` `.cmd`-avoidance, Zip-Slip/symlink extraction rejection, and SHA-256 verification failure/opt-in handling.
  - `detect_agents()` latency/purity check (zero subprocesses, zero network).
  - **Capability-discovery integration (§3.6):** `HostCapabilityProbe` launches `acp_entrypoint.argv` (mock ACP agent fixture) instead of a `PATH` lookup; `acp_entrypoint = None` skips ACP steps; a `RUNNER`-resolved entrypoint is never probed by warm-up or forced refresh; `binary_fingerprint` changes when the resolution tier, adapter version, or override hash changes (and not when only override env **values** change); two `custom:*` agents on one `AGENT_PROVIDER_CUSTOM` profile get independent `capabilities_cache_v1` entries; legacy two-part keys and envelopes without `provider_id` still read back; `delete_capabilities_cache_for_profile` removes three-part keys; `InstallAgentAdapter` completion triggers `CatalogChanged` → stale → re-probe.
  - SQLite `0004` migration test against a seeded v1–v3 database with rows in all 5 FK-referencing tables (`sessions.parent_session_id`, `worktrees`, `transcript_items`, `asks`, `task_reports`), verifying nullable `profile_id` read/write and `provider_id` backfill.
- **Daemon & Security E2E Tests:**
  - `CreateSession` matrix covering `UNSPECIFIED`/`ACP`/`TERMINAL`/`PTY` across built-ins, `provider_id`, and `custom_command` in Milestone 1 and Milestone 2;
  - Async `InstallAgentAdapter` emits `DaemonEvent.adapter_install_updated` progress and completion without hitting `CALL_TIMEOUT = 60 s`;
  - Pinned `npx` / Tier 3 shim resolves `claude_code` and `codex` to `AGENT_TRANSPORT_ACP` and completes handshake;
  - **B2 + N2 security & federation gates:** `/ws/pty` with `PTY_KIND_TERMINAL` **rejects** a valid `SORAMUX_SESSION_TOKEN` (`auth_ack{ok=false}`, close `1008`) while accepting local IPC / `web_token` / paired peer operator, including over federated peer relay with `web_token` (verifying `upstream_auth` preserves `PTY_KIND_TERMINAL`);
  - Opening `PTY_KIND_TERMINAL` works on `IDLE`, `RUNNING`, and `FAILED` ACP sessions, omits `SORAMUX_SESSION_TOKEN`, writes nothing to `redb` scrollback, and tears down cleanly on `StopSession`.
- **Workspace Gates:**
  `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo xtask ledger`, `pnpm proto:lint && pnpm proto:gen`, and frontend checks (`pnpm build && pnpm typecheck && pnpm lint && pnpm knip && pnpm test && pnpm format:check`).

---

## 9. Open Questions

1. **Container Terminal Mode shell fallback:** For minimal distroless/scratch agent containers lacking `/bin/sh`, how should the UI display `"No interactive shell in container image"` cleanly?
2. **Custom `node_bin_dir` auto-discovery:** Should soramux strictly require explicit `[acp].node_bin_dir` when `node`/`npx` live only inside `nvm`/`fnm`/`volta`, or also inspect standard `~/.nvm` / `~/.local/share/fnm` / `~/.volta` directories during `HostDriver` resolution?
