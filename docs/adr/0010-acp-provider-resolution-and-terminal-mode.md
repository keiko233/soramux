# ADR 0010: Configurable ACP provider resolution and operator Terminal mode

## Context

[ADR 0006](./0006-acp-native-agent-integration.md) makes soramux ACP-native, and [ADR 0009](./0009-dynamic-agent-capability-discovery.md) (Accepted) replaced static model/effort catalogs with profile-scoped capability discovery (`CapabilityRegistryActor`, redb `capabilities_cache_v1` keyed by `(profile_id, runtime_kind)`, `HostCapabilityProbe`). The **launch** side is still static and leaks into discovery:

1. `soramux_core::agent::DEFAULT_AGENTS` hardcodes `acp_command` / `tui_command`; there is no user config, no ACP Registry support, and no way to register third-party ACP agents.
2. `claude` and `codex` have no native `acp` subcommand. Unless `claude-agent-acp` / `codex-acp` are globally installed on `PATH`, `SessionSupervisor::resolve_launch` silently falls back to a raw-TUI PTY session (`AGENT_TRANSPORT_UNSPECIFIED` → PTY), losing transcripts, permission asks, live model switching, usage accounting, and ADR 0009 `acp_live` observation.
3. `HostCapabilityProbe` resolves `claude-agent-acp` / `codex-acp` / `agy` / `opencode` on `PATH` independently of the session launcher, and the registry's host `binary_fingerprint` stats only `DEFAULT_AGENTS` programs. Once adapters can come from overrides, a tool cache, or a pinned runner, probes and sessions would disagree, and installing an adapter would not invalidate cached capabilities.
4. All custom agents share `AGENT_PROVIDER_CUSTOM`, so under ADR 0009's key two custom agents on one profile collide in `capabilities_cache_v1`, and `HostCapabilityProbe` rejects `CUSTOM` entirely.
5. The UI conflates "agent transport PTY" with "a terminal in my workspace": the Inspector Terminal tab opens `/ws/pty` on ACP sessions, which `ws_pty.rs` rejects.

The detailed design is [docs/architecture/acp-provider-resolution-and-terminal-mode.md](../architecture/acp-provider-resolution-and-terminal-mode.md). `docs/adr/README.md` requires an ADR for any protobuf contract change.

## Decision

We will resolve ACP entrypoints through a configurable four-tier chain shared by session launch and capability discovery, and replace silent Agent-PTY fallback with an explicit, operator-only Terminal mode.

1. **Provider identity.** Add a canonical string `provider_id` (`claude_code`, `codex`, `antigravity`, `opencode`, `cursor`, `registry:<id>`, `custom:<slug>`, `terminal`) on `CreateSessionRequest` (17), `Session` (22), `DetectedAgent` (6), `AgentCapability` (19), `GetProfileCapabilitiesRequest` (3), `RefreshAgentCapabilitiesRequest` (4), and `DelegateTaskRequest` (9, so delegation from custom/registry sessions works). `DetectedAgent` also gains `display_name` (12) and `default_transport` (13, mirrored as `AgentCapability` 25), the transport `UNSPECIFIED` resolves to. Delegation resolves the child agent from `provider_id`, then `provider`, then the parent, forwards it across clusters, and inherits the parent's profile only for the same `provider_id`. `AgentProvider` enum values stay as-is; non-built-in ids map to `AGENT_PROVIDER_CUSTOM`.
2. **Resolution chain.** An `AgentCatalog` snapshot, written only by a new `AgentCatalogActor` (serializing every mutation) and published to readers through a `tokio::sync::watch` channel in `SharedCtx` (built-ins + read-only `<data_dir>/agents.toml` + SQLite `custom_agents` / `installed_adapters`) feeds a pure `soramux-runtime` resolver with strict precedence: Tier 1 user override → Tier 2 native `PATH` entrypoint → Tier 3 verified tool cache under `<data_dir>/tools/` → Tier 4 exact-pinned `npx` / `uvx` runner (never `@latest`). Child env layering is fixed: allowlist (+`node_bin_dir` on `PATH`) → runner vars → config-dir isolation → override env → profile `extra_env` → `SORAMUX_*` (always authoritative). The result (`ResolvedAcpEntrypoint`, tagged with `ResolutionSource`) is exposed on `DetectedAgent` / `AgentCapability` fields `7..=11` / `20..=24`.
3. **Capability discovery integration (extends ADR 0009).**
   - `SessionSupervisor` and `CapabilityRegistryActor` call the same resolver on the same snapshot; `CapabilityProbeRequest` carries the `ResolvedAcpEntrypoint` and every ACP probe step launches it instead of a `PATH` lookup. CLI catalog steps (`codex debug models`, `opencode models`, `models_cache.json`) are unchanged.
   - Tier 4 runner entrypoints are never probed (background, warm-up, or forced), and no-op probes are not enqueued for them; they are discovered via `acp_live` or after `InstallAgentAdapter` populates Tier 3. `RecordLiveCapabilities` carries `provider_id`, so `registry:*` / `custom:*` sessions contribute `acp_live` observations.
   - The host `binary_fingerprint` encodes resolution source, adapter identity/version, stat of the resolved files, and a digest (never the plaintext) of the override argv + env key/value pairs, so config reloads, adapter installs, and tier switches invalidate cache entries through ADR 0009's existing fingerprint rule. Catalog rebuilds notify the registry via `CapabilityRegistryMsg::CatalogChanged`.
   - Built-in providers keep the ADR 0009 key `"{profile_id}:{runtime_kind}"`; `registry:*` / `custom:*` entries use `"{profile_id}:{runtime_kind}:{provider_id}"`, with a `#[serde(default)] provider_id` on `CachedCapabilityEnvelopeV1` (`schema_version` stays `1`; empty values are normalized to the built-in id on decode). ADR 0009's TTL, CAS generation, single-flight, field-level merge, read-path, and `capability_updated` semantics are otherwise unchanged.
4. **Operator management RPCs** on `ClusterService` (never in `AGENT_ALLOWED_PROCEDURES`): `SyncAcpRegistry`, `ListAcpRegistry`, `InstallAgentAdapter` (asynchronous job, progress on `DaemonEvent.adapter_install_updated = 20`, SHA-256 required unless `allow_unverified`), `UpsertCustomAgent`, `RemoveCustomAgent`, `ReloadAgentConfig`. Registry HTTPS lives in `soramux-daemon` (a dedicated WebPKI client: `hyper-rustls` with default features off and the `ring` provider only, + `webpki-roots`, at most 5 `https://`-only redirects, capped body sizes), not the key-pinned peer client; `soramux-runtime` makes no in-process network calls. All registry ids, versions, targets, and custom slugs are validated as safe path segments. Archives (`.tar.gz`/`.tgz`/`.zip`/raw only) are extracted with `tar` / `flate2` / `zip` (no default features, so no `chrono`) with Zip-Slip and symlink-escape rejection.
5. **Terminal mode.** Add `AGENT_TRANSPORT_TERMINAL = 3` (standalone operator shell session, nullable `profile_id`) and `PtyKind` on `AuthHandshake.kind = 3`. Any session may get an operator shell PTY (`PTY_KIND_TERMINAL`) from a separate `OperatorTerminalActor` owned by `SessionSupervisor` and hydrated from the stored `Session` row, so it works for `FAILED`/`STOPPED` host sessions and after restarts, and a shell exit never affects the agent channel. Interactive TTY exec lives in `soramux-runtime` (`InteractiveExecTarget`, not the core `RuntimeDriver` trait), uses in-container paths/env, and requires `SessionActor` to persist `Session.container_id`. A live standalone Terminal session's own PTY serves `PTY_KIND_TERMINAL` (no second shell). Standalone Terminal sessions accept a profile of any provider (applying that provider's isolation) or no profile, never receive a session token or initial prompt, and may run a terminal-transport `custom:<slug>` command; profile-bound shells skip rc files by default. `PTY_KIND_TERMINAL` rejects scoped agent tokens (checked after `PTY_KIND_UNSPECIFIED` resolution), is never written to `pty_scrollback_v1`, omits `SORAMUX_SESSION_TOKEN`, and the federation relay forwards `kind`.
6. **Retiring silent fallback (amends ADR 0006 / SPEC §2.1, §2.5).** Milestone 1 keeps `allow_pty_fallback = true`; Milestone 2 flips it to `false`, after which `AGENT_TRANSPORT_UNSPECIFIED` resolves to the catalog entry's `default_transport`: ACP for agents (or `FAILED_PRECONDITION` plus remediation `install_hint`, `runner_available`), `TERMINAL` for `terminal` / terminal-transport `custom:<slug>` entries. `PTY_KIND_AGENT` is accepted only on PTY-transport sessions. `AGENT_TRANSPORT_PTY` remains an explicit, deprecated opt-in.
7. **Storage.** SQLite migration `0004_provider_id_and_terminal_sessions.sql` (`-- no-transaction`, FK-safe `sessions` rebuild adding `provider_id` and making `profile_id` nullable, plus `custom_agents` and `installed_adapters`; the FK check runs before `COMMIT` and aborts through a temporary trigger; migrations run on a dedicated connection, never the pool). No new redb table.

## Alternatives considered

1. **Keep `DEFAULT_AGENTS` and document "install the adapters globally".**
   - _Plausible because_: zero new code paths.
   - _Why it lost_: global `npm -g` installs are unpinned, pollute `PATH`, are invisible to daemon services started without a login shell, and keep the silent PTY downgrade that defeats ADR 0006 and ADR 0009 `acp_live` discovery.
2. **Let `HostCapabilityProbe` keep its own `PATH` lookup and add a separate "adapter present" flag.**
   - _Plausible because_: smallest change to the ADR 0009 code.
   - _Why it lost_: probes and sessions would launch different binaries (override vs `PATH`), and nothing would invalidate `capabilities_cache_v1` after an adapter install, so the UI would show catalogs for an agent that is not the one being run.
3. **Key all capability entries by `(profile_id, runtime_kind, provider_id)` and migrate existing rows.**
   - _Plausible because_: one uniform key shape.
   - _Why it lost_: it rewrites every existing ADR 0009 entry for no behavioral gain; built-in `profile_id`s already imply their provider. Qualifying only non-built-in ids is additive and needs no migration.
4. **Probe Tier 4 runner entrypoints like any other.**
   - _Plausible because_: gives models before the first session.
   - _Why it lost_: a cold `npx` run downloads large packages (Codex ships a native binary) and would exceed `ACP_PROBE_TIMEOUT` and the startup warm-up budget; `InstallAgentAdapter` is the explicit, progress-reporting path.
5. **Embed a Rust ACP shim over `codex app-server`.**
   - _Plausible because_: removes the Node dependency for Codex.
   - _Why it lost (for now)_: hand-rolls an experimental JSON-RPC protocol (ADR 0006/0009 prohibition). It can be revisited as an internal adapter behind the same resolver without a contract change.
6. **Select the PTY kind with a `?kind=terminal` query parameter.**
   - _Plausible because_: no proto change.
   - _Why it lost_: the federation relay and SDK rebuild the `/ws/pty` URL and would drop it; the authenticated handshake is the right place for an authorization-relevant field.

## Consequences

- **Positive:**
  - `claude` and `codex` run over ACP out of the box on machines with Node, deterministically pinned, without touching global `PATH`; third-party ACP agents can be added by config, RPC, or the ACP Registry.
  - Capability discovery always describes the agent that sessions actually launch, and adapter installs/upgrades refresh catalogs automatically.
  - Custom and registry agents get their own capability cache entries and probes.
  - Every session gets a working Terminal tab; agent orchestration and interactive shell access are no longer conflated.
- **Negative / Obligations:**
  - New daemon dependencies (`toml`, `hyper-rustls`, `webpki-roots`; wiring existing `hyper`/`hyper-util`/`sha2`) and runtime dependencies (`tar`, `flate2`, `zip`), recorded in `rust-style.md` approved crates.
  - Milestone 1 already needs Web UI changes (agent selection keyed by `provider_id`, an `InstallAgentAdapter` preflight when an agent resolves to a Tier 4 runner), since it switches cold-cache `claude`/`codex` to runners; the initial catalog is loaded before actors start so restarts do not invalidate capability caches.
  - Two new supervised actors (`AgentCatalogActor`, `OperatorTerminalActor`), `PtyIoActor` ownership generalized via `PtyOwner`, and `SessionArgs.profile` / `OciMountSpec.profile_dir` become optional.
  - A new SQLite migration with an FK-safe table rebuild, and a soramux-maintained set of pinned adapter versions and bundled lockfiles that must be bumped deliberately.
  - Additive proto changes (`pnpm proto:lint && pnpm proto:gen`) and doc updates listed in §8.1 of the architecture doc, including `agent-capability-discovery.md` §3.2/§4.1/§4.2/§6, `storage-hybrid.md`, `actor-supervision.md`, `runtime-isolation.md`, `multi-cluster-mesh.md`, `rust-style.md`, SPEC §2.1/§2.5/§4.1/§5/§6/§8, and both protocol docs. ADR 0006 and ADR 0009 receive status-line annotations only (`Amended by` / `Extended by: 0010`); their bodies are not edited.
  - On `HostDriver`, rejecting agent tokens for `PTY_KIND_TERMINAL` is defense-in-depth only; real isolation from a same-UID agent requires a container runtime.
- **Neutral:** ADR 0009's Decision body is not edited; this ADR records the extension. `AGENT_TRANSPORT_PTY` remains on the wire for compatibility.

## Status

`Accepted` (carbon architecture review rounds 1–3, passed 2026-12-03) — amends [ADR 0006](./0006-acp-native-agent-integration.md) (silent PTY fallback; one agent channel plus an optional operator shell per session) and extends [ADR 0009](./0009-dynamic-agent-capability-discovery.md) (resolved-entrypoint probes, fingerprint composition, `provider_id`-qualified cache keys for non-built-in agents). Amended by: [ADR 0013](./0013-ml-kem-post-quantum-key-exchange.md) (TLS crypto provider moves from `ring` to `aws-lc-rs`; the `ring`-only wording in Decision §4 is historical), [ADR 0022](./0022-direct-cli-protocol-adapters.md) (adds Tier 2.5 `RESOLUTION_SOURCE_DIRECT_CLI` ahead of Tier 3 for `codex` and `claude_code`).

## Date

`2026-12-03`
