# ADR 0020: Autonomous Bots, `jiff` Cron & HMAC Webhooks, Unified Issue Hub, Shared `TaskSpec`, and Parallel Race Mode

## Context

Interactive human-prompted sessions cover ad-hoc development, but competitive agent platforms also support recurring/event-driven autonomous bots with persistent Markdown memory, direct GitHub/GitLab/Linear issue triage and PR CI failure wakeups, shared specification artifacts (`TaskSpec`) with cross-provider review gates, and parallel N-agent branch racing (`RaceGroup`). Under `docs/SPEC.md` §4.2, `chrono` is strictly prohibited and `.proto` files must remain free of circular imports.

## Decision

We will add a pure-Rust 5-field Cron parser in `soramux-core::cron` evaluated with `jiff::Zoned` (zero `chrono`), introduce `proto/soramux/v1/automation.proto` (`AutomationService`: bots with `<data_dir>/bots/<slug>/{SOUL,MEMORY}.md`, constant-time HMAC-SHA256 webhook verification with `redb` replay deduplication, `ListProjectIssues`, and `SetSessionPrWatch`), and extend `CoordinationService` with `TaskSpec` DAG orchestration + cross-provider review and N-worktree `StartRace` / `SelectRaceWinner` (`0014_automations_bots_and_shared_specs.sql`), as specified in [`docs/architecture/automations-issue-hub-shared-specs-and-race-mode.md`](../architecture/automations-issue-hub-shared-specs-and-race-mode.md). Unattended host-runtime triggers enforce a least-privilege `RuntimeMode` ceiling (`APPROVAL_REQUIRED` on bare-metal host unless explicitly overridden).

## Alternatives considered

- **Pull in `cron` / `tokio-cron-scheduler` crates**: Rejected because mainstream Rust cron crates transitively depend on `chrono`, which is explicitly prohibited by `docs/SPEC.md` §4.2 and `cargo xtask ledger`.
- **Put `AutomationService` inside `session.proto`**: Rejected because isolating `automation.proto` (importing only `common.proto`) keeps service boundaries modular while allowing `session.proto` to import `automation.proto` for `DaemonEvent` tag `30` without cycles.

## Consequences

- `soramux-core` stays 100% I/O-free while gaining DST-tested timezone-aware Cron scheduling via `jiff`.
- Autonomous bots, issue-to-worktree triage, PR CI self-healing, Traycer-style `TaskSpec` cross-agent review, and Orca-style N-agent `RaceGroup` workflows run natively on the operator's own subscriptions.

## Status

`Proposed`

## Date

`2026-12-10`
