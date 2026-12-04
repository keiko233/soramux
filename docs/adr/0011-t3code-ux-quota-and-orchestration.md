# ADR 0011: T3 Code UX alignment, real quota probing, and single-machine multi-agent orchestration

## Context

[ADR 0009](./0009-dynamic-agent-capability-discovery.md) and [ADR 0010](./0010-acp-provider-resolution-and-terminal-mode.md) established profile-scoped dynamic capability discovery and four-tier ACP provider resolution. Four architectural gaps remain between soramux's current daemon/WebUI and a cohesive T3-Code-class daily workflow on a single machine:

1. **Incomplete CLI capability probing:** `agy --output-format json models` is still disabled behind a TODO in `HostCapabilityProbe`, and `CLI_PROBE_MAX_OUTPUT_BYTES` (1 MiB) is dangerously close to `codex debug models`'s ~920 KiB output.
2. **Synthetic quota percentages & missing refresh controls:** `AccountQuotaActor` ships only `LocalQuotaProbe`, which divides local SQLite cost estimates by hardcoded `$25 / $100 / $400` budgets rather than querying or observing real provider quota windows. Neither background auto-refresh nor Web UI manual refresh (`RefreshQuota`) is wired.
3. **Disconnected model/effort/account/permission UX:** `AgentModelPicker` (Home) and `SessionModelPicker` (Session) use incompatible layouts, hide account selection in a footer `<Select>`, cram efforts into a horizontal `ToggleGroup`, lack search/favorites, and have no first-class session-level `RuntimeMode` permission policy for ACP `session/request_permission`.
4. **Incomplete built-in multi-agent orchestration:** `soramux mcp` exposes only a fire-and-forget `soramux_delegate_task` lacking `model_id`, `reasoning_effort`, `role`, `isolation`, `mode` (`async`/`wait`), `runtime_mode`, idempotency, status/cancel tools, and reactive parent wakeup. Managed agents also lack read-only `orchestrator_capabilities` discovery and a separate primitive to launch independent top-level sessions (`session_launch`), and the sidebar flattens subagent child sessions alongside top-level sessions.

The detailed design is [docs/architecture/t3code-ux-and-orchestration.md](../architecture/t3code-ux-and-orchestration.md). `docs/adr/README.md` requires an ADR for all protobuf contract changes.

## Decision

We will align soramux's single-machine experience with T3 Code's UX and Orchestrator V2 semantics while keeping multi-cluster `ClusterId` / `x-cluster-id` plumbing intact for Phase 2:

1. **Dynamic capability discovery upgrades (extends ADR 0009):**
   - Enable `agy --output-format json models` as Step 1 for Antigravity with `HOME=<profile.isolated_config_dir>` isolation (since `agy models` reads `$HOME/.gemini` and does not accept `--gemini-dir`), falling back to and merging with `agy acp`.
   - Raise `CLI_PROBE_MAX_OUTPUT_BYTES` to `4 MiB`, and add `ModelOption.short_name = 6` and `ModelOption.priority = 7` in `cluster.proto`.
2. **Real `CompositeQuotaProbe` + throttled auto/manual refresh:**
   - Replace synthetic USD budget percentages with real provider quota probes and passive observations: Claude Code OAuth `/api/oauth/usage` via the daemon's WebPKI `hyper-rustls` client (10 min panel/post-turn TTL, 30 min background TTL, 60 s manual floor, exponential 429 backoff), Codex JSONL `rate_limits` ingestion + cached observations (5 min panel/post-turn TTL, 20 min background TTL), Antigravity dual-window quota / rate-limit observation, and honest `local-usage` / `api-key` reporting (empty `windows`, no fake percentages) for pay-as-you-go accounts.
   - Add `AccountProfile.short_badge = 9` (for 2-char Icon Rail badges like `AN`/`AU`), `QuotaSnapshot.next_allowed_probe_unix_ms = 9`, `AccountService.UpdateAccountProfile`, and `AccountService.RefreshAllQuotas`.
3. **Session `RuntimeMode` permission policy:**
   - Add `RuntimeMode` (`APPROVAL_REQUIRED`, `AUTO_ACCEPT_EDITS`, `AUTO`, `FULL_ACCESS`) to `common.proto`, `Session.runtime_mode = 23`, `CreateSessionRequest.runtime_mode = 18`, and `SessionService.SetSessionRuntimeMode`.
   - `SessionActor` enforces `RuntimeMode` on ACP `session/request_permission`, cleanly separated from ACP `mode_id` (`default` / `plan`).
4. **Unified three-column Model / Thinking Level / Account Rail UI:**
   - Replace `AgentModelPicker` and `SessionModelPicker` with a shared three-column `ModelEffortPicker` (Left vertical Icon Rail with ★ Favorites + per-account `AgentLogo` tiles with 2-char badges | Middle search + model list + refresh | Right vertical `Thinking Level` pane with model short name).
   - Add Composer footer `RuntimeMode` and `Default/Plan` selectors, and de-clutter cluster/peer chips when zero remote peers are configured.
5. **Built-in multi-agent orchestration (Subagent vs Top-Level Session):**
   - Extend `CoordinationService` (keeping `coordination.proto` free of `session.proto` imports to prevent circular dependencies) with:
     - `GetOrchestratorCapabilities` (scoped read-only discovery of providers, profiles, models, efforts, runtime modes — zero secrets);
     - Upgraded `DelegateTask` (fields `10..=19`: `model_id`, `reasoning_effort`, `role`, `isolation`, `mode`, `timeout_ms`, `runtime_mode`, `interaction_mode`, `title`, `client_request_id`) + `GetTaskStatus`, `CancelTask`, `ListSubagents`, backed by persistent SQLite `delegated_tasks` and **reactive parent wakeup** in `SessionActor`;
     - Independent top-level session tools: `LaunchSession` (`parent_session_id = ""`), `ListManagedSessions`, `ReadSession`, `SendToSession`, `CancelManagedSession`.
   - Add `DaemonEvent.delegated_task_updated = 21`, tiered `full` vs `worker` prompt templates, and enforce safety bounds (`max_depth = 2`, `max_concurrent_children = 8`, `child.runtime_mode <= parent.runtime_mode`).
   - Nest subagents under their parent session in the Web UI sidebar tree and render inline Subagent task cards in the parent transcript; top-level launched sessions appear directly in the project sidebar.
6. **Storage:**
   - Add SQLite migration `0007_orchestration_runtime_mode.sql` adding `sessions.runtime_mode` and the `delegated_tasks` table. The `account_profiles.short_badge` column is owned by ADR 0012's `0006_provider_instances_and_account_config.sql`.

## Alternatives considered

1. **Keep `LocalQuotaProbe` synthetic percentages and only add a Refresh button.**
   - _Why it lost:_ Hardcoded `$25/$100/$400` budgets mislead users on Pro/Max/Ultra subscriptions and drift completely from actual 5h/7d provider rate limits.
2. **Collapse subagent delegation and top-level session spawning into one RPC with a boolean flag.**
   - _Why it lost:_ Subagents require parent-child wakeup, `wait`/`async` modes, idempotency, `shared` worktree default, and hidden sidebar nesting, whereas top-level sessions are independent project threads with distinct lifecycle and sidebar visibility. Modeling both cleanly avoids conflated parameters and matches T3 Code's UX.
3. **Import `session.proto` inside `coordination.proto` to reuse `Session` / `ListSessionsResponse`.**
   - _Why it lost:_ `session.proto` already imports `coordination.proto` (for `DaemonEvent.payload`), which would create a protobuf import cycle. Defining lean `ManagedSessionSummary` and `DelegatedTask` messages inside `coordination.proto` avoids cycles and keeps agent-facing payloads minimal.

## Consequences

- **Positive:**
  - Single-machine multi-agent orchestration works end-to-end with cross-provider/cross-model delegation, reactive parent wakeup, and independent session spawning.
  - Model selection, thinking-level control, multi-account switching, permission mode, and real quota monitoring match T3 Code's fast, dense interaction model.
  - All protobuf and storage additions remain backward-compatible and preserve Phase 2 multi-cluster routing.
- **Negative / Obligations:**
  - Additional daemon/RPC surface in `CoordinationActor`, `SessionActor`, `AccountQuotaActor`, `soramux-sdk`, and `soramux-cli` (`soramux mcp`), requiring comprehensive unit and E2E tests.
  - Claude OAuth `/api/oauth/usage` is an upstream endpoint subject to strict 429 rate limits; strict TTLs (10–30 min automatic, 60 s manual floor) and exponential backoff must be enforced and tested.
  - Requires keeping `docs/SPEC.md`, `docs/standards/agent-prompt-template.md`, `docs/architecture/agent-capability-discovery.md`, and `docs/protocols/connectrpc-and-pty.md` synchronized as waves land.

## Status

`Proposed` — extends [ADR 0009](./0009-dynamic-agent-capability-discovery.md) and [ADR 0010](./0010-acp-provider-resolution-and-terminal-mode.md).

## Date

`2026-12-03`
