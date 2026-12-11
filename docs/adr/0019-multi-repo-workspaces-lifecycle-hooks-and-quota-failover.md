# ADR 0019: Multi-Repo Workspaces, TOFU-Approved `soramux.toml` Lifecycle Hooks, and Automated Quota Failover

## Context

Polyrepo teams frequently coordinate changes across multiple Git repositories (`api` + `web` + `infra`) that do not live in a single monorepo, need per-worktree setup/dev/test/teardown commands with collision-free port allocation across parallel worktrees, and hit provider 429 / 5-hour session quota limits mid-task even when secondary authenticated `AccountProfile` instances exist (`ADR 0012`, `quota-dialog.tsx` `TODO(wave-2)`). Executing repository-supplied `soramux.toml` hooks automatically on clone without operator approval would create an arbitrary code-execution vector.

## Decision

We will extend `Project` with `ProjectKind` (`SINGLE_REPO`, `MULTI_REPO_DIR`, `WORKSPACE`) and synchronized multi-repo `.worktree/<slug>` management (`AddProjectRepository`, `RemoveProjectRepository`, `HandoffToWorktree`), parse `soramux.toml` lifecycle hooks gated by SHA-256 Trust-On-First-Use (`ApproveProjectConfig`, `RunProjectAction`, `StopProjectAction`) with deterministic `SORAMUX_PORT_SLOT` environment injection, and implement `AccountFailoverPolicy` (`GetAccountFailoverPolicies`, `SetAccountFailoverPolicy`) for automatic 429 profile rotation and `jiff`-scheduled reset auto-resume (`0013_multi_repo_hooks_and_quota_policy.sql`), as specified in [`docs/architecture/multi-repo-workspaces-lifecycle-hooks-and-quota-failover.md`](../architecture/multi-repo-workspaces-lifecycle-hooks-and-quota-failover.md).

## Alternatives considered

- **Execute `soramux.toml` `setup` hooks implicitly without hash approval**: Rejected because opening or cloning an untrusted repository could run arbitrary shell commands on the host before the operator inspects `soramux.toml`.
- **Global static port numbers across worktrees**: Rejected because running 3+ concurrent agent worktrees launching `pnpm dev` or test databases collides immediately on `EADDRINUSE` without a deterministic per-worktree `SORAMUX_PORT_SLOT`.

## Consequences

- Multi-repo projects gain synchronized branch/worktree creation, unified `<alias>:<path>` diff/status views, and 1-click Local ↔ Worktree handoff.
- Every `soramux.toml` change invalidates its stored SHA-256 digest and requires explicit `ApproveProjectConfig` before hooks can run.
- Rate-limited sessions fail over seamlessly across configured `AccountProfile` fallbacks or pause until `resets_at_unix_ms` and emit `QuotaFailoverTriggered` (`29`).

## Status

`Proposed`

## Date

`2026-12-10`
