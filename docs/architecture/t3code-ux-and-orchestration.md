# T3 Code UX Alignment, Real Quota Engine & Single-Machine Multi-Agent Orchestration

> Status: Proposed · Canonical source: `docs/SPEC.md` §2.1, §2.5, §5, §6, §8 · Related: [ADR 0006](../adr/0006-acp-native-agent-integration.md), [ADR 0008](../adr/0008-model-effort-selection-and-host-browsing.md), [ADR 0009](../adr/0009-dynamic-agent-capability-discovery.md), [ADR 0010](../adr/0010-acp-provider-resolution-and-terminal-mode.md), [ADR 0011](../adr/0011-t3code-ux-quota-and-orchestration.md)

This specification defines the end-to-end architecture, protobuf contracts, daemon actors, MCP tools, and Web UI components required to align `soramux` with the interaction ergonomics of **T3 Code** while preserving soramux's ACP-native, Rust + ConnectRPC, zero-port-by-default architecture.

---

## 1. Scope & Single-Machine First Invariants

1. **Single-machine orchestration first (Phase 1):** All new orchestration tools, quota probes, and UI flows optimize for local (`cluster_id = "local"`) single-machine multi-agent workflows.
2. **Multi-cluster reservation intact:** Every RPC continues to route through `ClusterRouterLayer` via `x-cluster-id`, and `cluster_id` fields remain on all entities and events so Phase 2 federation requires no wire breaks.
3. **Single-machine UI de-cluttering:** When `ListPeers` returns zero configured remote peers, the Web UI hides/de-emphasizes the cluster/machine switcher chip on Home (`main-home.tsx`) and the peer counter noise in `SidebarUtilityBar`, keeping cluster management accessible inside **Settings → Cluster & Peers**.
4. **Hard repository guardrails (`AGENTS.md`):**
   - `soramux-core` stays pure (zero I/O, zero async runtime, zero network deps).
   - `soramux-storage`, `soramux-transport`, `soramux-runtime` depend only on `soramux-core` + `soramux-proto`, never on each other; only `soramux-daemon` wires them.
   - All protobuf changes are strictly additive (`pnpm proto:lint && pnpm proto:gen`), with zero circular `.proto` imports (`session.proto` imports `coordination.proto`, so `coordination.proto` MUST NOT import `session.proto`).
   - All hand-authored files under `packages/` use lowercase kebab-case; all user-visible Web UI copy uses Paraglide i18n (`en` + `zh`).
   - Reuse the existing `AgentLogo` component (`packages/web-ui/src/components/agent-logo.tsx`) for provider icons.

---

## 2. Dynamic Model & Effort Discovery Enhancements (Extends ADR 0009 / 0010)

Building on `CapabilityRegistryActor` and `HostCapabilityProbe` (`crates/soramux-runtime/src/capability/host.rs`):

### 2.1 Per-Provider Probe Upgrades

1. **Antigravity (`agy`) dual-track probe:**
   - **Step 1 (`cli_probe` — fast path):** If `agy` is on the sanitized `PATH`, run `agy --output-format json models` (`--output-format json` is a top-level flag before `models`).
     - **Profile isolation:** `agy models` does not accept `--gemini-dir` / `--app-data-dir` (unlike `agy acp`); it reads `$HOME/.gemini`. Therefore `HostCapabilityProbe` sets `HOME=<profile.isolated_config_dir>` (and ensures `<profile_dir>/.gemini` matches `antigravity_isolation_args`) when invoking `agy --output-format json models`, guaranteeing zero ambient `~/.gemini` credential leakage.
     - Parse JSON model entries (`id`, `name`/`display_name`, `description`, `supported_efforts` / `thought_levels`, `default_effort`, `short_name`). Detect unauthenticated responses (e.g., `"Please sign in to view available models"`) and return `auth_required = true`.
   - **Step 2 (`acp_probe` — fallback & effort enrichment):** If Step 1 fails, returns no models, or omits effort options, run `agy acp` with `antigravity_isolation_args(&request.isolated_config_dir)` and merge field-by-field (`models` + `supported_efforts`) via ADR 0009's field-level merge.
2. **Codex (`codex`) stdout cap & metadata:**
   - Increase `CLI_PROBE_MAX_OUTPUT_BYTES` in `crates/soramux-runtime/src/capability/host.rs` from `1 MiB` to **`4 MiB`** (`codex debug models` already emits ~920 KiB due to embedded `model_messages.instructions_template`).
   - Continue streaming/serde parsing ignoring unknown fields; extract `slug`, `display_name`, `description`, `default_reasoning_level`, `supported_reasoning_levels`, and `priority` (sort ascending by `priority` when present).
3. **Claude Code (`claude`), OpenCode (`opencode`), Custom/Registry:**
   - Keep ADR 0009/0010 pipelines (`claude-agent-acp` ACP probe, `opencode models [--refresh]` + `opencode acp`, generic `probe_custom` ACP probe).
4. **Model short names (`ModelOption.short_name`):**
   - Populate `short_name` when known from provider metadata or derive deterministically in `soramux-core::capability` (e.g. stripping common vendor prefix `"Gemini "` → `"4 Neon"`, `"Claude "` → `"Opus 5.5"`), used in the right-hand `Thinking Level` pane header.

---

## 3. Real Provider Quota Engine & Throttled Auto/Manual Refresh

### 3.1 Retiring Fake Budget Percentages

`LocalQuotaProbe` in `crates/soramux-daemon/src/actors/account.rs` currently computes synthetic percentages against hardcoded USD budgets (`$25 / $100 / $400`). Replace this with a **`CompositeQuotaProbe`** (injected into `AccountQuotaActor`) that reports **real provider windows when available** and **honest local usage without fake percentages** when a provider has no quota endpoint:

| Provider                        | Primary Active Probe                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | Passive Signal Ingestion                                                                                                                                               | Fallback when unavailable / API-key                                                                                                                                                    |
| :------------------------------ | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Claude Code (`claude_code`)** | Read OAuth access token from `<profile_dir>/.credentials.json` (never logged); `GET https://api.anthropic.com/api/oauth/usage` via the daemon's existing WebPKI `hyper-rustls` client (with `anthropic-beta: oauth-2025-04-20` & required headers, 10 s timeout). Parse 5-hour (`five_hour`) and 7-day (`seven_day`, plus model-specific windows if present) `utilization` (0..100) and `resets_at`. On HTTP 429, record `QuotaProbeOutcome::RateLimited` with `Retry-After` or exponential backoff. | ACP `usage_update` + rate-limit error interception from `SessionActor` + `.soramux-rate-limit.json`.                                                                   | If profile uses `ANTHROPIC_API_KEY` (no OAuth credentials), return `source = "api-key"` with empty `windows` (UI renders local token/USD rollup from `GetUsageSummary`, never fake %). |
| **Codex (`codex`)**             | Inspect latest rate-limit snapshot in `<profile_dir>/sessions/**/*.jsonl` (`rate_limits` payloads containing `primary` 5h and `secondary` 7d `used_percent` + `resets_at`); if stale/absent and OAuth token exists in `<profile_dir>/auth.json`, query Codex usage endpoint or local auth status if available without prompting.                                                                                                                                                                     | `UsageScannerActor` extracts `rate_limits` objects while incrementally scanning Codex JSONL logs and pushes them directly to `AccountQuotaActor::RecordObservedQuota`. | `source = "local-usage"` with empty `windows` if no rate-limit telemetry observed yet.                                                                                                 |
| **Antigravity (`antigravity`)** | Check `<profile_dir>` auth artifacts + local quota cache / Cloud Code quota summary when OAuth token is present (strictly opt-in/best-effort via WebPKI client, zero credential logging); parse 5h rolling window + weekly ceiling when returned.                                                                                                                                                                                                                                                    | Rate-limit / quota exhaustion errors observed on `AcpClientActor` turns push `RecordObservedQuota`.                                                                    | `source = "local-usage"` (or `"unauthenticated"` if not signed in) without fake percentages.                                                                                           |
| **OpenCode / Cursor / Custom**  | Auth readiness check + `.soramux-rate-limit.json` marker.                                                                                                                                                                                                                                                                                                                                                                                                                                            | ACP `usage_update` / rate-limit errors.                                                                                                                                | `source = "local-usage"` / `"api-key"`.                                                                                                                                                |

**Security invariant:** Quota HTTP probing lives strictly inside `soramux-daemon` using the daemon's existing WebPKI client (`hyper-rustls` + `webpki-roots`), never in `soramux-runtime` or `soramux-core`. OAuth tokens are read in-memory from the profile's `isolated_config_dir` and never logged, serialized, or included in `error_message`.

### 3.2 Throttled Auto-Refresh & Manual Refresh Semantics

Per user confirmation, quota refreshes are deliberately conservative to avoid 429 storms while keeping the UI fresh:

| Trigger                                                                                          | Default TTL / Throttle                       | Claude Code TTL / Throttle                                            | Behavior                                                                                                                                                                                                         |
| :----------------------------------------------------------------------------------------------- | :------------------------------------------- | :-------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Manual Refresh** (`force = true`, UI button / CLI)                                             | **60 s** hard floor (`QUOTA_PROBE_FLOOR_MS`) | **60 s** hard floor + 429 exponential backoff (base 60 s, max 30 min) | Immediately probes if past floor & not backing off; if within floor/backoff, returns cached snapshot metadata + `next_allowed_probe_unix_ms` (UI shows cooldown countdown instead of a scary red error).         |
| **Panel-Open Passive Refresh** (`force = false`, opening `QuotaDialog` without clicking Refresh) | **5 min** (`300_000 ms`)                     | **10 min** (`600_000 ms`)                                             | UI calls `RefreshAllQuotas{ force: false }` when opening `QuotaDialog` (or when snapshots are missing); daemon skips any profile whose snapshot is fresher than its provider TTL or in backoff.                  |
| **Post-Turn Automatic Refresh** (after `PromptTurnEnded`)                                        | **5 min** (`300_000 ms`)                     | **10 min** (`600_000 ms`)                                             | `SessionActor` notifies `AccountQuotaActor::MaybeRefreshAfterTurn { profile_id }`; fires only if stale beyond TTL and not in backoff.                                                                            |
| **Background Periodic Auto-Refresh** (actor timer)                                               | **10 min** (`600_000 ms`)                    | **15 min** (`900_000 ms`)                                             | Background ticker in `AccountQuotaActor` refreshes `auth_ready == true` profiles whose cache is older than the background interval, max 2 concurrent probes, broadcasting `DaemonEvent.quota_updated` on change. |

### 3.3 Quota UI Upgrades (`packages/web-ui`)

- Wire `useRefreshQuota` and `useRefreshAllQuotas` in `packages/web-ui/src/api/accounts.ts`.
- In `QuotaDialog`:
  - Trigger throttled `RefreshAllQuotas({ force: false })` on dialog open.
  - Header **Refresh All** button (`force: true`) with spinner; per-account **Refresh** icon button on each `AccountQuotaCard`.
  - Display **last updated relative time** (`fetchedUnixMs`), **source badge** (`OAuth`, `Observed`, `Local Usage`, `Rate Limited`), and **cooldown/backoff countdown** when `nextAllowedProbeUnixMs > now`.
  - **Expired window rendering:** When `window.resetsAtUnixMs > 0 && nowMs >= window.resetsAtUnixMs`, render as `"Reset (refresh to sync)"` instead of stale 100%.
  - **Account short badge (`AN`/`AU`):** Show the profile's 2-char badge next to the account name (editable in Settings → Accounts).
  - For API-key / local-usage accounts with empty `windows`, render a compact local token + estimated USD usage summary card instead of "No quota windows".
- In `EventStreamManager` (`packages/web-ui/src/api/event-stream.ts`): ensure `quota_updated` events live-patch `getQuotaSnapshots` caches immediately across windows.

---

## 4. Session Runtime / Permission Mode (`RuntimeMode`) & Interaction Mode

Aligning with T3 Code's bottom-right permission selector (`完全访问 ^`) and orthogonal interaction mode (`Default` / `Plan`):

### 4.1 `RuntimeMode` Policy Engine

Add `enum RuntimeMode` to `proto/soramux/v1/common.proto`:

- `RUNTIME_MODE_UNSPECIFIED = 0` → resolves to daemon/project default (`RUNTIME_MODE_APPROVAL_REQUIRED` on Host, configurable to `RUNTIME_MODE_AUTO` in OCI containers).
- `RUNTIME_MODE_APPROVAL_REQUIRED = 1` → every ACP `session/request_permission` creates an `AskRequest{kind: ASK_KIND_PERMISSION}` for the human.
- `RUNTIME_MODE_AUTO_ACCEPT_EDITS = 2` → auto-approves ACP permission requests whose tool call kind is file edit / write inside `Session.working_dir` (selecting the ACP `allow_once` or `allow_always` option); shell/command executions still surface as Asks.
- `RUNTIME_MODE_AUTO = 3` → auto-approves read, edit, and standard workspace commands inside `Session.working_dir`; destructive or out-of-workspace operations surface as Asks.
- `RUNTIME_MODE_FULL_ACCESS = 4` → auto-approves all ACP `session/request_permission` requests by selecting the preferred `allow_always` / `allow_once` option (while still preserving `fs_sandbox` worktree confinement in host mode unless explicitly configured).

### 4.2 Live Switching & Persistence

- Persisted as `sessions.runtime_mode` (SQLite migration `0005`), included on `Session` (field 23) and `CreateSessionRequest` (field 18).
- Add `SessionService.SetSessionRuntimeMode(SetSessionRuntimeModeRequest) returns (Session)` so users can toggle permission mode live in a running session without restarting the agent; `SessionActor` updates its active policy immediately and publishes `session_upserted`.
- **Interaction Mode** remains mapped to ACP `Session.current_mode_id` / `SetSessionMode` (`default` vs `plan`, toggleable via Composer pill or `Shift+Tab`).

---

## 5. Three-Column Model + Thinking Level + Account Rail UI

Replace the split two-column `AgentModelPicker` (Home) and narrow `SessionModelPicker` (Session) with a **unified T3-Code-style three-column `ModelEffortPicker`** component (`packages/web-ui/src/features/model-picker/`):

### 5.1 Visual & Interaction Structure

```text
┌──────┬────────────────────────────────────┬───────────────────────────┐
│  ★   │ 🔍 Search models...            [↻] │ Thinking Level     4 Neon │
├──────┼────────────────────────────────────┼───────────────────────────┤
│ [CL] │ [AU] Gemini 4 Neon              ✓  │  Low                      │
│ [CX] │ [AU] Gemini 4 Carbon               │  Medium                   │
│ [AN] │ [AU] Gemini 4 Hydrogen             │  High                  ✓  │
│▎[AU] │ [AU] Orchestrator (Neon)           │  Extra                    │
│ [OC] │ [AU] Orchestrator (Carbon)         │                           │
│ [>_] │ [AU] Claude Opus 5.5               │                           │
│      │ [AU] Claude Sonnet 5.5             │                           │
└──────┴────────────────────────────────────┴───────────────────────────┘
```

1. **Column 1 — Left Vertical Icon Rail (`w-11` / ~44px):**
   - Top pinned **★ Favorites** tab: lists user-starred `(providerId, profileId, modelId, preferredEffort)` entries across all providers/accounts for 1-click switching.
   - Divider, followed by **one icon tile per available `(providerId, profileId)` instance**:
     - Uses `AgentLogo` (`packages/web-ui/src/components/agent-logo.tsx`).
     - When a provider has configured account profile(s), overlays a crisp **2-character short badge** (e.g., `AN`, `AU`, from `AccountProfile.shortBadge`, defaulting to first 2 uppercase alphanumeric chars of `profile.name` when >1 profile exists or badge is set) in the bottom-right corner of the icon.
     - Active rail tile displays a 2px vertical accent bar on the inner edge (matching screenshot).
     - Replaces the old bottom `<Select>` account dropdown completely!
   - Bottom entry for Standalone Terminal (`terminal`) / Custom Command when in Home mode.
2. **Column 2 — Search + Model List (`min-w-[260px] flex-1`):**
   - Top search bar (`Search models…` / `搜索模型...`) with subtle accent bottom underline when focused + compact **Refresh** icon button (`RefreshAgentCapabilities(force = true)`, spinning when `inFlight`).
   - Scrollable model list:
     - Each row shows: `[AgentLogo + tiny profile badge]`, `model.name` (and subtle description tooltip), hover **Star** toggle to pin/unpin favorite, and right-aligned `✓` for selected model.
     - Hovering or keyboard-focusing a model previews its `supported_efforts` in Column 3!
     - When `authRequired` is true or `models` is empty, renders inline status + sign-in / install hint without breaking layout.
3. **Column 3 — `Thinking Level` / `Effort` Panel (`w-[184px]`):**
   - Header: left label `Thinking Level` (i18n), right muted short model name (`model.shortName`, e.g., `4 Neon`).
   - Vertical list of `supported_efforts` for the active/previewed model (`Low`, `Medium`, `High`, `Extra`, `Max`, `Ultra`, etc.) with `✓` on selected effort and optional subtle tooltip for `effort.description`.
   - Clicking an effort selects `(provider, profile, model, effort)` together.
   - If the active/previewed model has 0 supported efforts, shows a subtle empty state (`Default reasoning` / `默认思考等级`).
4. **Home vs Running Session Reuse:**
   - **Home mode:** Full 3-column experience with Favorites + all account instances + Refresh.
   - **Running Session mode (`SessionModelPicker`):** Reuses the exact same 2/3-column Search + Model List + right-side `Thinking Level` layout backed strictly by `session.acpInitJson.configOptions` (ADR 0009 invariant: never overwrites live session choices with global cache; locks rail to the active session's instance).
5. **Composer Footer Bar Controls:**
   - Left: Model & Effort trigger chip (`[Logo+Badge] Gemini 4 Neon · High ^`, shortcut `Cmd/Ctrl+Shift+M`), Project / Worktree toggle (Home), Interaction Mode pill (`Default` / `Plan`, `Shift+Tab`).
   - Right: Runtime / Permission Mode dropdown (`需要审批` / `自动接受编辑` / `自动` / `完全访问 ^`, matching screenshot bottom-right) + Send / Stop button.
6. **Account Short Badge (`AccountProfile.short_badge`):**
   - Stored in SQLite `account_profiles.short_badge` (max 4 chars, normalized uppercase 1–2 chars in UI badge), configurable when creating or editing a profile in Settings → Accounts (`UpdateAccountProfile`).

---

## 6. Built-In Multi-Agent Orchestration (Subagent vs Top-Level Session)

Aligning with T3 Code's Orchestrator V2 dual-primitive design, scoped to single-machine first (with `cluster_id` preserved for future multi-cluster).

### 6.1 Dual Primitive Semantics

| Dimension                 | **Subagent (`DelegateTask` / `soramux_delegate_task`)**                                                                                                                                                                                                                                                                                              | **Top-Level Session (`LaunchSession` / `soramux_session_launch`)**                                               |
| :------------------------ | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------- |
| **`parent_session_id`**   | Caller's `session_id` (strong parent-child link)                                                                                                                                                                                                                                                                                                     | `""` (independent top-level session)                                                                             |
| **Sidebar Visibility**    | Hidden from top-level project list; nested/collapsible under parent session with live child counter badge + inline task card in parent transcript                                                                                                                                                                                                    | Appears directly under its project in the sidebar tree                                                           |
| **Workspace Isolation**   | `isolation`: `"shared"` (default — inherits parent `working_dir`) or `"worktree"` (new `<repo>/.worktree/<slug>` from parent/base branch)                                                                                                                                                                                                            | `workspace_strategy`: `"current"` or `"worktree"` (optional `base_branch`, defaults to repo HEAD/default branch) |
| **Execution Mode**        | `mode`: `"async"` (default, immediate return + **reactive parent wakeup** on completion) or `"wait"` (bounded wait up to `timeout_ms`, max 60 s; returns early on completion, failure, or blocking Ask)                                                                                                                                              | Always async launch; returns `{ session_id, title, working_dir, git_branch, status }`                            |
| **Target Model & Effort** | Explicit `provider_id`, `profile_id`, `model_id`, `reasoning_effort`, `runtime_mode`, `interaction_mode`. **Cross-model effort preservation:** when delegating to a different provider/model without explicit `reasoning_effort`, resolve the target model's `default_effort` from `CapabilityRegistryActor` instead of dropping to lowest fallback. | Same full target selection                                                                                       |
| **Security & Limits**     | `child.runtime_mode <= parent.runtime_mode`; `max_depth = 2`; `max_concurrent_children = 8`; idempotent via `client_request_id`                                                                                                                                                                                                                      | Bounded by local max active sessions; `runtime_mode <= caller.runtime_mode`                                      |

### 6.2 Reactive Parent Wakeup & Task Lifecycle (`delegated_tasks`)

1. **SQLite persistence (`0005_orchestration_runtime_mode_and_badges.sql`):**
   - `delegated_tasks` table: `task_id` (PK), `parent_session_id`, `child_session_id`, `client_request_id` (unique per parent for idempotent retry), `role`, `title`, `isolation`, `work_state` (`working | waiting_ask | waiting_for_children | result_available | failed | cancelled`), `summary`, `artifact_paths_json`, `delivered` (bool), `created_unix_ms`, `updated_unix_ms`, `completed_unix_ms`.
   - `sessions` table: add `runtime_mode INTEGER NOT NULL DEFAULT 0`.
   - `account_profiles` table: add `short_badge TEXT NOT NULL DEFAULT ''`.
2. **State transitions & Wakeup:**
   - When a child session's ACP turn ends (`PromptTurnEnded`), fails (`SESSION_STATUS_FAILED`), stops (`SESSION_STATUS_STOPPED`), hits a blocking Ask (`WAITING_ASK`), or explicitly calls `ReportTaskStatus(done | blocked | failed)`:
     - `CoordinationActor` updates `delegated_tasks.work_state` + `summary` (falling back to the child's final assistant text excerpt from transcript if `ReportTaskStatus` wasn't called) and emits `DaemonEvent.delegated_task_updated`.
     - If the task reaches a terminal state (`result_available` / `failed` / `cancelled`) or `waiting_ask`, `CoordinationActor` notifies `SessionSupervisor` → parent `SessionActor` (`SessionMsg::ChildTaskUpdate`).
     - **Parent Wakeup:** If the parent `SessionActor` is `IDLE`, it automatically injects a concise structured notification turn via ACP `session/prompt` (e.g., `[subagent completed] task_id=... child_session_id=... state=... summary=...`) so the parent wakes up reactively without polling. If the parent is `RUNNING`, the notification is queued and delivered immediately when the parent's current turn ends.
     - Waiters parked by `mode = "wait"` (via `oneshot` in `CoordinationActor`) are woken immediately upon completion, failure, or `waiting_ask`.
3. **Tiered Prompt Injection (`soramux-core::prompt`):**
   - Top-level sessions (`parent_session_id == None`) receive the **`full` orchestrator prompt**: documents `soramux_orchestrator_capabilities`, `soramux_delegate_task`, `soramux_task_status`, `soramux_task_cancel`, `soramux_session_launch`, `soramux_session_read`, `soramux_session_send`, plus anti-polling rules.
   - Subagent sessions (`parent_session_id == Some(_)`) receive the lean **`worker` prompt**: focused on task execution, worktree confinement, `soramux_ask_human`, and `soramux_report_task_status` (instructing the worker NOT to spawn nested subagents unless explicitly asked).

### 6.3 Complete `soramux mcp` Tool Surface

| MCP Tool                                         | Backing RPC                                        | Allowed for Agent Token                  | Purpose                                                                                                                                                                 |
| :----------------------------------------------- | :------------------------------------------------- | :--------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `soramux_orchestrator_capabilities`              | `CoordinationService.GetOrchestratorCapabilities`  | Yes (read-only, zero secrets)            | Discover available providers, account profiles (id, name, badge), cached models + efforts, allowed runtime modes                                                        |
| `soramux_delegate_task`                          | `CoordinationService.DelegateTask`                 | Yes                                      | Spawn a linked subagent (`role`, `mode`: `async`/`wait`, `isolation`: `shared`/`worktree`, `target` provider/profile/model/effort, `runtime_mode`, `client_request_id`) |
| `soramux_task_status`                            | `CoordinationService.GetTaskStatus`                | Yes (own children only)                  | Read delegated task state, summary, artifacts; marks completed result as delivered                                                                                      |
| `soramux_task_cancel`                            | `CoordinationService.CancelTask`                   | Yes (own children only)                  | Cancel/stop a delegated subagent and optionally clean up its worktree                                                                                                   |
| `soramux_list_subagents`                         | `CoordinationService.ListSubagents`                | Yes (own children only)                  | List all subagents spawned by the current session                                                                                                                       |
| `soramux_session_launch`                         | `CoordinationService.LaunchSession`                | Yes (top-level sessions only by default) | Spawn an independent top-level session visible in the sidebar under a project                                                                                           |
| `soramux_session_list`                           | `CoordinationService.ListManagedSessions`          | Yes                                      | List active/recent top-level sessions (optionally filtered by project)                                                                                                  |
| `soramux_session_read`                           | `CoordinationService.ReadSession`                  | Yes                                      | Read metadata, status, and recent transcript summary of a session                                                                                                       |
| `soramux_session_send`                           | `CoordinationService.SendToSession`                | Yes (non-child top-level sessions)       | Send a follow-up prompt to an existing top-level session                                                                                                                |
| `soramux_session_cancel`                         | `CoordinationService.CancelManagedSession`         | Yes (sessions launched by caller)        | Interrupt active turn or stop a launched session                                                                                                                        |
| `soramux_ask_human`                              | `CoordinationService.AskHuman`                     | Yes                                      | Existing human-in-the-loop question                                                                                                                                     |
| `soramux_send_message` / `soramux_list_messages` | `CoordinationService.SendMessage` / `ListMessages` | Yes                                      | Existing inter-session messaging                                                                                                                                        |
| `soramux_report_task_status`                     | `CoordinationService.ReportTaskStatus`             | Yes                                      | Existing structured task report (now updates `delegated_tasks` & triggers parent wakeup)                                                                                |
| `soramux_worktree_*`                             | `WorkspaceService.*`                               | Yes (scoped to project)                  | Existing worktree inspection/prune/lock tools                                                                                                                           |

---

## 7. Additive Protobuf Contract Summary (`proto/soramux/v1/`)

All changes are strictly additive (`pnpm proto:lint` and `buf breaking` clean), with zero circular imports:

1. **`common.proto`**:
   - Add `enum RuntimeMode` (`UNSPECIFIED = 0`, `APPROVAL_REQUIRED = 1`, `AUTO_ACCEPT_EDITS = 2`, `AUTO = 3`, `FULL_ACCESS = 4`).
2. **`cluster.proto`**:
   - `ModelOption`: add `string short_name = 6;`, `int32 priority = 7;`.
3. **`account.proto`**:
   - `AccountProfile`: add `string short_badge = 9;`.
   - `CreateAccountProfileRequest`: add `string short_badge = 4;`.
   - `QuotaSnapshot`: add `int64 next_allowed_probe_unix_ms = 9;`.
   - Add `UpdateAccountProfileRequest`, `RefreshAllQuotasRequest { bool force = 1; repeated string profile_ids = 2; }`.
   - Add RPCs on `AccountService`: `UpdateAccountProfile`, `RefreshAllQuotas`.
4. **`session.proto`**:
   - `Session`: add `RuntimeMode runtime_mode = 23;`.
   - `CreateSessionRequest`: add `RuntimeMode runtime_mode = 18;`.
   - `SetSessionRuntimeModeRequest { string session_id = 1; RuntimeMode runtime_mode = 2; }`.
   - Add RPC on `SessionService`: `SetSessionRuntimeMode`.
   - `DaemonEvent.payload`: add `DelegatedTask delegated_task_updated = 21;`.
5. **`coordination.proto`** (imports ONLY `common.proto`):
   - Add `enum TaskWorkState` (`UNSPECIFIED = 0`, `WORKING = 1`, `WAITING_ASK = 2`, `WAITING_FOR_CHILDREN = 3`, `RESULT_AVAILABLE = 4`, `FAILED = 5`, `CANCELLED = 6`).
   - Add `enum TaskIsolation` (`UNSPECIFIED = 0`, `SHARED = 1`, `WORKTREE = 2`).
   - Add `enum DelegateMode` (`UNSPECIFIED = 0`, `ASYNC = 1`, `WAIT = 2`).
   - Extend `DelegateTaskRequest` fields `10..=19`: `model_id = 10`, `reasoning_effort = 11`, `role = 12`, `isolation = 13`, `mode = 14`, `timeout_ms = 15`, `runtime_mode = 16`, `interaction_mode = 17`, `title = 18`, `client_request_id = 19`.
   - Extend `DelegateTaskResponse` fields `3..=6`: `task_id = 3`, `work_state = 4`, `summary = 5`, `next_hint = 6`.
   - Add `DelegatedTask`, `GetOrchestratorCapabilitiesRequest/Response` (`OrchestratorProviderInstance`, `OrchestratorModelOption`), `GetTaskStatusRequest`, `CancelTaskRequest`, `ListSubagentsRequest/Response`, `LaunchSessionRequest/Response`, `ReadSessionRequest/Response`, `SendToSessionRequest`, `CancelManagedSessionRequest`, `ListManagedSessionsRequest/Response` (`ManagedSessionSummary`).
   - Add RPCs on `CoordinationService`: `GetOrchestratorCapabilities`, `GetTaskStatus`, `CancelTask`, `ListSubagents`, `LaunchSession`, `ReadSession`, `SendToSession`, `CancelManagedSession`, `ListManagedSessions`.

---

## 8. Execution Waves & Verification Plan

### Wave 0 — Contract, Core & Schema Foundation (Sequential, committed first so worktrees inherit generated types)

- Update `proto/soramux/v1/{common,cluster,account,session,coordination}.proto`, run `pnpm proto:lint && pnpm proto:gen`.
- Update `soramux-core` (pure types, `RuntimeMode` policy helper, `short_name` derivation, `AGENT_ALLOWED_PROCEDURES` updates, `full`/`worker` prompt templates, `DelegatedTaskRecord` + storage trait methods).
- Add SQLite migration `crates/soramux-storage/migrations/0005_orchestration_runtime_mode_and_badges.sql` and implement `SqliteStore` methods.
- Verify `cargo check --workspace && cargo xtask ledger && pnpm --filter @soramux/proto-ts build`.

### Wave 1 — Parallel Worktree Implementation (3 independent slices)

- **Slice 1A (`soramux-runtime` + `CapabilityRegistryActor`):** `agy --output-format json models` (`HOME`-isolated) + `agy acp` dual-track probe, Codex 4 MiB cap + `priority`/`short_name`, fixture tests.
- **Slice 1B (`AccountQuotaActor` + `CompositeQuotaProbe` + `UsageScannerActor`):** Real Claude OAuth `/api/oauth/usage` probe, Codex JSONL `rate_limits` ingestion, Antigravity quota/fallback, throttled background + post-turn + panel-open auto-refresh, `RefreshAllQuotas` & `UpdateAccountProfile` RPCs, unit & actor tests.
- **Slice 1C (`SessionActor` + `CoordinationActor` + `soramux-cli` MCP):** `RuntimeMode` ACP permission auto-resolution & `SetSessionRuntimeMode`, `delegated_tasks` lifecycle & reactive parent wakeup, `GetOrchestratorCapabilities` / `GetTaskStatus` / `CancelTask` / `ListSubagents` / `LaunchSession` / `ReadSession` / `SendToSession` / `CancelManagedSession` / `ListManagedSessions` RPCs, `soramux-sdk` methods, `soramux mcp` toolset, daemon E2E tests.

### Wave 2 — Parallel Web UI Implementation (2 independent slices after Wave 0/1)

- **Slice 2A (Three-Column Model/Effort Picker + Composer Controls + Single-Machine Polish):** Unified `ModelEffortPicker` (`features/model-picker/`) with ★ Favorites, `AgentLogo` + 2-char badge Icon Rail, Search + Refresh, right-side `Thinking Level` column, `RuntimeMode` dropdown + `Plan/Default` toggle, Home & Session reuse, single-machine UI de-cluttering, `Cmd/Ctrl+Shift+M` shortcut, Paraglide `en`/`zh` copy, vitest unit tests.
- **Slice 2B (Quota UI + Subagent Sidebar Tree & Inline Cards):** `useRefreshQuota` / `useRefreshAllQuotas`, upgraded `QuotaDialog` (auto-refresh on open throttled 5m/10m, manual refresh all & per-card, cooldown countdown, expired reset rendering, editable 2-char account badge in Settings → Accounts), `EventStreamManager` patches for `quota_updated` & `delegated_task_updated`, nested parent-child sidebar tree (`session-tree.ts` / `project-sidebar.tsx`), and inline Subagent task cards in `AcpTranscriptPanel`, vitest unit tests.

### Wave 3 — Integration & Full Verification Gates

All mandatory gates from `AGENTS.md` must pass before completion:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask ledger
pnpm proto:lint
pnpm build && pnpm typecheck && pnpm lint && pnpm knip && pnpm test && pnpm format:check
```
