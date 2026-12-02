# Dynamic ACP Provider Resolution & Terminal Mode Architecture

> Status: Accepted (ADR 0010) · Canonical source: docs/SPEC.md §2.1, §2.5, §5, §6 · Related: [ADR 0006](../adr/0006-acp-native-agent-integration.md), [ADR 0009](../adr/0009-dynamic-agent-capability-discovery.md), [ADR 0010](../adr/0010-acp-provider-resolution-and-terminal-mode.md), [ACP Integration](../protocols/acp-integration.md), [ConnectRPC & PTY Protocols](../protocols/connectrpc-and-pty.md), [Agent Capability Discovery](./agent-capability-discovery.md)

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
   ADR 0009 removed the static model/effort catalogs, but `soramux_core::agent::DEFAULT_AGENTS` still hardcodes the **launch** table (`acp_command` / `tui_command` per provider; Cursor has `acp_command: None`). `soramux_runtime::host::detect_agents_in`, `CapabilityRegistryActor` (`SystemCapabilityHostEnv::detect_agents_and_fingerprints`), and `SessionSupervisor::resolve_launch` all read the static slice directly. There is no user agent config file (`DaemonConfig` in `crates/soramux-daemon/src/lib.rs` has no agent section), no ACP Registry support, and no way to register third-party ACP agents (e.g., Goose, Cline, Grok, Pi, or internal agents).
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
> - Because `codex-acp`'s transitive dependencies use caret/tilde ranges (`^0.172.0`, `~2.12.0`), running `npm install @agentclientprotocol/codex-acp@2.13.0` without a lockfile is non-deterministic. soramux ships bundled lockfiles (`package-lock.json` under `crates/soramux-daemon/assets/locks/`) for built-in pinned npm adapters and installs Tier 3 via `npm ci`; arbitrary Registry `npx` entries without a bundled lockfile use `npm install --save-exact <pkg>@<version>` and keep the generated `package-lock.json` (§4.2).
> - If zero-Node environments for Codex become a priority later, a lightweight Rust ACP shim over `codex app-server` can be added as an internal Tier 2.5 adapter without changing the daemon contract.

### 3.2 Four-Tier Resolution Priority (Daemon Resolver → Runtime)

The daemon builds one immutable, versioned **`AgentCatalog`** snapshot (built-in defaults + `agents.toml` + SQLite `custom_agents` + SQLite `installed_adapters` + in-memory Tier 2 verification flags). A new **`AgentCatalogActor`** under `RootSupervisor` (`OneForOne`) is the **only writer**: it serializes every mutation (`ReloadAgentConfig`, `SIGHUP`, `UpsertCustomAgent`, `RemoveCustomAgent`, `InstallAgentAdapter` completion, Tier 2 verification results) so concurrent rebuilds cannot race or drop verification flags, and publishes each snapshot on a `tokio::sync::watch::Sender<Arc<AgentCatalog>>`. `SharedCtx` stores the `watch::Receiver<Arc<AgentCatalog>>` (`ctx.catalog()` = `receiver.borrow().clone()`, lock-free and compliant with the `clippy.toml` `disallowed-types` ban on `std::sync::RwLock`). `SessionSupervisor`, `CapabilityRegistryActor`, and `ClusterRpc` all read the same snapshot and pass pre-merged data into the pure `soramux-runtime` resolver — `soramux-runtime` never reads SQLite or daemon actors directly. Each snapshot carries a monotonically increasing `catalog_generation`. `CapabilityRegistryActor` spawns a small task that awaits `receiver.changed()` and casts `CapabilityRegistryMsg::CatalogChanged { generation }` to itself, so the registry re-runs detection and fingerprinting (§3.6) without `AgentCatalogActor` depending on the registry (supervision graph stays acyclic). **Startup:** `DaemonHandle::spawn` loads `agents.toml` + SQLite `custom_agents` / `installed_adapters` and builds the **initial** snapshot before constructing the `watch` channel and `SharedCtx`, so `CapabilityRegistryActor::pre_start` fingerprints against the real catalog (no spurious invalidation of Tier 1/3 entries on restart). `RootSupervisor` holds a clone of the `watch::Sender` so a `OneForOne` restart of `AgentCatalogActor` reuses the same channel; `AgentCatalogActor` precedes `CapabilityRegistryActor` in `ActorKind::CHILDREN` and stops after it in `STOP_ORDER`.

For any requested `provider_id`, `resolve_acp_launch` evaluates tiers in strict order:

1. **Tier 1 — User Config (`agents.toml`) & SQLite `custom_agents` Override:**
   Explicit `acp_command` / `args` / `env` for `provider_id`. Allows pinning local builds, setting `CLAUDE_AGENT_ACP_EXPERIMENTAL_V2=0`, or configuring custom ACP agents.
2. **Tier 2 — Native `PATH` Entrypoint:**
   Probe native ACP binary/subcommand (`agy acp`, `opencode acp`, `cursor-agent acp` / `agent acp`, or globally installed `claude-agent-acp` / `codex-acp`).
   - **Probing separation:** `detect_agents()` (called by `GetClusterInfo`, and by `CapabilityRegistryActor::refresh_detection` behind `ListAgentCapabilities` / `GetProfileCapabilities`) **never spawns subprocesses or hits the network** — it performs pure `< 5 ms` `PATH` / filesystem `stat` checks. `agy acp` and `opencode acp` keep today's behavior: they are `acp_available` as soon as the binary is found by `stat` (no cold-start regression for existing fixtures). Only `cursor-agent` (whose `acp` subcommand is version-dependent) gets a background `cursor-agent --help` verification via `HostDriver::run_helper_bounded`, run by `AgentCatalogActor` (in-memory, keyed by the `<canonical_path>:<size>:<mtime_ns>` string `fingerprint_paths` already produces; not persisted); until it succeeds Cursor stays PTY-only as today. Passing verification only enables Cursor **launch** over ACP; Cursor **capability probing** stays disabled until ADR 0009 §3.2's profile-isolation gate is met. A bare `agent` binary is never auto-detected (too generic; ADR 0009 §3.2) — only via an `agents.toml` override.
3. **Tier 3 — Managed ACP Registry Tool Cache (`<data_dir>/tools/<agent_id>/<version>/<target>/`):** _(Recommended path)_
   Resolves adapters installed via `InstallAgentAdapter` (from SQLite `installed_adapters` passed by daemon):
   - **`binary` distribution:** resolves `<install_dir>/<cmd>` directly.
   - **`npx` distribution** (including bundled-lockfile installs of `claude-agent-acp@0.114.0` and `codex-acp@2.13.0` under `<data_dir>/tools/<agent_id>/<version>/npm/`): resolves **`node <package_bin_entrypoint.js>`** directly (e.g., `dist/index.js`) instead of `npx` / `npx.cmd`. `installed_adapters` persists the entry script path **relative to `<data_dir>/tools/`** (plus registry `args`/`env`); the `node` executable is resolved at launch/probe time (`[acp].node_bin_dir`, then `PATH`) so Node upgrades or `node_bin_dir` changes do not strand installs. This gives instant offline startup and completely avoids Windows `.cmd` shell-escaping hazards (CVE-2024-24576).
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
> Because `@agentclientprotocol/codex-acp` downloads `@openai/codex` on first install and routinely exceeds `CALL_TIMEOUT` (`60 s`, `crates/soramux-daemon/src/context.rs`) and `Tunables.agent_start_timeout` (`60 s` default, `crates/soramux-daemon/src/lib.rs`), the UI must invoke the async `InstallAgentAdapter` job (§6) to populate Tier 3 _before_ `CreateSession` whenever `resolution_source == RESOLUTION_SOURCE_RUNNER` (Tier 4), displaying live download/install progress from `DaemonEvent`.

### 3.3 Environment Isolation, Proxies & Version Managers

Update `build_sanitized_env` in `soramux-core::runtime`:

1. **Proxy & TLS CA passthrough (`BASE_ENV_ALLOWLIST`; affects spawned `npm`/`uv`/runner/agent processes only):**
   Add `HTTPS_PROXY`, `HTTP_PROXY`, `NO_PROXY`, `https_proxy`, `http_proxy`, `no_proxy`, `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE` so `InstallAgentAdapter` and Tier 4 runners work behind corporate proxies and custom CAs.
2. **Isolated npm & uv caches/configs (`HostDriver` runner launches only):**
   - **npm:** Set `npm_config_cache=<data_dir>/cache/npm` and `npm_config_userconfig=<data_dir>/cache/npmrc` (generated empty, or populated with `[acp].npm_registry` if configured) so host `~/.npm` and `~/.npmrc` auth tokens never leak into isolated profiles while enterprise npm mirrors remain supported.
   - **uv:** Set `UV_CACHE_DIR=<data_dir>/cache/uv`, `UV_PYTHON_INSTALL_DIR=<data_dir>/cache/uv-python`, `UV_TOOL_DIR=<data_dir>/tools/<id>/<version>/uv-tools`, and `UV_TOOL_BIN_DIR=<data_dir>/tools/<id>/<version>/bin` (never touching `~/.local/bin` or `~/.local/share/uv/tools`).
   - Never inject host `<data_dir>` paths into OCI/Apple/WSL containers.
3. **`CODEX_PATH` & `NO_BROWSER`:**
   Inject `NO_BROWSER=1` for `codex` ACP launches. Optionally pass `CODEX_PATH=<resolved codex>` only when the user opts in via `agents.toml` (`use_host_codex_binary = true`).
4. **Version managers (`nvm` / `fnm` / `volta`):**
   Daemon services often start without interactive shell `PATH`. Allow `[acp].node_bin_dir` in `agents.toml`; on `HostDriver` launches the resolver **prepends** it to the child's `PATH` (not only to `argv[0]`), so `#!/usr/bin/env node` shebangs and Node child processes work without altering system `PATH`.
5. **Environment layering order (authoritative).** Child env for ACP launches and probes is built in this order, later layers overriding earlier ones:
   1. `BASE_ENV_ALLOWLIST` passthrough (with `[acp].node_bin_dir` prepended to `PATH` on host);
   2. resolver-owned runner vars from `ResolvedAcpEntrypoint.env` (`NO_BROWSER=1`, `npm_config_*`, `UV_*`);
   3. provider / custom-agent config-dir isolation (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_*`, `config_dir_env`);
   4. Tier 1 override `env` (`agents.toml` / `custom_agents.env`);
   5. profile `AccountProfile.extra_env`;
   6. `soramux_env` (`SORAMUX_SOCKET`, `SORAMUX_SESSION_TOKEN`, `SORAMUX_SESSION_ID`, `SORAMUX_CLUSTER_ID`) — always authoritative and never overridable.

   `AccountEnvSpec` (consumed by `build_sanitized_env`) gains **separate** fields so each layer is applied at its own position: `runner_env: &BTreeMap<String, String>` (layer 2), `override_env: &BTreeMap<String, String>` (layer 4), `node_bin_dir: Option<&Path>` (layer 1 `PATH` prepend), and `provider_slug: Option<&str>` + `config_dir_env: Option<&str>` (layer 3 for non-built-in agents). Callers must not merge anything after `build_sanitized_env` returns.

### 3.4 Profile, Capability Discovery & Env Isolation for `registry:*` and `custom:*`

1. Any `registry:*` or `custom:*` `provider_id` maps to `AgentProvider::AGENT_PROVIDER_CUSTOM` on `AccountProfile` (`resolve_profile` selects the matching `profile_id` or default `CUSTOM` profile). Several catalog entries may share one `CUSTOM` profile.
2. Each non-built-in agent gets a per-agent config root `<isolated_config_dir>/agents/<provider_slug>/` (`provider_slug` = `provider_id` with `:` replaced by `-`, validated per §4.2), so agents sharing a `CUSTOM` profile never collide. When `config_dir_env` is omitted or is `"XDG_CONFIG_HOME"`, `build_sanitized_env` isolates **all four** `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_STATE_HOME` / `XDG_CACHE_HOME` under that root (matching ADR 0009's OpenCode/Cursor fix, so ambient `HOME` credentials do not leak); a custom `config_dir_env` (e.g. `MY_AGENT_HOME`) is set to `<root>/home` **in addition to** the four XDG roots.
3. **Capability discovery:** `registry:*` and `custom:*` agents participate in ADR 0009 discovery through a `provider_id`-qualified cache key and the shared resolved entrypoint; see §3.6.

### 3.5 Container / Sandbox Runtimes (`OciDriver`, `AppleContainerDriver`, `WslDriver`)

- Host `npx` and host Tier 3 caches are **never** assumed available inside OCI containers.
- Container sessions resolve Tiers 1–2 against `container_acp_command` in `agents.toml` (or built-in image entrypoints), with optional read-only bind-mount of `<data_dir>/tools/` only when target OS/arch matches (`linux/<arch>`) and explicitly enabled. `OciDriver` keeps its own `oci::cache_env` (`PNPM_STORE_DIR` / `npm_config_store_dir` in `crates/soramux-runtime/src/oci.rs`) without host path leakage.
- `WslDriver` probes inside the target WSL distro (`wsl -d <distro> -- which ...`) rather than Windows host `PATH`.

### 3.6 Integration with Dynamic Capability Discovery (ADR 0009)

[ADR 0009](../adr/0009-dynamic-agent-capability-discovery.md) is Accepted and implemented; this spec extends it without changing its read-path, merge, TTL, CAS, or event semantics.

1. **Shared resolved entrypoint.** `soramux-runtime` exposes a pure resolver `resolve_acp_entrypoint(&AgentCatalog-derived inputs, provider_id, runtime_kind, &ResolverEnv) -> AcpResolution` that returns either `Unavailable { install_hint, runner_available }` or a `ResolvedAcpEntrypoint`:
   ```rust
   pub struct ResolvedAcpEntrypoint {        // soramux-core (pure data)
       pub provider_id: String,              // "claude_code", "registry:goose", "custom:my-agent"
       pub argv: Vec<String>,                // profile-independent; e.g. ["node", "<tools>/.../dist/index.js"]
       pub env: BTreeMap<String, String>,    // resolver-owned runner vars (NO_BROWSER, npm_config_*, UV_*): layer 2 of §3.3.5
       pub override_env: BTreeMap<String, String>, // Tier 1 override env: layer 4 of §3.3.5
       pub config_dir_env: Option<String>,   // custom/registry agents only (§3.4.2)
       pub node_bin_dir: Option<PathBuf>,    // from [acp].node_bin_dir; prepended to PATH (§3.3.4)
       pub source: ResolutionSource,         // USER_OVERRIDE | NATIVE_PATH | REGISTRY_CACHE | RUNNER
       pub adapter_identity: String,         // e.g. "npm:@agentclientprotocol/claude-agent-acp@0.114.0", "binary:goose@1.2.0", "path"
       pub fingerprint_paths: Vec<PathBuf>,  // files whose stat feeds binary_fingerprint (entry script, node, binary)
   }
   ```
   Profile-specific arguments (e.g. `antigravity_isolation_args(profile_dir)`) are still appended by the caller, exactly as `SessionSupervisor::resolve_launch` and `HostCapabilityProbe::probe_antigravity` do today. `SessionSupervisor::resolve_launch` and `CapabilityRegistryActor::maybe_enqueue_probe` both call this resolver against the same `AgentCatalog` snapshot.
2. **Probe uses the resolved entrypoint.** `CapabilityProbeRequest` (`crates/soramux-runtime/src/capability/mod.rs`) gains `provider_id: String` and `acp_entrypoint: Option<ResolvedAcpEntrypoint>`; `HostCapabilityProbe::sanitized_env` builds the env through the same `AccountEnvSpec` layering (runner env, override env, `config_dir_env`, `node_bin_dir`) as session launches. Every ACP step in `HostCapabilityProbe` (`probe_codex` step 3, `probe_claude`, `probe_antigravity`, `probe_opencode` step 2, and the new generic `probe_custom` for `registry:*` / `custom:*`) launches `acp_entrypoint.argv` (+ `env`) instead of calling `resolve_binary("claude-agent-acp" | "codex-acp" | …)`. CLI catalog steps (`codex debug models`, `opencode models`, Codex `models_cache.json`) keep resolving the provider's own CLI on the sanitized `PATH` — they describe the CLI's catalog, not the adapter. When `acp_entrypoint` is `None`, ACP steps are skipped (Claude reports `CAPABILITY_SOURCE_NONE`; other chains fall through as today). When `acp_entrypoint` is `Some`, a missing provider CLI is **not** fatal: `probe_opencode` / `probe_codex` skip their CLI steps and go straight to the ACP step instead of returning `NotInstalled` (today `probe_opencode` returns early when `opencode` is absent from `PATH`). `redact_for_request` redacts `acp_entrypoint.env` and `override_env` values in addition to `extra_env` values.
3. **Runner entrypoints are never auto-probed.** If the resolution `source == RESOLUTION_SOURCE_RUNNER` (Tier 4), the daemon sets `acp_entrypoint = None` for **background/warm-up probes** and for non-forced refreshes, because a first `npx` run can download hundreds of MB and would blow `ACP_PROBE_TIMEOUT`; the capability row carries `resolution_source = RUNNER` and `install_hint` instead. `RefreshAgentCapabilities(force = true)` also does not probe a runner — the UI's remedy is `InstallAgentAdapter` (§4.2). Sessions launched via a runner still contribute `CAPABILITY_SOURCE_ACP_LIVE` through the existing `RecordLiveCapabilities` path. To avoid re-spawning no-op probes forever (a `CAPABILITY_SOURCE_NONE` outcome carries no backoff and is always stale), `CapabilityRegistryActor::maybe_enqueue_probe` **does not enqueue** a probe when `source == RUNNER` and the provider has no CLI/local-cache step (`claude_code`, `antigravity`, `registry:*`, `custom:*`); it serves a synthesized, unpersisted row (`source_kind = NONE`, `resolution_source = RUNNER`, `install_hint`). Codex and OpenCode still run their CLI/local-cache steps with `acp_entrypoint = None`.
4. **Fingerprint covers the resolution.** The host `binary_fingerprint` stored in `CachedCapabilityEnvelopeV1` becomes `"{source}|{adapter_identity}|{fingerprint_paths(acp fingerprint_paths ∪ CLI binaries)}|cfg={override_hash:016x}"`, where `override_hash` is an FNV-1a hash over the override `argv` plus sorted `(key, value)` pairs of `override_env` — the same digest-only technique `compute_auth_fingerprint` already uses, so value edits (base URLs, feature flags, rotated keys) invalidate the cache while plaintext values are never stored. Consequently `ReloadAgentConfig`, an adapter install/upgrade (Tier 3 version dir changes), a switch between tiers, or a CLI upgrade all invalidate cached entries through the existing `fingerprints_changed` rule; no new invalidation mechanism is introduced. `SystemCapabilityHostEnv::detect_agents_and_fingerprints` / `binary_fingerprint` are reimplemented on top of the catalog + resolver instead of `DEFAULT_AGENTS` + `find_on_path`. Container/WSL entries continue to skip host binary fingerprinting (ADR 0009).
5. **Cache key for non-built-in agents.** Built-in providers keep the ADR 0009 key `"{profile_id}:{runtime_kind}"` unchanged (no data migration). `registry:*` and `custom:*` agents use `"{profile_id}:{runtime_kind}:{provider_id}"` so several custom agents sharing an `AGENT_PROVIDER_CUSTOM` profile no longer collide. `capability_cache_key` gains a `provider_id` parameter (empty / built-in id → legacy two-part key); `CachedCapabilityEnvelopeV1` gains `#[serde(default)] provider_id: String` (`schema_version` stays `1`). Old rows deserialize with `""` and are **normalized on decode** (in `HotStore` and in `CapabilityRegistryActor::pre_start` hydration) to `builtin_provider_id(envelope.provider)` (e.g. `"codex"`), so in-memory lookups never split between `""` and the canonical id; `capability_cache_key` still emits the two-part key for built-in ids. `CapabilityCacheStore::get_capability_cache` gains a `provider_id: &str` parameter (`put` derives it from the envelope). `delete_capabilities_cache_for_profile` already sweeps by the `"{profile_id}:"` prefix and covers the new keys. The registry's in-memory map, single-flight set, and CAS `generation` are re-keyed to `(profile_id, runtime_kind, provider_id)`, and `CapabilityRegistryMsg::{Get, Refresh, RecordLiveCapabilities, ProbeCompleted}` all carry `provider_id`.
6. **Live observation for non-built-in agents.** `SessionActor::apply_config_options` forwards the session's `provider_id` in `RecordLiveCapabilities`, and `record_live` stops early-returning on `AGENT_PROVIDER_CUSTOM` when `provider_id` is a `registry:*` / `custom:*` id (ad-hoc legacy `custom_command` sessions with an empty `provider_id` are still ignored).
7. **Fan-out over shared `CUSTOM` profiles.** `run_startup_warmup` and `resolve_targets` no longer assume "one profile = one agent": an `AGENT_PROVIDER_CUSTOM` profile fans out over every ACP-capable `registry:*` / `custom:*` catalog entry (bounded by the existing warm-up concurrency of 2).
   7a. **Fingerprints keyed by `provider_id`.** `CapabilityHostEnv::detect_agents_and_fingerprints` returns fingerprints keyed by `provider_id` (`String`), `binary_fingerprint` takes `&str provider_id`, and `CapabilityRegistryState.binary_fingerprints` is re-keyed accordingly, so `registry:*` / `custom:*` entries no longer collapse onto one `AGENT_PROVIDER_CUSTOM` slot. `auth_fingerprint(profile, provider_id)` additionally stats auth artifacts under `<isolated_config_dir>/agents/<provider_slug>/` (including its XDG `data/` and `home/` subtrees) for non-built-in agents, so logging in after an `auth_required` failure changes the fingerprint and bypasses failure backoff.
8. **Read/refresh scoping.** `GetProfileCapabilitiesRequest.provider_id` / `RefreshAgentCapabilitiesRequest.provider_id` (§6) select one agent; when set, they take precedence over `provider`. `ListAgentCapabilities` returns one row per catalog entry (built-ins plus each `registry:*` / `custom:*` entry) instead of the single hardcoded `custom_capability` row. `DaemonEvent.capability_updated` rows carry `provider_id`, so the UI scopes caches by `(cluster_id, provider_id, profile_id)`.

---

## 4. Configuration, SQLite Storage & ACP Registry Specification

### 4.1 Read-Only User Config (`<data_dir>/agents.toml`) vs SQLite State

To prevent overwriting user comments or racing reloads when RPCs add/edit agents:

- **`<data_dir>/agents.toml` is strictly read-only to the daemon**, edited by humans and reloaded via `ReloadAgentConfig` RPC (or `SIGHUP` on Unix; ignored on Windows).
- `UpsertCustomAgent` / `RemoveCustomAgent` return `FAILED_PRECONDITION` for a `slug` defined in `agents.toml` (the file wins and is read-only to the daemon).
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
  - Never runs automatically in `detect_agents()` or in `CapabilityRegistryActor` warm-up. Fetches `registry.json` over HTTPS only on explicit operator action, saving atomically to `<data_dir>/cache/acp-registry/registry.json`. The client is a **dedicated public-WebPKI HTTP/1.1+HTTP/2 client in `soramux-daemon`** (`hyper-util` legacy client + `hyper-rustls` with `default-features = false, features = ["ring", "http1", "http2", "tls12", "webpki-tokio"]`, and a `rustls::ClientConfig::builder_with_provider(ring::default_provider())` so the workspace's `ring`-only policy holds and no `aws-lc-rs` is pulled in or needed as a process-wide default provider), **not** `soramux-transport`'s key-pinned peer mTLS client. It follows at most **5** redirects, each required to be `https://` (GitHub release assets always `302` to a CDN), enforces connect/read timeouts, and caps bodies (`registry.json` ≤ 16 MiB, archives ≤ 512 MiB) while streaming to disk.
  - Parses canonical ACP Registry `agent.json` entries (`id`, `name`, `version`, `description`, `distribution.{binary, npx, uvx}`).
- **Proxies & custom CAs for in-process fetches:** the registry/binary HTTPS client loads additional PEM roots from `SSL_CERT_FILE` when set (`rustls::pki_types::pem::PemObject`) on top of `webpki-roots`; HTTP `CONNECT` proxies are **out of scope** for in-process fetches in this spec (operators behind a mandatory proxy use `npx`/`uvx` distributions or a mirror via `[acp].registry_url` / `[acp].npm_registry`).
- **Version pinning:** `npm ci` with a bundled lockfile is used only when the target version equals the compiled-in pin; an overridden `adapter_version` / `InstallAgentAdapterRequest.version` falls back to `npm install --save-exact`. For built-ins, Tier 3 resolves an `installed_adapters` row only when `installed.version == expected_version` (compiled-in pin or `agents.toml` `adapter_version`), so a soramux upgrade that bumps the pin does not keep resolving a stale install. `InstallAgentAdapterRequest.agent_id` accepts an optional `registry:` prefix, stripped before validation.
- **Identifier validation:** every path- or key-forming segment — registry `id`, `version`, binary `target`, custom-agent `slug`, and the derived `provider_slug` — must match `^[a-z0-9][a-z0-9._-]{0,63}$` and must not equal `.`/`..`; anything else (including `/`, `\\`, `:`) is rejected with `INVALID_ARGUMENT` before touching the filesystem or `capabilities_cache_v1` keys. Registry entries that fail validation are dropped from `ListAcpRegistry` with a warning.
- **Asynchronous Installation (`InstallAgentAdapter`):**
  - Because binary downloads and `npm ci` / `codex-acp` installs can exceed `CALL_TIMEOUT = 60 s` (`crates/soramux-daemon/src/context.rs`), `InstallAgentAdapter` **validates inputs, starts a background installation task (single-flight per `(agent_id, version)`), and returns immediately** with an `InstallAgentAdapterResponse` (`job_id`, initial status). Progress (`downloading`, `verifying`, `extracting`, `installing`), completion, and failures stream over `DaemonEvent.adapter_install_updated`.
  - **`binary` distribution:** Matches `distribution.binary.<target>`, enforces `https://` for `archive`, extracts `.tar.gz`/`.tgz`/`.zip`/raw binary via mature crates (`tar`, `flate2`, and `zip` with `default-features = false, features = ["deflate"]` so no `chrono` enters the graph — never hand-rolled; other archive formats, including `.tar.bz2`, are rejected as unsupported) with strict Zip-Slip (`..`, absolute paths) and symlink-escape rejection into staging, then atomically renames into `<data_dir>/tools/<id>/<version>/<target>/`.
  - **Checksum policy:** `distribution.binary.<target>.sha256` is optional in the upstream ACP Registry schema. By default `InstallAgentAdapter` **requires `sha256`** and verifies the digest (`sha2`) before extraction; entries omitting `sha256` fail unless the operator passes `allow_unverified = true` (operator-only; rejected for agent tokens).
  - **Completion hooks:** On `ADAPTER_INSTALL_STATE_COMPLETED`, the install job sends `AgentCatalogMsg::AdapterInstalled` to `AgentCatalogActor`, which upserts `installed_adapters` and publishes a new snapshot; the registry's `watch` listener then casts `CapabilityRegistryMsg::CatalogChanged` (§3.2); the changed `binary_fingerprint` (§3.6.4) marks affected cache entries stale, and the registry enqueues a bounded background probe for existing profiles of that `provider_id` (respecting the 15 s floor and backoff).
  - **`npx` / `uvx` distribution:** Installs deterministically into `<data_dir>/tools/<id>/<version>/npm/` (`npm ci` with the bundled lockfile for built-in pinned adapters; for registry `npx` entries without a bundled lockfile, `npm install --prefix ... --save-exact <pkg>@<exact version>` — the registry schema carries no release timestamp for `--before`, so transitive ranges are documented as non-reproducible and the resulting `package-lock.json` is kept in the install dir; with isolated `npm_config_cache`, `npm_config_userconfig`, `npm_config_foreground_scripts=false`, `npm_config_loglevel=error`) or isolated `uv venv` + `uv pip install` (`pkg==ver`), persisting the resolved entrypoint in SQLite `installed_adapters`.

### 4.3 SQLite Migration `0004_provider_id_and_terminal_sessions.sql`

Storage encodes enum columns using protobuf names via `.proto_name()` (`crates/soramux-storage/src/sqlite.rs`), e.g. `'AGENT_PROVIDER_CUSTOM'`, `'AGENT_TRANSPORT_ACP'`, `'AGENT_TRANSPORT_TERMINAL'`, and enforces `PRAGMA foreign_keys = ON` on the pool (`SqliteStore::open`), with 5 foreign keys pointing at `sessions(session_id)` (`0001_initial.sql:67,87,101,113,152`).

Because `sqlx` (`0.9.1`) runs migrations inside transactions by default (where `PRAGMA foreign_keys = OFF` has no effect and `DROP TABLE sessions` fails with active FKs), migration `0004` **must start with `-- no-transaction` on line 1 (before the `-- SPDX-License-Identifier` header on line 2, per `sqlx-core` `sql.starts_with("-- no-transaction")`)** and perform an explicit FK-safe rebuild:

0. **Dedicated migration connection:** `SqliteStore::open` runs `MIGRATOR.run(&mut conn)` on a **single dedicated `SqliteConnection`** opened before the pool (not `MIGRATOR.run(&pool)`), verifies `PRAGMA foreign_keys = 1` and an empty `PRAGMA foreign_key_check` on that same connection afterwards, then closes it and opens the pool. A failed migration therefore never returns a connection with `foreign_keys = OFF` or an open transaction to the pool.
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
   - `'AGENT_PROVIDER_CUSTOM'` / `'AGENT_PROVIDER_UNSPECIFIED'` → `''` (legacy ad-hoc `custom_command` rows; `custom_command` is not persisted on `sessions` or `Session`, so these rows stay display-only, exactly as today).
4. `DROP TABLE sessions;` → `ALTER TABLE sessions_new RENAME TO sessions;` → recreate `idx_sessions_cluster_status_updated` and `idx_sessions_project_status`.
5. Create `custom_agents` and `installed_adapters` tables.
6. **FK check before `COMMIT`** (SQLite's documented 12-step rebuild order). Because `sqlx` executes the script without inspecting result rows, abort via a temp trigger:
   ```sql
   CREATE TEMP TABLE _fk_guard_0004 (x INTEGER);
   CREATE TEMP TRIGGER _fk_guard_0004_t BEFORE INSERT ON _fk_guard_0004
   WHEN EXISTS (SELECT 1 FROM pragma_foreign_key_check)
   BEGIN SELECT RAISE(ABORT, 'migration 0004: foreign key violation'); END;
   INSERT INTO _fk_guard_0004 VALUES (1);
   DROP TRIGGER _fk_guard_0004_t; DROP TABLE _fk_guard_0004;
   ```
   On violation the statement errors, `sqlx` fails the migration (version `4` is not recorded), and dropping the dedicated connection rolls back the open `BEGIN IMMEDIATE` transaction.
7. `COMMIT;` → `PRAGMA foreign_keys = ON;`.
8. Update `sqlite.rs` session row readers/writers to handle `Option<String>` for `profile_id` (mapping SQL `NULL` ↔ empty `Session.profile_id` on the wire) and persist/read `provider_id`.

---

## 5. Terminal Mode Separation (Retiring Agent-PTY Fallback)

### 5.1 Three Explicit Roles & Standalone Terminal Persistence

| Mode / `AgentTransport`                      | Purpose                                                                                                                   | SQLite `sessions` Encoding                                                                                                                                                                                               | `SessionView` Rendering                                         | Backing Channel                                               |
| :------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------ | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------- | :------------------------------------------------------------ |
| **`AGENT_TRANSPORT_ACP = 1`**                | Primary AI coding session (transcript, tool calls, diffs, permission asks, live model/effort, MCP)                        | `transport = 'AGENT_TRANSPORT_ACP'`, `provider_id` set, `profile_id` NOT NULL                                                                                                                                            | `AcpTranscriptPanel` + toggleable Terminal drawer/Inspector tab | `AcpClientActor` + optional `OperatorTerminalActor` (§5.3)    |
| **`AGENT_TRANSPORT_TERMINAL = 3`**           | Standalone operator shell session in a project/worktree/scratch dir (no AI agent process)                                 | `transport = 'AGENT_TRANSPORT_TERMINAL'`, `provider_id = 'terminal' \| 'custom:<slug>'`; with a `profile_id`: `provider = <that profile's provider>`; without: `provider = 'AGENT_PROVIDER_CUSTOM'`, `profile_id = NULL` | `PtyTerminalPanel` (`kind = PTY_KIND_TERMINAL`)                 | `SessionActor` `Channel::Pty` with `PtyKind::TERMINAL`        |
| **`AGENT_TRANSPORT_PTY = 2`** _(Deprecated)_ | Legacy explicit raw-TUI escape hatch (only when explicitly requested or while `allow_pty_fallback = true` in Milestone 1) | `transport = 'AGENT_TRANSPORT_PTY'`                                                                                                                                                                                      | `PtyTerminalPanel` (`kind = PTY_KIND_AGENT`)                    | `PtyIoActor` (TUI process) + optional `OperatorTerminalActor` |

**Standalone Terminal sessions and profiles.**

- `SessionArgs.profile` / `SessionState.profile` become `Option<AccountProfile>`; only `AGENT_TRANSPORT_TERMINAL` may have `None`.
- With a `profile_id`, `resolve_profile` accepts a profile of **any** provider for `AGENT_TRANSPORT_TERMINAL` (bypassing the "profile provider must match request provider" check), stores `Session.provider = profile.provider`, and drives `AccountEnvSpec.provider` from `profile.provider`, so `CLAUDE_CONFIG_DIR` / `CODEX_HOME` / `XDG_*` isolation applies and `claude auth login` / `codex login` write into the profile, not the host's `~/.claude` / `~/.codex`.
- Without a `profile_id`, the shell gets only the `BASE_ENV_ALLOWLIST` (workspace-only env). `OciMountSpec.profile_dir` becomes `Option<PathBuf>` and the WSL path translation skips the profile mount, so container/WSL Terminal sessions work without a profile.
- `SwitchSessionAccount` and `SessionService.SendPrompt` are rejected (`FAILED_PRECONDITION`) on `AGENT_TRANSPORT_TERMINAL` sessions; shell input flows only over operator-authenticated `/ws/pty`.
- `AccountEnvSpec.isolated_config_dir` becomes `Option<&Path>` (layer 3 is skipped when `None`), and `SessionArgs` carries the resolved launch env/isolation fields (`runner_env`, `override_env`, `node_bin_dir`, `provider_slug`, `config_dir_env`) so profile-less Terminal sessions (including terminal-transport `custom:<slug>` with its own `env`) get `BASE_ENV_ALLOWLIST` + override env only.
- A standalone Terminal session's shell exit transitions the session to `SESSION_STATUS_STOPPED` (not `FAILED`).
- `Session.provider_id` is `"terminal"` for plain shells and `"custom:<slug>"` for terminal-transport custom agents. In Milestone 2, `AGENT_TRANSPORT_UNSPECIFIED` with a `custom:<slug>` whose catalog `transport = "terminal"` resolves to `AGENT_TRANSPORT_TERMINAL`.
- Terminal sessions are created with `soramux_env: None` (no `SORAMUX_SESSION_TOKEN` is minted), and `CreateSession` rejects `initial_prompt` / `inject_orchestrator_prompt` on them (`INVALID_ARGUMENT`) instead of typing text into the shell.
- Catalog rows advertise how they launch via a new `AgentTransport default_transport` (`DetectedAgent = 13`, `AgentCapability = 25`): the transport `UNSPECIFIED` would resolve to (`ACP`, `TERMINAL` for terminal-transport custom entries, `PTY` only while `allow_pty_fallback = true`, `UNSPECIFIED` when not launchable).

### 5.2 Transport Resolution & Validation Matrix

| `CreateSessionRequest.transport`                           | Milestone 1 (`allow_pty_fallback = true`)                                                                                                                               | Milestone 2 (`allow_pty_fallback = false`)                                                                                                                                                                                                                                                                                                          |
| :--------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `AGENT_TRANSPORT_UNSPECIFIED` (built-in / `provider_id`)   | Agent entries: ACP if resolvable (Tiers 1–4); else PTY if `tui_command` exists. `"terminal"` / terminal-transport `custom:<slug>`: rejected (Terminal mode ships in M2) | Resolves to the catalog entry's `default_transport`: agent entries → **ACP only** (if unresolvable, `FAILED_PRECONDITION` + remediation `install_hint`, `runner_available`); `"terminal"` / terminal-transport `custom:<slug>` → `AGENT_TRANSPORT_TERMINAL`                                                                                         |
| `AGENT_TRANSPORT_UNSPECIFIED` (`custom_command` non-empty) | Legacy PTY (unless `custom_agents` entry sets `transport = "acp"`)                                                                                                      | If matching `custom_agents` entry sets `"acp"` → ACP; otherwise fail with `FAILED_PRECONDITION` (_"specify `AGENT_TRANSPORT_ACP` or `AGENT_TRANSPORT_TERMINAL` for custom commands"_)                                                                                                                                                               |
| `AGENT_TRANSPORT_ACP`                                      | ACP if resolvable (or `custom_command` non-empty); else `FAILED_PRECONDITION`                                                                                           | Same                                                                                                                                                                                                                                                                                                                                                |
| `AGENT_TRANSPORT_TERMINAL`                                 | **Rejected** (`UNIMPLEMENTED` / `FAILED_PRECONDITION`: _"Terminal mode ships in Milestone 2"_)                                                                          | Allowed with empty `custom_command` (`$SHELL`) or non-empty `custom_command`; `profile_id` optional (§5.1: any provider's profile applies its isolated env; none → workspace-only env). Accepts `provider_id` `""`, `"terminal"`, or a `custom:<slug>` whose catalog `transport = "terminal"` (its `command` replaces `$SHELL`); rejects other ids. |
| `AGENT_TRANSPORT_PTY`                                      | Legacy PTY (explicit opt-in)                                                                                                                                            | Legacy PTY (explicit opt-in only; deprecated)                                                                                                                                                                                                                                                                                                       |

**UI & Code Cleanup in Milestone 2:**

- Remove PTY as a co-equal transport badge in `packages/web-ui/src/routes/(main)/_main/_modules/agent-model-picker.tsx` and `packages/web-ui/src/features/settings/agents-settings-section.tsx`.
- When an agent lacks ACP, present two explicit actions:
  1. **"Install / Prepare ACP adapter"** (triggers async `InstallAgentAdapter` or opens Settings → Agents);
  2. **"Switch to Terminal mode"** (creates a standalone `AGENT_TRANSPORT_TERMINAL` session in the chosen project/worktree, passing `profile_id` if the user wants to run `claude auth login` / `codex login` for a profile).
- Remove/unify `AgentLaunchSpec::resolve_transport` in `crates/soramux-core/src/agent.rs` (exercised only by its own unit tests; the daemon uses `SessionSupervisor::resolve_launch`) and update `falls_back_to_pty_without_acp` / `every_builtin_provider_is_launchable` tests in Milestone 2.
- Update `crates/soramux-daemon/tests/federation_e2e.rs` (delegates to `AGENT_PROVIDER_CURSOR` with `UNSPECIFIED` and asserts `AGENT_TRANSPORT_PTY`) to request `AGENT_TRANSPORT_PTY` explicitly or assert the new `FAILED_PRECONDITION`.

### 5.3 Per-Session Operator Terminal & `/ws/pty` Protocol Details

1. **`AuthHandshake.kind` & Web-Token Federation Relay (`pty.proto`, `ws_pty.rs`, `soramux-sdk`):**
   - Do **not** use a URL query param (`?kind=terminal`), because the federation relay (`crates/soramux-daemon/src/rpc/ws_pty.rs`, the `format!("/ws/pty?session_id={}&cluster_id={}")` upstream URL) and `crates/soramux-sdk/src/pty.rs` reconstruct `/ws/pty?session_id=...&cluster_id=...`.
   - Add `PtyKind kind = 3;` to `AuthHandshake` in `proto/soramux/v1/pty.proto`. An unknown enum value (`EnumValue::Unknown`) is rejected (`auth_ack{ok=false}`, close `1008`).
   - **Critical relay fix:** In `upstream_auth` (`crates/soramux-daemon/src/rpc/ws_pty.rs`), when `ctx.is_web_token(token)` rebuilds a stripped `AuthHandshake` for a paired peer, it **must copy `kind: handshake.kind`** (currently `..Default::default()` resets extra fields to 0).
   - **`PTY_KIND_AGENT` is valid only on `AGENT_TRANSPORT_PTY` sessions**; an explicit `PTY_KIND_AGENT` on an `AGENT_TRANSPORT_ACP` or `AGENT_TRANSPORT_TERMINAL` session is rejected (`auth_ack{ok=false}`, close `1008`), so it can never bypass the `PTY_KIND_TERMINAL` operator-only gate.
   - **`PTY_KIND_UNSPECIFIED` resolution:** When a legacy client sends `kind == PTY_KIND_UNSPECIFIED`, `ws_pty.rs` resolves it from the target session's stored transport (from SQLite, so it also works for sessions without a live actor): `AGENT_TRANSPORT_TERMINAL` → `PTY_KIND_TERMINAL`; `AGENT_TRANSPORT_PTY` → `PTY_KIND_AGENT`; `AGENT_TRANSPORT_ACP` → **reject** (`"specify PTY_KIND_TERMINAL to open an operator shell on an ACP session"`).
2. **Operator-Only Authorization for `PTY_KIND_TERMINAL` (Critical Security Rule):**
   - Authorization is evaluated **after** `resolved_kind` is computed (i.e. after `PTY_KIND_UNSPECIFIED` resolution and session lookup), and additionally short-circuits before lookup when the client explicitly sent `PTY_KIND_TERMINAL`: scoped agent tokens (`Caller::Agent` / `SORAMUX_SESSION_TOKEN`) **must be rejected** (`auth_ack{ok=false}` + close `1008`) whenever `resolved_kind == PTY_KIND_TERMINAL` (standalone Terminal session or any session's operator shell). Only OS-authenticated local IPC operators, `--web` loopback `web_token` callers, or verified federation peer operators may open `PTY_KIND_TERMINAL`.
   - **Threat-model caveat:** Rejecting `SORAMUX_SESSION_TOKEN` on `PTY_KIND_TERMINAL` is **defense-in-depth**. On `HostDriver` (where an agent runs under the same OS user UID) or inside an OCI container that mounts the local UDS socket without TCP/token-only isolation, a compromised agent process could connect directly to the local UDS with an empty bearer token and pass `SO_PEERCRED` (`cred.uid() == getuid()`) as an operator. Full OS-level isolation between agent and operator shell requires container/UID separation (such as `OciDriver` with the restricted per-session proxy socket that rejects non-agent procedures).
3. **On-Demand Lifecycle — `OperatorTerminalActor` (decoupled from `SessionActor`):**
   - Today every `SessionActor` failure path calls `state.fail(..)` (releasing the runtime) and `myself.stop(None)`, and `SessionSupervisor::on_session_exit` drops the session, so a `FAILED` session has no live actor; and `PtyIoActor` unconditionally sends `SessionMsg::PtyExited`, which tears the session down. The operator shell therefore does **not** live inside `SessionActor`.
   - A new `OperatorTerminalActor` (one per session at most), spawned and owned by `SessionSupervisor` via `SessionSupervisorMsg::OpenOperatorTerminal { session_id }`, is **hydrated from the SQLite `Session` row** (`working_dir`, `profile_id`, `runtime_kind`, `container_id`) plus the profile from `AccountQuotaActor`. `Session.container_id` is **not populated on `main` today**; this spec requires `SessionActor` to persist it when it starts a container (OCI `container.id()`, Apple container name), update it on `SwitchSessionAccount` (which also stops any `OperatorTerminalActor` bound to the old container), and clear it in `release_runtime()`. It works whether or not an agent `SessionActor` is running — including `FAILED`/`STOPPED` sessions and after daemon restarts — and is **not** counted in `SessionSupervisorMsg::ActiveCount`.
   - It owns a `PtyIoActor` spawned with `PtyIoArgs { kind: PTY_KIND_TERMINAL, owner: PtyOwner::Terminal(..) }`. `PtyIoActor` gains a `PtyOwner` enum (`Session(ActorRef<SessionMsg>)` | `Terminal(ActorRef<OperatorTerminalMsg>)`); a terminal shell exit sends `OperatorTerminalMsg::ShellExited`, which stops only the terminal actor — the ACP channel is untouched, and a later `/ws/pty` attach spawns a fresh shell.
   - On startup, `recover_stale_sessions` clears `container_id` for sessions it marks `STOPPED`; `OpenOperatorTerminal` on a non-`HOST` runtime requires a live `SessionActor` (its container still running).
   - Torn down on `StopSession`, on session removal, on `ShutdownAll`, and after an idle timeout with no attached WebSocket clients (default 10 min). `SessionSupervisor::stop` stops any `OperatorTerminalActor` for the session **before** its existing early return for already-terminal sessions (so a shell opened on a `FAILED` session is not leaked) and before `WorktreeMsg::Remove`.
   - **Dispatch rule:** for an `AGENT_TRANSPORT_TERMINAL` session, `/ws/pty` with `resolved_kind == PTY_KIND_TERMINAL` attaches to the live `SessionActor`'s own `Channel::Pty` (its shell is the session); a stopped standalone Terminal session is rejected (`FAILED_PRECONDITION`, open a new one). `OperatorTerminalActor` is used only for `AGENT_TRANSPORT_ACP` and `AGENT_TRANSPORT_PTY` sessions.
   - **Runtimes:** `HostDriver` spawns a local PTY with `cwd = working_dir`. Interactive exec lives **in `soramux-runtime`, not on the `soramux-core` `RuntimeDriver` trait** (core cannot name `PtyHandle` without violating the ledger): an `InteractiveExecTarget` enum (`Host { cwd }`, `Oci { engine: OciEngine, container_id }`, `Apple { container_name }`, `Wsl { distro }`), parallel to `acp::HelperExecTarget`, plus `soramux_runtime::pty::spawn_interactive(target, argv, env, cwd, size) -> PtyHandle`, constructible from hydrated fields without an `OciContainerSpec`: `OciDriver` uses bollard `create_exec`/`start_exec` with `tty: Some(true)` and `resize_exec`, and shell exit never removes the container (unlike `OciTty::kill`); `AppleContainerDriver` uses `container exec --tty --interactive`; `WslDriver` runs the shell in the distro with `--cd <translated working_dir>`. Inside OCI/Apple containers the shell uses the in-container paths and env (`cwd = /workspace`, `container_config_dir(provider)`, `HOME=/home/agent`, `CONTAINER_ENV_PASSTHROUGH`), never host `working_dir`, host `isolated_config_dir`, or host `PATH`. If the session's container no longer exists (container sessions that `FAILED`/`STOPPED` release their runtime), `OpenOperatorTerminal` fails with `FAILED_PRECONDITION` (_"runtime released; open a standalone Terminal session for this project"_). All drivers' `spawn_agent` gain an `AGENT_TRANSPORT_TERMINAL` arm for standalone sessions.
   - The Inspector Terminal tab uses `PTY_KIND_TERMINAL` uniformly, including on legacy `AGENT_TRANSPORT_PTY` sessions (their agent TUI stays on `PTY_KIND_AGENT`).
   - Naming: this operator shell PTY is distinct from ACP `terminal/*` helper commands handled by `AcpTerminalActor` ([docs/protocols/acp-integration.md](../protocols/acp-integration.md)).
4. **Shell Environment & Scrollback Hygiene:**
   - **No `redb` scrollback persistence for `PTY_KIND_TERMINAL`:** `PtyIoActor` skips `write_scrollback` when `kind == PTY_KIND_TERMINAL` (avoiding writing shell history, OAuth codes, or env output to disk); it keeps only its in-memory ring (so Inspector tab switches can replay the live screen), discarded when the shell exits.
   - **Host vs Sandbox confinement:** On `HostDriver`, the operator shell runs as the daemon user's UID with `cwd = working_dir` and is **not** filesystem-sandboxed (`fs/*` confinement applies to ACP capabilities; OCI/Apple/WSL drivers enforce container/VM isolation).
   - **rc-file isolation rule** (applies only when soramux synthesizes the default shell — not to an explicit `custom_command` / `custom:<slug>` `command`; on Windows `HostDriver` the default shell is `%COMSPEC%` / `cmd.exe` and no rc flags apply): Interactive and login shells source `~/.bashrc`, `~/.zshrc`, `~/.profile`, which can overwrite sanitized `CLAUDE_CONFIG_DIR` / `ANTHROPIC_API_KEY`. Therefore **any profile-bound shell** — a standalone Terminal session with a `profile_id`, and every operator shell on an ACP/PTY session (which always has a profile) — launches a non-login shell with rc-skipping flags where supported (`bash --norc --noprofile`, `zsh -f`, else `sh`), unless the operator opts in with `[terminal] source_rc_files = true` in `agents.toml`. Profile-less standalone shells start a normal interactive `$SHELL`.
   - Omit `SORAMUX_SESSION_TOKEN` from every Terminal shell environment.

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
| `DetectedAgent` (`cluster.proto`)                   | `1..=5`                                                                                                  | `6..=13` (`12` = `display_name`, `13` = `default_transport`)                                                               |
| `DelegateTaskRequest` (`coordination.proto`)        | `1..=8`                                                                                                  | `9` (`provider_id`)                                                                                                        |
| `AgentCapability` (`cluster.proto`)                 | `1..=18` (`13..=18` = ADR 0009 `profile_id` … `in_flight`)                                               | `19..=25` (mirror of `DetectedAgent` `6..=11` + `25` = `default_transport`)                                                |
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
  AGENT_TRANSPORT_UNSPECIFIED = 0; // Milestone 2+: the catalog entry's default_transport (ACP for agents, FAILED_PRECONDITION if unavailable; TERMINAL for terminal entries)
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

1. Extend `DetectedAgent` (`6..=13`) and mirror `6..=11` onto `AgentCapability` `19..=24` and `13` onto `AgentCapability` `25` (`AgentCapability` already has `display_name = 2`):
   ```protobuf
   string provider_id = 6;                 // (19 on AgentCapability)
   ResolutionSource resolution_source = 7; // (20 on AgentCapability)
   bool cli_installed = 8;                 // (21 on AgentCapability)
   bool runner_available = 9;              // (22 on AgentCapability)
   string install_hint = 10;               // (23 on AgentCapability)
   string registry_version = 11;           // (24 on AgentCapability)
   string display_name = 12;               // DetectedAgent only; needed for registry:*/custom:* rows
   AgentTransport default_transport = 13;  // (25 on AgentCapability) what UNSPECIFIED resolves to (§5.1)
   ```
2. Extend the ADR 0009 messages `GetProfileCapabilitiesRequest` / `RefreshAgentCapabilitiesRequest` (already on `main`) to add `string provider_id = 3;` (on `GetProfileCapabilitiesRequest`) and `string provider_id = 4;` (on `RefreshAgentCapabilitiesRequest`).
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
- On `DaemonEvent.payload`: `AdapterInstallEvent adapter_install_updated = 20;` (`19` is ADR 0009's `capability_updated`). `EventBusActor::concerned_sessions` gets the same broadcast arm as `capability_updated` (`Payload::AdapterInstallUpdated(_) => None`).

### `proto/soramux/v1/coordination.proto`

- On `DelegateTaskRequest`: `string provider_id = 9;`. Effective child agent: `request.provider_id` if set; else `request.provider` if set; else the parent's `provider_id` / `provider`. A non-empty `request.provider_id` is never overridden by `parent.provider`. The parent's `profile_id` is inherited only when the effective child `provider_id` equals the parent's. `CoordinationActor::local_child`, `CoordinationActor::remote_child` (which must accept `provider_id` with `provider == UNSPECIFIED` and copy it onto `CreateSessionRequest`), and `CoordinationRpc::delegate_remote` (which must forward `parent.provider_id`) all apply this rule, so local and cross-cluster delegation from `registry:*` / `custom:*` sessions work. MCP `soramux_delegate_task` and CLI `soramux delegate` accept a `provider_id` (`--provider` also accepts canonical ids such as `custom:my-agent`). `soramux acp` (`crates/soramux-cli/src/acp.rs`) selects agents by `provider_id` instead of the first `acp_available` `AgentProvider`.

---

## 7. Crate Boundaries & Dependencies

Following [architecture-ledger.md](../standards/architecture-ledger.md):

| Crate                                           | Responsibilities                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | Dependency Impact                                                                                                                                                                                                                                                                                                                                     |
| :---------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `soramux-core`                                  | Pure structs (`AgentCatalog`, `AgentLaunchConfig`, `ResolvedAcpEntrypoint`, `RegistryEntry`), `ResolutionSource`, `build_sanitized_env` updates (`BASE_ENV_ALLOWLIST` proxy/CA vars, `npm_config_*` / `UV_*` isolation), `capability_cache_key(profile_id, runtime_kind, provider_id)` and `CachedCapabilityEnvelopeV1.provider_id` (§3.6.5).                                                                                                                                                                                                                                                                                                                                                                                                                     | **No new deps** (keeps existing `soramux-proto`, `serde`, `thiserror`, `uuid`; no `toml`, `tokio`, or network crates).                                                                                                                                                                                                                                |
| `soramux-storage`                               | Migration `0004_provider_id_and_terminal_sessions.sql` (`sessions.provider_id`, nullable `sessions.profile_id`, `custom_agents`, `installed_adapters`), updated `sqlite.rs` session mappers, `HotStore` `CapabilityCacheStore` honoring the `provider_id`-qualified key (no redb table change).                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Existing `sqlx` / `redb`.                                                                                                                                                                                                                                                                                                                             |
| `soramux-runtime`                               | `InteractiveExecTarget` + `pty::spawn_interactive` (bollard TTY exec, `container exec --tty`, WSL; not on the core `RuntimeDriver` trait), `PtyKind`-aware spawn for `AGENT_TRANSPORT_TERMINAL`, pure `stat`-only `detect_agents` (using pre-merged daemon inputs & cached capability/adapter records), Tier 1–4 `resolve_acp_entrypoint`, `HostCapabilityProbe` consuming `CapabilityProbeRequest.acp_entrypoint` + generic `probe_custom`, `node <entrypoint>` / Windows `node <npm-cli.js>` launch, safe archive extraction (Zip-Slip/symlink safe), on-demand shell PTY spawn, container/WSL probing. **No in-process network calls** (no HTTP client in runtime; subprocess `npm`/`uv`/`npx`/`uvx` runs only under daemon-invoked install or Tier 4 launch). | Add `tar`, `flate2`, `zip` (`default-features = false, features = ["deflate"]`) — mature community crates per AGENTS.md Rule 1, recorded in `rust-style.md` `#approved-crates`.                                                                                                                                                                       |
| `soramux-daemon`                                | `AgentCatalog` snapshot in `SharedCtx`, `agents.toml` TOML parsing, `SyncAcpRegistry` HTTPS client + SHA-256 verification, async `InstallAgentAdapter` job manager + `DaemonEvent` emission, `SessionSupervisor` resolver, `CapabilityRegistryActor` catalog-driven detection/fingerprints + `CatalogChanged` + `provider_id`-keyed entries, `AgentCatalogActor` (single writer, `watch` publisher), `OperatorTerminalActor` (hydrated from SQLite, `PtyOwner`-aware `PtyIoActor`, no scrollback for `PTY_KIND_TERMINAL`), optional `SessionArgs.profile`, `ws_pty.rs` operator-only `PTY_KIND_TERMINAL` + `upstream_auth` `kind` copy.                                                                                                                           | Add `toml`, `hyper-rustls` (`default-features = false`, `ring` features only — never `aws-lc-rs`), and `webpki-roots`; wire existing workspace `rustls`, `hyper`, `hyper-util`, and `sha2` into `soramux-daemon/Cargo.toml`. Do **not** reuse `soramux-transport`'s peer client (HTTP/2-only, Ed25519 key-pinned mTLS, no WebPKI roots or redirects). |
| `soramux-sdk`, `soramux-cli`, `packages/web-ui` | SDK `PtyConnection::connect_with_kind`, `soramux agents` CLI commands, Web UI ACP-first picker, async adapter install progress, Terminal tab/mode across all sessions.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Existing deps.                                                                                                                                                                                                                                                                                                                                        |

---

## 8. Migration, Doc Sync & Verification Plan

### 8.1 Mandatory Documentation & Comment Sync

Any implementation PR altering `AGENT_TRANSPORT_UNSPECIFIED` semantics or Terminal mode must simultaneously update:

- [docs/SPEC.md](../SPEC.md): Core Principle 5 (header), §1.3 Minimalist UX, §2.1 (`PtyIoActor` "FALLBACK channel" tree entry and the "Exactly one agent channel per session" bullet → "one agent channel + optional operator shell PTY"), §2.2 (`pty_scrollback` exclusion for `PTY_KIND_TERMINAL`), §2.5 (provider table & adapter policy), §4.1 (`toml` daemon dependency, `tar`/`flate2`/`zip` runtime dependencies), §5 (the `common.proto` row `AgentTransport` values + `ResolutionSource`; the `cluster.proto` row for `SyncAcpRegistry` / `InstallAgentAdapter` / custom-agent RPCs and `provider_id` on the capability requests; the `session.proto` row for `provider_id` and `adapter_install_updated`; the `coordination.proto` row for `DelegateTaskRequest.provider_id`; the `pty.proto` row scope "PTY-transport sessions only" → `PtyKind`), §6 (security model & threat caveat), and §8 (phased implementation plan).
- [docs/adr/0006-acp-native-agent-integration.md](../adr/0006-acp-native-agent-integration.md): **status line only** (`Amended by: [0010](./0010-acp-provider-resolution-and-terminal-mode.md)`); its Decision body is not edited (ADRs are immutable once Accepted, `docs/adr/README.md`). Same rule for ADR 0009 (`Extended by: 0010`).
- [docs/architecture/runtime-isolation.md](./runtime-isolation.md) ("ACP sessions never open a PTY" → operator shell via `OperatorTerminalActor` / `pty::spawn_interactive`).
- [docs/architecture/multi-cluster-mesh.md](./multi-cluster-mesh.md) (`/ws/pty` "only for PTY-transport sessions" → `PtyKind`; relay forwards `AuthHandshake.kind`).
- [docs/standards/rust-style.md](../standards/rust-style.md) `#approved-crates` (`toml`, `hyper-rustls`, `webpki-roots`, `tar`, `flate2`, `zip`).
- [docs/protocols/acp-integration.md](../protocols/acp-integration.md) (§1.2 installation/resolution, §1.6.1 custom command & transport resolution).
- [docs/protocols/connectrpc-and-pty.md](../protocols/connectrpc-and-pty.md) (`/ws/pty` `PtyKind`, operator-only `PTY_KIND_TERMINAL` auth, `upstream_auth` `kind` forwarding, ACP-session Terminal support).
- [docs/architecture/agent-capability-discovery.md](./agent-capability-discovery.md): §3.2 (ACP steps launch the resolved entrypoint, not a `PATH` lookup; Tier 4 runners not probed), §4.1 (`provider_id`-qualified key for `registry:*` / `custom:*` and envelope `provider_id`), §4.2 (binary fingerprint composition from §3.6.4), §6 (`provider_id` on `GetProfileCapabilitiesRequest` / `RefreshAgentCapabilitiesRequest`). [ADR 0009](../adr/0009-dynamic-agent-capability-discovery.md)'s Decision body is not edited (Accepted ADRs are immutable); only its status line is annotated `Extended by: 0010`, and ADR 0010 records the extension.
- [docs/architecture/storage-hybrid.md](./storage-hybrid.md) (`capabilities_cache_v1` key format; SQLite `0004` tables) and [docs/architecture/actor-supervision.md](./actor-supervision.md) (`AgentCatalogActor` + `watch` snapshot, `OperatorTerminalActor`, `PtyOwner` on `PtyIoActor`, `CapabilityRegistryMsg::CatalogChanged`, adapter install job task, `CHILDREN` / `STOP_ORDER`).
- [docs/standards/agent-prompt-template.md](../standards/agent-prompt-template.md) (delegation by `provider_id`).
- `proto/soramux/v1/common.proto` and `proto/soramux/v1/session.proto` inline comments (updating `AGENT_TRANSPORT_UNSPECIFIED` comment in Milestone 2 when behavior flips).

### 8.2 Phased Rollout (Zero-Regression Sequencing)

1. **Milestone 1 (ADR 0010 + Config + Pinned Adapter Resolution + Async `InstallAgentAdapter`; `allow_pty_fallback = true` temporarily):**
   - Accept **ADR 0010** and land additive proto (`AGENT_TRANSPORT_TERMINAL` present on enum, rejected on `CreateSession` with `UNIMPLEMENTED` until Milestone 2) + SQLite `0004` migration (`-- no-transaction` on line 1 before SPDX header).
   - `UpsertCustomAgent` and `agents.toml` (`ReloadAgentConfig`) accept and persist `transport = "terminal"` definitions in Milestone 1, while `CreateSession` rejects `AGENT_TRANSPORT_TERMINAL` (and `detect_agents` reports those custom entries as unavailable for launch) until Milestone 2 enables Terminal mode.
   - Introduce the `AgentCatalog` snapshot + shared `resolve_acp_entrypoint`, and switch `HostCapabilityProbe` / `CapabilityRegistryActor` detection and fingerprints onto it (§3.6) **in the same milestone** that adds Tier 1/3/4, so probes and sessions never disagree.
   - Implement `agents.toml` + `soramux-daemon` Registry sync/async install (`Tier 3`) + exact-pinned `Tier 4` (`npx --yes --prefer-offline` / `NO_BROWSER=1` / `npm_config_cache` / proxy allowlist) so `claude` and `codex` immediately run over ACP on machines with `node`/`npx` or after `InstallAgentAdapter`.
   - Keep `allow_pty_fallback = true` temporarily in Milestone 1 so Cursor (while `acp_command` is unverified) and existing PTY tests/UI do not regress mid-flight.
   - **Web UI / tests required in Milestone 1** (because M1 already switches `codex` / `claude_code` to Tier 4 on cold machines and returns per-catalog `CUSTOM` rows): key and select agents by `providerId` (not `provider`) in `agent-model-picker.tsx` / `agents-settings-section.tsx`, keep the "Custom command" entry (rendered as a UI-local option, since the daemon no longer returns a synthetic `custom_capability` row), and run an **`InstallAgentAdapter` preflight with progress** before `CreateSession` whenever the selected agent's `resolution_source == RUNNER`; update `daemon_e2e.rs`'s `ListAgentCapabilities` assertions for the catalog rows.
2. **Milestone 2 (Operator Terminal Mode + Retire Silent Agent-PTY Fallback):**
   - Ship `OperatorTerminalActor` + `pty::spawn_interactive` + `Session.container_id` persistence, optional `SessionArgs.profile`, `PTY_KIND_TERMINAL` operator-only enforcement + `upstream_auth` `kind` copy in `ws_pty.rs`, Web UI `SessionView` / Inspector Terminal tab / "Switch to Terminal mode" flow, PTY-badge retirement, and `AGENT_TRANSPORT_TERMINAL` standalone sessions.
   - Flip `allow_pty_fallback` default to **`false`**, remove/unify duplicate `AgentLaunchSpec::resolve_transport`, and update doc/proto comments (§8.1) in the same PR.

### 8.3 Verification Gates

- **Unit & Integration Tests:**
  - 4-tier resolution precedence (`override > native > registry_cache > pinned_runner > unavailable`), exact version/lockfile pin enforcement (never `@latest`), `npm_config_cache` + `npm_config_userconfig` + `UV_*` isolation, `[acp].npm_registry`, proxy/CA env passthrough, `NO_BROWSER=1`, Windows `node <npm-cli.js>` `.cmd`-avoidance, Zip-Slip/symlink extraction rejection, and SHA-256 verification failure/opt-in handling.
  - `detect_agents()` latency/purity check (zero subprocesses, zero network).
  - **Capability-discovery integration (§3.6):** `HostCapabilityProbe` launches `acp_entrypoint.argv` (mock ACP agent fixture) instead of a `PATH` lookup; `acp_entrypoint = None` skips ACP steps; a `RUNNER`-resolved entrypoint is never probed by warm-up or forced refresh; `binary_fingerprint` changes when the resolution tier, adapter version, or override hash changes (and also when only an override env value changes, without storing the value); two `custom:*` agents on one `AGENT_PROVIDER_CUSTOM` profile get independent `capabilities_cache_v1` entries; legacy two-part keys and envelopes without `provider_id` still read back; `delete_capabilities_cache_for_profile` removes three-part keys; `InstallAgentAdapter` completion triggers `CatalogChanged` → stale → re-probe.
  - SQLite `0004` migration test against a seeded v1–v3 database with rows in all 5 FK-referencing tables (`sessions.parent_session_id`, `worktrees`, `transcript_items`, `asks`, `task_reports`), verifying nullable `profile_id` read/write and `provider_id` backfill.
- **Daemon & Security E2E Tests:**
  - `CreateSession` matrix covering `UNSPECIFIED`/`ACP`/`TERMINAL`/`PTY` across built-ins, `provider_id`, and `custom_command` in Milestone 1 and Milestone 2;
  - Async `InstallAgentAdapter` emits `DaemonEvent.adapter_install_updated` progress and completion without hitting `CALL_TIMEOUT = 60 s`;
  - Pinned `npx` / Tier 3 shim resolves `claude_code` and `codex` to `AGENT_TRANSPORT_ACP` and completes handshake;
  - **B2 + N2 security & federation gates:** `/ws/pty` with `PTY_KIND_TERMINAL` **rejects** a valid `SORAMUX_SESSION_TOKEN` (`auth_ack{ok=false}`, close `1008`) while accepting local IPC / `web_token` / paired peer operator, including over federated peer relay with `web_token` (verifying `upstream_auth` preserves `PTY_KIND_TERMINAL`);
  - Opening `PTY_KIND_TERMINAL` works on `IDLE`, `RUNNING`, and (host-runtime) `FAILED` ACP sessions including after a daemon restart, is not counted in `ActiveCount`, omits `SORAMUX_SESSION_TOKEN`, writes nothing to `redb` scrollback, survives the shell exiting without affecting the ACP channel, and tears down cleanly on `StopSession`; container sessions with a released runtime return `FAILED_PRECONDITION`.
  - An agent token sending `PTY_KIND_UNSPECIFIED` to an `AGENT_TRANSPORT_TERMINAL` session is rejected; an unknown `kind` value is rejected.
  - Standalone Terminal session with a `codex` profile sets `CODEX_HOME` to the profile dir; without a profile, OCI/WSL drivers start with no profile mount.
  - Migration `0004` with an injected FK violation fails without recording version `4`, and the pool never sees `foreign_keys = 0`.
  - Env layering (§3.3.5): override env cannot replace `SORAMUX_*`; profile `extra_env` beats override env; `node_bin_dir` is on child `PATH`.
  - `/ws/pty` on a live standalone Terminal session attaches to its own PTY (no second shell); stopping a `FAILED` session with an open operator shell stops the shell; container operator shells run in `/workspace` with in-container env; `Session.container_id` is set on container start and cleared on release.
  - Terminal sessions mint no session token and reject `initial_prompt`; `custom:<slug>` with `transport = "terminal"` launches via `TERMINAL` and via `UNSPECIFIED` (Milestone 2); `default_transport` is reported per catalog row.
  - Delegation: explicit `provider_id` beats `parent.provider`; profile inherited only for the same `provider_id`; remote delegation forwards `provider_id`.
  - Restart with a Tier 1/3 entrypoint does not invalidate `capabilities_cache_v1` entries; `cargo tree` shows no `aws-lc-rs` or `chrono`.
  - Identifier validation rejects `..`, `/`, `:` in registry ids, versions, targets, and slugs; redirects to `http://` and oversize bodies are rejected.
- **Workspace Gates:**
  `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo xtask ledger`, `pnpm proto:lint && pnpm proto:gen`, and frontend checks (`pnpm build && pnpm typecheck && pnpm lint && pnpm knip && pnpm test && pnpm format:check`).

---

## 9. Open Questions

1. **Container Terminal Mode shell fallback:** For minimal distroless/scratch agent containers lacking `/bin/sh`, how should the UI display `"No interactive shell in container image"` cleanly?
2. **Custom `node_bin_dir` auto-discovery:** Should soramux strictly require explicit `[acp].node_bin_dir` when `node`/`npx` live only inside `nvm`/`fnm`/`volta`, or also inspect standard `~/.nvm` / `~/.local/share/fnm` / `~/.volta` directories during `HostDriver` resolution?
