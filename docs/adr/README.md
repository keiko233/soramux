# Architecture Decision Records (ADRs)

> Status: Draft (Phase 1 scaffolding) · Canonical source: docs/SPEC.md §1.1, §1.2

An Architecture Decision Record (ADR) captures one architecturally significant
decision: the forces at play, the choice made, and what the team accepts as a
result. ADRs are immutable once accepted. To change a decision, write a new ADR
that supersedes the old one; do not rewrite history. Every ADR lives in
`docs/adr/` and follows the [Michael Nygard format](./0000-template.md).

The `soramux` spec is the source of truth for _what_ the system does.
ADRs record _why_ a specific path was chosen when more than one credible path
existed. If an ADR and the spec disagree, the spec wins and the ADR must be
amended by a new ADR.

## When an ADR is required

An ADR is **REQUIRED** before merge for any of the following:

1. **Custom replacement of a community crate.** The Community-First Rule
   (docs/SPEC.md §1.2) says agents must first check and prefer established
   crates (`ractor`, `bollard`, `gix`/`git2`, `sqlx`, `redb`, `connectrpc`,
   `agent-client-protocol`, ...). Any hand-rolled concurrency primitive,
   container HTTP client, git parser, terminal emulator, or RPC stack requires a
   documented ADR explaining why the community option provably fails a hard
   requirement.
2. **Any change to the protobuf contract.** Adding, removing, renaming, or
   retyping a message, field, enum value, RPC, or method on
   `proto/soramux/v1/*`. This includes changing the `x-cluster-id` or
   `WatchEvents` cursor semantics. `buf breaking --against '.git#branch=main'`
   gates the mechanics; the ADR records the intent and migration plan.
3. **Any crate dependency-ledger exception.** The boundary rules in
   docs/SPEC.md §1.2 (and docs/standards/architecture-ledger.md) forbid
   `soramux-runtime` / `soramux-storage` / `soramux-transport` from depending on
   one another, and forbid `soramux-core` from taking I/O/network dependencies.
   A waiver requires an ADR.
4. **Adding a prohibited dependency.** Anything on the docs/SPEC.md §4.2
   explicit prohibited list (`portable-pty = "0.9"`, `gxhash +aes`, `mimalloc3`,
   `openapi-typescript` / `openapi-fetch` / `openapi-react-query` / `rspc`,
   `chrono`, unstable nightly features) needs an ADR that first amends the
   prohibition. Practically: do not add these; if you believe you must, write
   the ADR proposing the amendment and expect it to be rejected by default.

Other changes (new tests, CI tweaks, internal refactors that keep contracts and
crate boundaries intact) do **not** need an ADR.

## Numbering

- Files are named `NNNN-short-slug.md`, four digits, zero-padded, e.g.
  `0006-openapi-gateway.md`.
- `0000-template.md` is reserved for the template and never assigned a
  decision.
- Numbers are allocated monotonically and **never reused**, even if an ADR is
  superseded, deprecated, or withdrawn. Deleted decision numbers leave a gap.
- The reserved range `0001`–`0006` is already allocated (see index).
- Use `git log`/`git status` to claim the next free number before opening a PR;
  allocate numbers in the PR that adds the ADR, not on a shared branch.

## Status lifecycle

| Status         | Meaning                                                                                                                                   |
| :------------- | :---------------------------------------------------------------------------------------------------------------------------------------- |
| **Proposed**   | Written, open for review, not yet binding. May be referenced from code as a planned direction.                                            |
| **Accepted**   | Reviewed and merged; binding on implementation and review. This is the only status that justifies deviating from the spec's default path. |
| **Superseded** | A newer ADR replaced this decision. Keep the file; add `Superseded by: NNNN` near the status line. Do not edit the decision body.         |
| **Deprecated** | No longer recommended but not yet replaced; existing code may still use it, new code must not.                                            |

A status change is itself a one-line ADR amendment (Proposed → Accepted, etc.)
or a new ADR when the decision itself changes. Proposed → Accepted changes are
made by the ADR owner in the merging PR, with the required reviewer approvals.

## Index

| ADR                                                                        | Title                                                                                       | Status   | Supersedes                                                                                                                                                                                                                            |
| :------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------ | :------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| [0000](./0000-template.md)                                                 | Template                                                                                    | —        | —                                                                                                                                                                                                                                     |
| [0001](./0001-connectrpc-over-tonic.md)                                    | ConnectRPC over tonic/gRPC                                                                  | Accepted | —                                                                                                                                                                                                                                     |
| [0002](./0002-ractor-actor-model.md)                                       | `ractor` actor model                                                                        | Accepted | —                                                                                                                                                                                                                                     |
| [0003](./0003-sqlite-redb-hybrid.md)                                       | SQLite + `redb` hybrid storage                                                              | Accepted | —                                                                                                                                                                                                                                     |
| [0004](./0004-worktree-dotdir-standard.md)                                 | `.worktree/` directory standard                                                             | Accepted | —                                                                                                                                                                                                                                     |
| [0005](./0005-proto-codegen-pipeline.md)                                   | Proto codegen pipeline                                                                      | Accepted | —                                                                                                                                                                                                                                     |
| [0006](./0006-acp-native-agent-integration.md)                             | ACP-native agent integration                                                                | Accepted | —                                                                                                                                                                                                                                     |
| [0007](./0007-multi-window-ui-architecture.md)                             | Multi-window UI architecture                                                                | Accepted | —                                                                                                                                                                                                                                     |
| [0008](./0008-model-effort-selection-and-host-browsing.md)                 | Model/effort selection, host directory browsing, and git status                             | Accepted | —                                                                                                                                                                                                                                     |
| [0009](./0009-dynamic-agent-capability-discovery.md)                       | Dynamic agent capability discovery and profile-scoped caching                               | Accepted | [0008](./0008-model-effort-selection-and-host-browsing.md) (partial)                                                                                                                                                                  |
| [0010](./0010-acp-provider-resolution-and-terminal-mode.md)                | Configurable ACP provider resolution and operator Terminal mode                             | Accepted | [0006](./0006-acp-native-agent-integration.md) (amends); extends [0009](./0009-dynamic-agent-capability-discovery.md)                                                                                                                 |
| [0011](./0011-t3code-ux-quota-and-orchestration.md)                        | T3 Code UX alignment, real quota probing, and single-machine multi-agent orchestration      | Proposed | Extends [0009](./0009-dynamic-agent-capability-discovery.md), [0010](./0010-acp-provider-resolution-and-terminal-mode.md)                                                                                                             |
| [0012](./0012-provider-instances-and-account-management.md)                | Unified provider instances, dual-tier home isolation, and live account status management    | Proposed | Extends [0009](./0009-dynamic-agent-capability-discovery.md), [0010](./0010-acp-provider-resolution-and-terminal-mode.md)                                                                                                             |
| [0013](./0013-ml-kem-post-quantum-key-exchange.md)                         | Migrate TLS key exchange to hybrid ML-KEM (`X25519MLKEM768`) via `aws-lc-rs`                | Accepted | Amends [0010](./0010-acp-provider-resolution-and-terminal-mode.md) (`ring`-only TLS provider policy)                                                                                                                                  |
| [0014](./0014-flexible-multi-window-dock-architecture.md)                  | Adobe-grade multi-window dock architecture, EventHub multiplexing, and workspace sync       | Proposed | Amends [0007](./0007-multi-window-ui-architecture.md)                                                                                                                                                                                 |
| [0015](./0015-agent-tool-integration-modes.md)                             | Explicit multi-mode agent tool integration (`MCP`, `Skill + CLI`, `Prompt + CLI`, `Hybrid`) | Accepted | Extends [0006](./0006-acp-native-agent-integration.md), [0010](./0010-acp-provider-resolution-and-terminal-mode.md), [0011](./0011-t3code-ux-quota-and-orchestration.md), [0012](./0012-provider-instances-and-account-management.md) |
| [0016](./0016-source-control-diff-review-and-editor.md)                    | Deterministic Git write loop, multi-scope diff review, and optimistic-locked file editing   | Proposed | Extends [0004](./0004-worktree-dotdir-standard.md), [0008](./0008-model-effort-selection-and-host-browsing.md), [0014](./0014-flexible-multi-window-dock-architecture.md)                                                             |
| [0017](./0017-turn-checkpoints-prompt-queue-and-session-branching.md)      | Turn checkpoints, persistent prompt queue, cross-provider session forking, and secret asks  | Proposed | Extends [0003](./0003-sqlite-redb-hybrid.md), [0006](./0006-acp-native-agent-integration.md), [0011](./0011-t3code-ux-quota-and-orchestration.md)                                                                                     |
| [0018](./0018-live-preview-tunnel-and-visual-design-mode.md)               | Isolated-origin live preview tunnel and opt-in visual Design Mode                           | Proposed | Extends [0013](./0013-ml-kem-post-quantum-key-exchange.md), [0014](./0014-flexible-multi-window-dock-architecture.md)                                                                                                                 |
| [0019](./0019-multi-repo-workspaces-lifecycle-hooks-and-quota-failover.md) | Multi-repo workspaces, TOFU-approved `soramux.toml` lifecycle hooks, and quota failover     | Proposed | Extends [0004](./0004-worktree-dotdir-standard.md), [0011](./0011-t3code-ux-quota-and-orchestration.md), [0012](./0012-provider-instances-and-account-management.md)                                                                  |
| [0020](./0020-automations-issue-hub-shared-specs-and-race-mode.md)         | Autonomous bots, `jiff` Cron & HMAC webhooks, unified Issue Hub, `TaskSpec`, and Race Mode  | Proposed | Extends [0011](./0011-t3code-ux-quota-and-orchestration.md), [0015](./0015-agent-tool-integration-modes.md)                                                                                                                           |
| [0021](./0021-native-desktop-mobile-pwa-ssh-bootstrap-and-distribution.md) | Embedded Web UI distribution, 1-click SSH peer bootstrap, and mobile PWA Web Push           | Proposed | Extends [0007](./0007-multi-window-ui-architecture.md), [0013](./0013-ml-kem-post-quantum-key-exchange.md), [0014](./0014-flexible-multi-window-dock-architecture.md)                                                                 |
| [0022](./0022-direct-cli-protocol-adapters.md)                             | Direct CLI protocol adapters for Codex (`app-server`) and Claude Code (`stream-json`)       | Accepted | Amends [0006](./0006-acp-native-agent-integration.md), [0010](./0010-acp-provider-resolution-and-terminal-mode.md); extends [0009](./0009-dynamic-agent-capability-discovery.md)                                                       |

## Open Questions

- Should ADRs carry a "Deciders" and "Consulted" field? The template here is
  intentionally minimal (Nygard 2011) and uses `git blame`/PR history instead.
  A future ADR README amendment can add those fields if the team wants them.
- Where do ADRs live for the `packages/*` TS side? This README assumes all
  architecture decisions, Rust or TS, are recorded here. That keeps a single
  index and avoids two numbering schemes; if TS-only ADRs become numerous,
  revisit with a new ADR.
