# ADR 0002: `ractor` actor model

> Status: Accepted · Date: 2026-12-01

## Context

`soramuxd` owns long-lived state that must survive per-session failures:

- the monotonic `seq` counter and event fan-out (`EventBusActor`),
- per-session PTY masters with 256 KiB ring buffers and `/ws/pty` fan-out,
- serialized git worktree operations (`WorktreeManagerActor`),
- quota probes with backoff (`AccountQuotaActor`),
- remote peers (`PeerRegistryActor`),
- one `SessionActor` per running agent, each owning an OS process or container,
  a PTY, and an optional ACP bridge.

The spec requires strict failure isolation: a PTY panic or container OOM-kill
must terminate only that `SessionActor`, flip `SESSION_STATUS_FAILED`, emit one
`DaemonEvent`, and leave every other session untouched (docs/SPEC.md §2.1).
RPC handlers must stay thin, stateless translators that `call!`/`cast!` typed
messages to actor refs (docs/SPEC.md §2.1). Shared state as
`Arc<RwLock<HashMap<...>>>` is explicitly rejected by the spec.

## Decision

Use **`ractor` `0.16.x`** (pinned `0.16.6` in the workspace) with
`ractor_actors` utilities. Supervision tree per docs/SPEC.md §2.1:

```text
RootSupervisor (OneForOne)
├── EventBusActor
├── PeerRegistryActor
├── AccountQuotaActor
├── UsageScannerActor
├── WorktreeManagerActor
└── SessionSupervisor (OneForOne)
    └── SessionActor [1 per session]
        ├── RuntimeDriver handle
        ├── AcpClientActor          # primary channel (ADR 0006)
        │   └── AcpTerminalActor [0..n]
        └── PtyIoActor              # fallback for non-ACP agents
```

All mutable domain state is owned by actors. The only shared handles are
`ActorRef`s and `tokio` channels. Axum/connect handlers are stateless adapters.

## Alternatives considered

- **`kameo` `0.22.2`.** Ergonomic actor crate on `tokio` with derive macros.
  Plausible and fast to start. Rejected because `ractor` provides explicit
  `SupervisionEvent` trees and `monitors` death-watch that match the spec's
  OneForOne supervision requirement directly; with `kameo` we would hand-build
  an equivalent supervision story. `ractor`'s `&mut State` handler separation
  also keeps long-lived PTY state mutation explicit, which is what the spec
  cites as the selection reason (docs/SPEC.md §2.1).
- **`Arc<RwLock<HashMap<...>>>` shared state.** Rejected by the spec: a panic
  while holding a write lock poisons shared state, there is no per-session
  failure domain, no death-watch, no mailbox backpressure, and no clean child
  process lifecycle ownership. It also makes "terminate only this session"
  impossible without bespoke bookkeeping.
- **Bare `tokio` tasks + channels.** Plausible, but supervision, restart policy,
  and death notifications would be reimplemented by hand — a violation of the
  Community-First Rule (docs/SPEC.md §1.2) and a source of subtle leaks.
- **`actix`.** A mature actor framework, but it brings its own runtime opinions
  and a heavier dependency graph; the spec pins `ractor` and `tokio`.

## Consequences

- Positive: supervision, restart, and per-session failure isolation are
  first-class; PTY backpressure is a mailbox concern, not a lock concern;
  handlers stay thin and testable.
- Positive: `EventBusActor` can own the `seq` assignment and redb persistence
  in one place, making the `WatchEvents` cursor semantics (ADR-derived
  protocol doc) enforceable.
- Negative: actor message passing is more ceremony than direct method calls;
  contributors must learn `ractor` call/cast semantics and avoid holding actor
  refs across `.await` in ways that deadlock mailboxes.
- Negative: `ractor`'s API is still evolving; pinning `0.16.6` means upstream
  changes need a deliberate bump and a compatibility pass.
- Obligation: actor mailbox boundaries are documented in
  docs/architecture/actor-supervision.md (owned by another author); this ADR
  only fixes the framework and top-level tree.

## Status

`Accepted` (2026-12-01). Binding for `soramuxd`'s concurrency model. A change
of actor framework requires a superseding ADR.

## Date

2026-12-01

## Open Questions

- `ractor` 0.16.6 vs the spec's `0.16.5+` floor: confirm 0.16.6 is semver-
  compatible with `ractor_actors` and record the exact pins in the workspace
  `Cargo.toml` (not this ADR).
- `PtyIoActor` fan-out to N `/ws/pty` subscribers: choose bounded per-subscriber
  mailboxes vs a broadcast channel. The slow-consumer close behavior in
  docs/protocols/connectrpc-and-pty.md is "Proposed" until this is settled.
