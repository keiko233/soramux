# ADR 0003: SQLite + `redb` hybrid storage

> Status: Accepted · Date: 2026-12-01

## Context

`soramux` persists two very different shapes of data (docs/SPEC.md §2.2):

1. **Relational, query-heavy state**: clusters, peers, projects, worktrees,
   account profiles, sessions, asks, messages, task reports, and a usage ledger
   that must answer 24h/7d/30d/90d cost and cache-hit rollups with SQL
   aggregation, retained permanently past Claude Code's 30-day pruning.
2. **Hot append-only binary/hot-key state**: the monotonic `DaemonEvent` log
   with a 50,000-event replay ring, PTY scrollback snapshots (256 KiB max per
   session), and quota snapshots with backoff metadata.

Constraints:

- Library crates use typed errors (docs/SPEC.md §1.2), storage sits behind
  `Storage` traits in `soramux-core`, and `soramux-storage` may depend only on
  `soramux-core`/`soramux-proto`.
- High-frequency binary writes must not contend with relational WAL writes.
- Schema evolution for relational tables must be reproducible and reviewable.
- Community-First: prefer `sqlx` and `redb` over hand-rolled stores.

## Decision

Adopt a **hybrid** store behind the `Storage` traits:

- **SQLite via `sqlx`** (`journal_mode = WAL`, `foreign_keys = ON`) at
  `~/.local/share/soramux/soramux.db` for relational state and usage analytics,
  with `sqlx::migrate!` numbered SQL migrations checked in.
  Tables: `clusters`, `peers`, `projects`, `worktrees`, `account_profiles`,
  `sessions`, `asks`, `messages`, `task_reports`, `usage_turns` (indexed on
  `(provider, profile_id, model, timestamp)`).
- **`redb`** at `~/.local/share/soramux/hot.redb` for:
  - `events`: `u64 seq` → Protobuf `DaemonEvent`, ring capped at 50,000,
  - `pty_scrollback`: `&str session_id` → bounded raw terminal bytes
    (256 KiB max),
  - `quota_cache`: `&str profile_id` → `QuotaSnapshot` + backoff metadata.

Each concern has one owning actor/writer: `EventBusActor` writes `events` and
acknowledges the assigned `seq`; `PtyIoActor` writes scrollback; the quota path
writes `quota_cache`. There is exactly one `redb` writer handle per process to
avoid multi-writer lock errors; readers open read transactions.

### Decision rationale (docs/SPEC.md §2.2)

| Dimension                      | SQLite (`sqlx` + WAL)                                                 | `redb`                                                                | Decision                                               |
| :----------------------------- | :-------------------------------------------------------------------- | :-------------------------------------------------------------------- | :----------------------------------------------------- |
| Complex queries & analytics    | Native SQL `GROUP BY`, time rollups, FTS                              | Manual key-range scans, secondary indexes                             | **SQLite** for relational state and usage analytics    |
| Hot append-only / binary blobs | WAL contention under high-frequency binary writes, SQL parse overhead | Zero-copy B-tree, native `u64` key ordering, ideal for Protobuf blobs | **`redb`** for `events`, PTY scrollback, `quota_cache` |
| Schema migrations              | Mature `sqlx::migrate!`                                               | Manual versioned tables                                               | **SQLite** for evolving relational tables              |

## Alternatives considered

- **SQLite only.** Simplest operations story, one file, one backup strategy.
  Rejected: high-frequency `DaemonEvent` appends plus 256 KiB PTY snapshots
  would contend with relational writes in the same WAL, and blob writes add
  SQL parse overhead to the hot path that `WatchEvents` replay depends on.
- **`redb` only.** Excellent for `seq`-ordered events and KV blobs, but
  rejected for relational state: every `GROUP BY` cost rollup and every ad-hoc
  session/message join would be a hand-maintained index — exactly the manual
  work the spec's table calls out. `sqlx::migrate!` is also the only mature,
  reviewable migration path in this stack.
- **PostgreSQL / embedded server.** Rejected: violates zero-port local mode
  (docs/SPEC.md §6) and adds a service dependency to a desktop-first tool.
- **DuckDB for analytics.** Plausible for cost rollups, but rejected for
  Phase 1: it adds a second SQL engine, a second migration story, and a large
  binary for a ledger whose volumes are modest; `sqlx` SQL covers the
  documented queries.
- **A single hand-rolled append-only log file.** Violates Community-First and
  loses ACID replay guarantees.

## Consequences

- Positive: each workload gets the right engine; relational queries stay
  cheap; event replay is a `u64` range scan; migrations are SQL files.
- Positive: the `Storage` trait boundary lets tests swap in in-memory
  SQLite + a temp `redb` file.
- Negative: two files to back up, two failure modes, and a consistency
  question: an event can be committed to `redb` while its relational row is
  mid-transaction. Mitigation: relational state is the source of truth for
  `get/list`, and `WatchEvents` events are advisory state-change notifications;
  the protocol doc requires clients to re-snapshot on cursor loss. Order of
  operations is documented in docs/architecture/storage-hybrid.md.
- Negative: exactly-one-writer discipline for `redb` is an operational rule
  that must be enforced in code review; accidental second opens fail.
- Obligation: migration rules (backward-only versions, no destructive edits
  to applied migrations) live in docs/architecture/storage-hybrid.md.

## Status

`Accepted` (2026-12-01). Binding for `soramux-storage`. Replacing either
engine requires a superseding ADR.

## Date

2026-12-01

## Open Questions

- Should `usage_turns` rollups be materialized into a summary table, or
  computed on demand? The spec requires indexed SQL aggregation; materialized
  views are a later optimization, not a contract change.
- Backup/restore: are `soramux.db` and `hot.redb` snapshotted together (e.g.
  `sqlite3 .backup` + `redb` copy under quiesce), and is a torn pair acceptable
  given the re-snapshot rule? Needs an ops note; not required by the contract.
