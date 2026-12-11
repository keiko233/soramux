# Autonomous Bots, Unified Issue Hub, Shared Task Specs & Parallel Race Mode

> Status: Proposed (ADR 0020) · Canonical source: `docs/SPEC.md` §2.1, §5, §6 · Related: [ADR 0011](../adr/0011-t3code-ux-quota-and-orchestration.md), [ADR 0015](../adr/0015-agent-tool-integration-modes.md), [ADR 0016](./source-control-diff-review-and-editor.md), [ADR 0017](./turn-checkpoints-prompt-queue-and-session-branching.md)

This specification extends `soramux` beyond interactive human-initiated sessions to match the three highest-leverage autonomous & multi-agent workflows across the 2026 agent ecosystem:

1. **Orca Bots & T3 Automations:** Persistent bots with plain-Markdown memory (`SOUL.md` / `MEMORY.md`), `jiff`-powered timezone-aware Cron schedules, HMAC-verified inbound Webhooks (GitHub PR check failure, Linear ticket assignment, Slack mentions, Sentry alerts), running on the user's own local/federated subscriptions inside isolated containers/worktrees.
2. **Unified Issue & PR Watch Hub:** Native GitHub, GitLab, and Linear issue triage with 1-click worktree spawning and automatic PR CI failure wakeups.
3. **Traycer-Class Shared `TaskSpec` Artifacts & Orca-Class Parallel `RacePrompt`:** Shared project specifications decomposing into multi-agent tickets with automated second-agent cross-review, plus 1-click N-provider parallel branch racing.

---

## 1. Architectural Guardrails

1. **No prohibited crates (`AGENTS.md` #6):** Timezone-aware Cron scheduling uses **`jiff`** (`jiff::Zoned` + a small pure-Rust 5-field Cron parser in `soramux-core::cron` with unit tests—zero `chrono` dependency!).
2. **Zero circular `.proto` imports:** Introduce a dedicated `proto/soramux/v1/automation.proto` importing only `soramux/v1/common.proto`. `session.proto` imports `automation.proto` for `DaemonEvent.automation_run_updated = 30`. Shared `TaskSpec` and `RaceGroup` orchestration primitives live in `coordination.proto` (which still never imports `session.proto`).
3. **Least-privilege unattended execution:** Every autonomous Bot or Webhook trigger MUST declare an explicit `RuntimeMode` ceiling (default `RUNTIME_MODE_AUTO` inside `RUNTIME_KIND_PODMAN` / `DOCKER` / `APPLE_CONTAINER`, or `RUNTIME_MODE_APPROVAL_REQUIRED` on `RUNTIME_KIND_HOST`—never silently defaulting unattended internet webhooks to `FULL_ACCESS` on bare-metal host!). When an unattended Bot hits a permission gate, it transitions cleanly to `SESSION_STATUS_WAITING_ASK` in the operator's Needs Attention inbox (and triggers Web Push per ADR 0021).

---

## 2. Autonomous Bots, Markdown Memory & Event Triggers (`AutomationActor`)

### 2.1 Bot Identity & Plain-Markdown Memory (`<data_dir>/bots/<bot_slug>/`)

Inspired by **Orca Bots**, each `AutomationBot` owns a human-editable directory under `<data_dir>/bots/<bot_slug>/`:

- `SOUL.md`: Persistent role, coding conventions, allowed repositories, and review checklist.
- `MEMORY.md`: Append/curated operational learnings across runs (e.g. flaky test patterns, team triage rules), bounded to `64 KiB` (injected via ACP `SystemPrompt` on every run; editable by operator via `AutomationService.UpdateBotFiles` or directly on disk).

### 2.2 Trigger Engines (`AutomationActor` under `RootSupervisor`)

1. **Schedule Trigger (`TRIGGER_KIND_CRON`):**
   - Standard 5-field Cron expression (`0 9 * * 1-5` = Weekdays 9:00 AM) + IANA timezone (`America/Los_Angeles`, `Asia/Shanghai`) evaluated via `jiff::tz::TimeZone`.
   - Configurable `concurrency_policy`: `SKIP_IF_RUNNING` (default for digests/sweeps), `QUEUE`, or `PARALLEL_WORKTREE`.
2. **Inbound Webhook Trigger (`TRIGGER_KIND_WEBHOOK`):**
   - Opt-in listener path on `--peer-listen` or dedicated `--webhook-listen 127.0.0.1:<port>` (reverse-proxied via Tailscale Funnel / Cloudflare Tunnel / Nginx).
   - Verifies per-webhook **HMAC-SHA256** (`X-Hub-Signature-256` for GitHub, `Linear-Signature`, Slack signing secret v0, or generic `Authorization: Bearer <secret>`) using `hmac` + `sha2` + constant-time `subtle::ConstantTimeEq` (all already in workspace `Cargo.toml`!).
   - Replay protection: rejects timestamps older than 300 s and deduplicates delivery IDs in `redb` (`webhook_deliveries_v1`, 24h ring).
3. **PR Watch Trigger (`TRIGGER_KIND_PR_WATCH`):**
   - When enabled on a session with an open PR (`GetPrStatus.has_pr == true`), `AutomationActor` polls `gh pr view` / forge status on a polite exponential schedule (60 s → 5 min, pausing once merged/closed).
   - When `ci_status` flips to `"FAILURE"` or new `CHANGES_REQUESTED` review comments arrive, wakes the session (or queues a structured `"CI check <name> failed with logs: ..."` prompt) automatically!

---

## 3. Unified Issue Hub (GitHub, GitLab & Linear)

- `AutomationService.ListProjectIssues` & `StartSessionFromIssue`:
  - **GitHub / GitLab**: Invokes authenticated `gh issue list --json ...` / `glab issue list` (zero duplicate token config when operator CLI is already logged in) or per-project PAT / `op://` secret reference via `hyper-rustls` GraphQL/REST.
  - **Linear**: Queries `https://api.linear.app/graphql` using an operator-configured Linear API key (`op://` supported), caching results for 60 s in `redb`.
  - **1-Click Issue → Worktree Session:** `StartSessionFromIssue` automatically derives branch `fix/<issue-key>-<slug>`, creates `<repo_root>/.worktree/<slug>`, seeds the initial prompt with the issue title, Markdown body, comments, and acceptance labels, and links `Session` back to the external issue URL!

---

## 4. Traycer-Class Shared `TaskSpec` & Cross-Agent Review (`CoordinationService`)

Today, multi-agent delegation in `soramux` is ephemeral parent → child chat (`DelegateTask`). For complex multi-agent features spanning 3+ workers, add a first-class artifact workflow in `CoordinationService`:

1. **`TaskSpec` (`task_specs` table):**
   - Belongs to a `project_id`; holds `title`, versioned `spec_markdown` (problem, architecture constraints, acceptance criteria), and an ordered/DAG list of `TaskTicket`s (`ticket_id`, `title`, `depends_on_ticket_ids`, `assigned_provider_id`, `assigned_model_id`, `worker_session_id`, `review_session_id`, `ticket_state`).
2. **Execution & Automated Cross-Provider Second-Opinion Review:**
   - **Drafting:** Operator asks a planner session (e.g. Claude Opus) to draft a `TaskSpec` via MCP `soramux_spec_upsert`; operator edits/approves the spec in the Web UI **Specs** tab.
   - **Dispatch (`ExecuteTaskSpec`):** `CoordinationActor` launches ready `TaskTicket`s whose dependencies are satisfied, each in its own `.worktree/<spec-slug>-<ticket-slug>` (or shared integration branch worktree).
   - **Mandatory Cross-Review Gate:** When a worker marks a ticket `READY_FOR_REVIEW`, `CoordinationActor` automatically spawns a **read-only Reviewer subagent** (defaulting to a _different_ provider/model when configured, e.g. Codex reviewing Claude's diff!) passing `spec_markdown` + `ticket` + `BRANCH_BASE` unified diff. The reviewer emits a structured `PASS` / `CHANGES_REQUESTED` verdict (`ReviewVerdict` + inline file/line findings); if `CHANGES_REQUESTED`, the worker session is automatically woken with the findings (capped at 2 auto-review rounds before escalating to `AskHuman`)!

---

## 5. Orca-Class Parallel `RacePrompt` ("Same Prompt, N Agents, Pick Winner")

- `CoordinationService.StartRace` (operator-only):
  - Accepts `project_id`, `prompt`, `attachment_ids`, `base_branch`, optional `verification_action_id` (from `soramux.toml`, e.g. `"test"`), and `2..=5` `RaceContenderSpec` entries (`provider_id`, `profile_id`, `model_id`, `reasoning_effort`).
  - Atomically creates $N$ isolated worktrees (`<repo>/.worktree/race-<short_id>-1..N`) and launches all $N$ sessions concurrently, recording a `RaceGroup` in SQLite (`0014_automations_bots_and_shared_specs.sql`).
  - As each contender finishes (`PromptTurnEnded`), optionally runs `verification_action_id` (`cargo test` / `pnpm test`) and records wall-clock duration, token/USD cost, diff stats (`+ins / -del`), and test exit code.
  - **`SelectRaceWinner`:** Merges/promotes the winning contender's worktree branch (or keeps it as a normal active session) and archives + prunes all losing contenders' worktrees in one atomic operation!

---

## 6. Additive Protobuf Contract (`automation.proto` & `coordination.proto`)

### 6.1 New `proto/soramux/v1/automation.proto`

```protobuf
// Copyright (C) 2026 The soramux Authors
// SPDX-License-Identifier: AGPL-3.0-or-later

syntax = "proto3";
package soramux.v1;

import "soramux/v1/common.proto";

service AutomationService {
  // Bots & Markdown Memory (operator only, ADR 0020)
  rpc ListBots(ListBotsRequest) returns (ListBotsResponse);
  rpc UpsertBot(UpsertBotRequest) returns (AutomationBot);
  rpc DeleteBot(DeleteBotRequest) returns (Empty);
  rpc GetBotMemoryFiles(GetBotMemoryFilesRequest) returns (BotMemoryFiles);
  rpc UpdateBotMemoryFiles(UpdateBotMemoryFilesRequest) returns (BotMemoryFiles);
  rpc TriggerBotNow(TriggerBotNowRequest) returns (AutomationRun);
  rpc ListAutomationRuns(ListAutomationRunsRequest) returns (ListAutomationRunsResponse);

  // Unified Issue Hub & PR Watch (operator only, ADR 0020)
  rpc ListProjectIssues(ListProjectIssuesRequest) returns (ListProjectIssuesResponse);
  rpc SetSessionPrWatch(SetSessionPrWatchRequest) returns (PrWatchStatus);
}

enum TriggerKind {
  TRIGGER_KIND_UNSPECIFIED = 0;
  TRIGGER_KIND_MANUAL = 1;
  TRIGGER_KIND_CRON = 2;
  TRIGGER_KIND_WEBHOOK = 3;
  TRIGGER_KIND_PR_WATCH = 4;
}

message AutomationBot {
  string bot_id = 1;
  string slug = 2;
  string name = 3;
  string project_id = 4;
  string provider_id = 5;
  string profile_id = 6;
  string model_id = 7;
  string reasoning_effort = 8;
  RuntimeKind runtime_kind = 9;
  RuntimeMode runtime_mode = 10;
  TriggerKind trigger_kind = 11;
  string cron_expr = 12; // 5-field cron when CRON
  string timezone = 13; // IANA tz (jiff), e.g. "UTC", "America/Los_Angeles"
  string prompt_template = 14;
  bool create_worktree = 15;
  bool enabled = 16;
  int64 next_run_unix_ms = 17;
  int64 last_run_unix_ms = 18;
}

message BotMemoryFiles {
  string bot_id = 1;
  string soul_markdown = 2;
  string memory_markdown = 3;
}

message AutomationRun {
  string run_id = 1;
  string bot_id = 2;
  string session_id = 3;
  TriggerKind trigger_kind = 4;
  string status = 5; // "running" | "completed" | "waiting_ask" | "failed" | "skipped"
  int64 started_unix_ms = 6;
  int64 completed_unix_ms = 7;
  string summary = 8;
}

message ExternalIssue {
  string source = 1; // "github" | "gitlab" | "linear"
  string external_id = 2; // e.g. "412" or "ACME-412"
  string title = 3;
  string body_markdown = 4;
  string url = 5;
  string state = 6;
  repeated string labels = 7;
  string assignee = 8;
  int64 updated_unix_ms = 9;
}

// Standard Request/Response wrappers omitted for brevity; all fields follow buf lint rules.
```

### 6.2 `TaskSpec` & `RaceGroup` Additions in `proto/soramux/v1/coordination.proto`

- Add `CreateTaskSpec`, `UpdateTaskSpec`, `GetTaskSpec`, `ListTaskSpecs`, `ExecuteTaskSpec`, `StartRace`, `GetRaceGroup`, and `SelectRaceWinner` to `CoordinationService`.
- Add `DaemonEvent.payload` tags in `session.proto`:
  - `AutomationRun automation_run_updated = 30;`
  - `TaskSpec task_spec_updated = 31;`
  - `RaceGroup race_group_updated = 32;`

---

## 7. Verification Gates

1. **`jiff` Cron & DST Boundary Unit Tests (`soramux-core::cron`):** Test weekday schedules, month boundaries, and DST spring-forward/fall-back transitions without pulling `chrono` (`cargo xtask ledger` passes).
2. **Webhook HMAC & Replay Negative Tests:** Reject invalid `X-Hub-Signature-256`, expired (> 300 s) timestamps, and replayed delivery IDs; assert host-runtime bots cannot be created with `RUNTIME_MODE_FULL_ACCESS` unless an explicit `--allow-host-unattended-full-access` daemon flag is set.
3. **Cross-Agent Spec Review & Race E2E Tests:** Mock 2 ACP contenders in `StartRace`; verify both run in isolated worktrees, diff stats and test action exit codes populate on `RaceGroup`, and `SelectRaceWinner` prunes only the non-winning worktree.
