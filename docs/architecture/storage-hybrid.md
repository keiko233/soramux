# Storage Hybrid

> Status: Draft (Phase 1 scaffolding) · Canonical source: docs/SPEC.md §2.2

`soramux` uses SQLite for relational state and analytics, and redb for high-frequency append-only or binary hot data. Both are embedded stores behind `Storage` traits defined in `soramux-core`; concrete implementations live in `soramux-storage`. No other crate opens a database directly.

## File Layout

| Store  | Path                                | Purpose                                                                                                    |
| ------ | ----------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| SQLite | `~/.local/share/soramux/soramux.db` | Clusters, peers, projects, worktrees, accounts, sessions, transcript items, asks, messages, reports, usage |
| redb   | `~/.local/share/soramux/hot.redb`   | Event ring, PTY scrollback snapshots, quota cache, agent capability cache                                  |

Paths follow the platform data directory convention used by the daemon. Tests and CI use a per-test temporary directory and never a shared global database. SQLite is opened with `journal_mode = WAL` and `foreign_keys = ON` on every connection that can write.

Pending migrations run on a **single dedicated `SqliteConnection`** opened before the pool (ADR 0010 §4.3), never through the pool: migration `0004` disables `PRAGMA foreign_keys` for a table rebuild, and a failed migration must not leave an enforcement-off connection or an open transaction in the pool. After migrating, the same connection verifies `PRAGMA foreign_keys = 1` and an empty `PRAGMA foreign_key_check`, is closed, and only then is the pool opened (also verifying `foreign_keys = 1` from a pooled connection).

## SQLite Schema

All IDs are UUIDv7 strings stored as `TEXT`. Timestamps are integer milliseconds since the Unix epoch. The proposed columns below are Phase 1 scaffolding; migrations are the source of truth once applied.

### `clusters`

| Column            | Type               | Notes                               |
| ----------------- | ------------------ | ----------------------------------- |
| `cluster_id`      | `TEXT PRIMARY KEY` | `"local"` or peer fingerprint/alias |
| `display_name`    | `TEXT NOT NULL`    | Human-readable label                |
| `os`              | `TEXT NOT NULL`    | `linux`, `windows`, `macos`         |
| `arch`            | `TEXT NOT NULL`    | `x86_64`, `aarch64`                 |
| `daemon_version`  | `TEXT`             | Last reported version               |
| `created_unix_ms` | `INTEGER NOT NULL` | Creation time                       |
| `updated_unix_ms` | `INTEGER NOT NULL` | Last refresh                        |

### `peers`

| Column              | Type                         | Notes                                                |
| ------------------- | ---------------------------- | ---------------------------------------------------- |
| `cluster_id`        | `TEXT PRIMARY KEY`           | Remote cluster ID                                    |
| `endpoint_url`      | `TEXT NOT NULL`              | HTTPS or mTLS endpoint                               |
| `ed25519_pubkey`    | `TEXT NOT NULL`              | Base64 or hex public key                             |
| `alias`             | `TEXT`                       | Optional local alias                                 |
| `online`            | `INTEGER NOT NULL DEFAULT 0` | Boolean                                              |
| `last_seen_unix_ms` | `INTEGER`                    | Last successful health check                         |
| `rtt_ms`            | `INTEGER`                    | Last round-trip time                                 |
| `auth_token`        | `TEXT`                       | Paired token; at-rest protection is an open question |
| `created_unix_ms`   | `INTEGER NOT NULL`           | Pairing time                                         |

### `projects`

| Column                   | Type                         | Notes                                                                                                             |
| ------------------------ | ---------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `project_id`             | `TEXT PRIMARY KEY`           | UUIDv7                                                                                                            |
| `cluster_id`             | `TEXT NOT NULL`              | FK to `clusters.cluster_id`                                                                                       |
| `name`                   | `TEXT NOT NULL`              | Display name                                                                                                      |
| `repo_root`              | `TEXT NOT NULL`              | Canonical repository path                                                                                         |
| `default_runtime`        | `TEXT NOT NULL`              | `RuntimeKind` name                                                                                                |
| `share_rust_build_cache` | `INTEGER NOT NULL DEFAULT 0` | Enables cache modes                                                                                               |
| `build_cache_mode`       | `TEXT`                       | `"a"`, `"b"`, or `NULL`                                                                                           |
| `created_unix_ms`        | `INTEGER NOT NULL`           | Creation time                                                                                                     |
| `updated_unix_ms`        | `INTEGER NOT NULL`           | Last update                                                                                                       |
| `last_used_unix_ms`      | `INTEGER NOT NULL DEFAULT 0` | Last registration or session creation time (migration `0002`); index `(cluster_id, last_used_unix_ms DESC, name)` |

`repo_root` should be unique per cluster.

### `worktrees`

| Column                  | Type                         | Notes                                 |
| ----------------------- | ---------------------------- | ------------------------------------- |
| `worktree_id`           | `TEXT PRIMARY KEY`           | UUIDv7                                |
| `project_id`            | `TEXT NOT NULL`              | FK to `projects.project_id`           |
| `path`                  | `TEXT NOT NULL`              | `<repo_root>/.worktree/<slug>`        |
| `branch`                | `TEXT NOT NULL`              | Git branch                            |
| `bound_session_id`      | `TEXT`                       | FK to `sessions.session_id`, nullable |
| `locked`                | `INTEGER NOT NULL DEFAULT 0` | Lock state                            |
| `lock_owner`            | `TEXT`                       | Session or operator ID                |
| `created_unix_ms`       | `INTEGER NOT NULL`           | Creation time                         |
| `last_analyzed_unix_ms` | `INTEGER`                    | Last analyzer run                     |
| `disk_bytes`            | `INTEGER`                    | Last observed usage                   |
| `is_dirty`              | `INTEGER`                    | Last observed dirty state             |
| `unmerged_commits`      | `INTEGER`                    | Last observed commit count            |

`path` should be unique; a worktree binds to at most one active session.

### `account_profiles`

| Column                  | Type                         | Notes                                                       |
| ----------------------- | ---------------------------- | ----------------------------------------------------------- |
| `profile_id`            | `TEXT PRIMARY KEY`           | UUIDv7                                                      |
| `cluster_id`            | `TEXT NOT NULL`              | FK to `clusters.cluster_id`                                 |
| `name`                  | `TEXT NOT NULL`              | e.g. `claude-work`                                          |
| `provider`              | `TEXT NOT NULL`              | `AgentProvider` name                                        |
| `isolated_config_dir`   | `TEXT NOT NULL`              | Host or container config path                               |
| `extra_env_json`        | `TEXT NOT NULL DEFAULT '{}'` | Serialized `extra_env` map                                  |
| `auth_ready`            | `INTEGER NOT NULL DEFAULT 0` | Boolean                                                     |
| `tool_integration_mode` | `INTEGER NOT NULL DEFAULT 0` | ADR 0015 `ToolIntegrationMode` (0 = auto; migration `0010`) |
| `mcp_surface`           | `INTEGER NOT NULL DEFAULT 0` | ADR 0015 `McpSurface` (0 = auto; migration `0010`)          |
| `created_unix_ms`       | `INTEGER NOT NULL`           | Creation time                                               |
| `updated_unix_ms`       | `INTEGER NOT NULL`           | Last update                                                 |

`(cluster_id, provider, name)` should be unique.

### `sessions`

| Column                            | Type                         | Notes                                                                                                                                                                    |
| --------------------------------- | ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `session_id`                      | `TEXT PRIMARY KEY`           | UUIDv7                                                                                                                                                                   |
| `cluster_id`                      | `TEXT NOT NULL`              | FK to `clusters.cluster_id`                                                                                                                                              |
| `title`                           | `TEXT NOT NULL`              | Display title                                                                                                                                                            |
| `provider`                        | `TEXT NOT NULL`              | `AgentProvider` name                                                                                                                                                     |
| `provider_id`                     | `TEXT NOT NULL DEFAULT ''`   | Canonical provider id (`claude_code`, `registry:<id>`, `custom:<slug>`, `terminal`; migration `0004`). Backfilled from `provider`; `CUSTOM`/`UNSPECIFIED` rows stay `''` |
| `profile_id`                      | `TEXT`                       | FK to `account_profiles.profile_id`; **nullable** for standalone Terminal sessions (migration `0004`). SQL `NULL` ↔ empty `Session.profile_id` on the wire               |
| `runtime_kind`                    | `TEXT NOT NULL`              | `RuntimeKind` name                                                                                                                                                       |
| `container_id`                    | `TEXT`                       | Empty if host runtime                                                                                                                                                    |
| `project_id`                      | `TEXT`                       | FK to `projects.project_id`                                                                                                                                              |
| `working_dir`                     | `TEXT NOT NULL`              | Worktree or repo root                                                                                                                                                    |
| `git_branch`                      | `TEXT`                       | Current branch                                                                                                                                                           |
| `is_worktree`                     | `INTEGER NOT NULL DEFAULT 0` | Boolean                                                                                                                                                                  |
| `status`                          | `TEXT NOT NULL`              | `SessionStatus` name                                                                                                                                                     |
| `parent_session_id`               | `TEXT`                       | Self FK for delegated sessions                                                                                                                                           |
| `failure_reason`                  | `TEXT`                       | Diagnostic on failed sessions                                                                                                                                            |
| `transport`                       | `TEXT NOT NULL`              | `AgentTransport` name (`ACP` / `PTY`); never `UNSPECIFIED` once created                                                                                                  |
| `acp_session_id`                  | `TEXT`                       | ACP `sessionId` assigned by the agent; `NULL` for PTY                                                                                                                    |
| `current_mode_id`                 | `TEXT`                       | ACP current mode id (e.g. `default`, `plan`)                                                                                                                             |
| `acp_init_json`                   | `TEXT`                       | Verbatim ACP init payload (`agentInfo`, `agentCapabilities`, `modes`, `configOptions`)                                                                                   |
| `model_id`                        | `TEXT`                       | Active/requested model identifier (migration `0003`)                                                                                                                     |
| `reasoning_effort`                | `TEXT`                       | Active/requested reasoning-effort level (migration `0003`)                                                                                                               |
| `tool_integration_mode`           | `INTEGER NOT NULL DEFAULT 0` | Requested ADR 0015 `ToolIntegrationMode` (0 = auto); updated by `upsert_session` (migration `0010`)                                                                      |
| `effective_tool_integration_mode` | `INTEGER NOT NULL DEFAULT 0` | Resolved mode after runtime degradation; updated by `upsert_session` (migration `0010`)                                                                                  |
| `integration_warnings_json`       | `TEXT NOT NULL DEFAULT '[]'` | Serialized explicit degradation/advisory warnings; updated by `upsert_session` (migration `0010`)                                                                        |
| `primer_delivered`                | `INTEGER NOT NULL DEFAULT 0` | Internal first-turn primer flag (migration `0010`). **Never touched by `upsert_session`**; use `SessionStore::{get,set}_primer_delivered`                                |
| `created_unix_ms`                 | `INTEGER NOT NULL`           | Creation time                                                                                                                                                            |
| `archived`                        | `INTEGER NOT NULL DEFAULT 0` | Archived sessions are hidden from the default `ListSessions` (migration `0008`); `DeleteSession` hard-deletes the row, its transcript, asks and task reports             |
| `updated_unix_ms`                 | `INTEGER NOT NULL`           | Last transition                                                                                                                                                          |
| `stopped_unix_ms`                 | `INTEGER`                    | Terminal time                                                                                                                                                            |

Indexes: `(cluster_id, status, updated_unix_ms)` and `(project_id, status)`.

Migration `0004` rebuilds this table with SQLite's documented FK-safe recipe (`-- no-transaction`, `PRAGMA foreign_keys = OFF`, `BEGIN IMMEDIATE`, create/copy/drop/rename, verify `PRAGMA foreign_key_check` before `COMMIT` through a temporary abort trigger, then `PRAGMA foreign_keys = ON`) because five tables reference `sessions(session_id)` (`sessions.parent_session_id` self-FK, `worktrees.bound_session_id`, `transcript_items.session_id`, `asks.session_id`, `task_reports.session_id`). A violation aborts the script; sqlx records no version `4` and the open transaction rolls back on connection close.

### `custom_agents` (migration `0004`)

RPC-managed custom agents (`UpsertCustomAgent` / `RemoveCustomAgent`), layered underneath the read-only `<data_dir>/agents.toml` (ADR 0010 §4.1). Enums are stored as proto names.

| Column            | Type                         | Notes                                                                      |
| ----------------- | ---------------------------- | -------------------------------------------------------------------------- |
| `slug`            | `TEXT PRIMARY KEY`           | Validated by `validate_identifier_segment` (`^[a-z0-9][a-z0-9._-]{0,63}$`) |
| `display_name`    | `TEXT NOT NULL`              | Human-readable label                                                       |
| `transport`       | `TEXT NOT NULL`              | `AGENT_TRANSPORT_ACP` or `AGENT_TRANSPORT_TERMINAL`                        |
| `command_json`    | `TEXT NOT NULL`              | Serialized argv                                                            |
| `env_json`        | `TEXT NOT NULL DEFAULT '{}'` | Serialized layer-4 env overrides                                           |
| `config_dir_env`  | `TEXT`                       | Optional config-dir env var name                                           |
| `created_unix_ms` | `INTEGER NOT NULL`           | Preserved across upserts                                                   |
| `updated_unix_ms` | `INTEGER NOT NULL`           | Last upsert                                                                |

### `installed_adapters` (migration `0004`)

Verified Tier 3 ACP adapter installs under `<data_dir>/tools/` (ADR 0010 §3.2, §4.2). All paths are relative to `<data_dir>/tools/`; absolute paths and `.`/`..` components are rejected before write.

| Column              | Type                         | Notes                                                         |
| ------------------- | ---------------------------- | ------------------------------------------------------------- |
| `agent_id`          | `TEXT NOT NULL`              | Registry id or built-in id (`claude_code`, `codex`)           |
| `provider_id`       | `TEXT NOT NULL`              | Built-in or `registry:<id>` `provider_id` (not `custom:*`)    |
| `display_name`      | `TEXT NOT NULL`              | Human-readable label                                          |
| `version`           | `TEXT NOT NULL`              | Exact installed version                                       |
| `target`            | `TEXT NOT NULL`              | Platform target, or `npm` / `uvx` / empty for runner installs |
| `distribution_kind` | `TEXT NOT NULL`              | `binary`, `npx`, or `uvx`                                     |
| `entry_rel_path`    | `TEXT NOT NULL`              | Entrypoint path relative to `<data_dir>/tools/`               |
| `args_json`         | `TEXT NOT NULL DEFAULT '[]'` | Registry-manifest argv                                        |
| `env_json`          | `TEXT NOT NULL DEFAULT '{}'` | Registry-manifest env                                         |
| `sha256`            | `TEXT`                       | Verified digest, when the manifest provided one               |
| `installed_unix_ms` | `INTEGER NOT NULL`           | Install timestamp                                             |

Primary key `(agent_id, version, target)`.

### `transcript_items` (Proposed)

| Column                 | Type                         | Notes                                                                               |
| ---------------------- | ---------------------------- | ----------------------------------------------------------------------------------- |
| `session_id`           | `TEXT NOT NULL`              | FK to `sessions.session_id`                                                         |
| `idx`                  | `INTEGER NOT NULL`           | Per-session monotonic ACP `AcpUpdate.index`                                         |
| `kind`                 | `TEXT NOT NULL`              | ACP `sessionUpdate` discriminator (e.g. `agent_message_chunk`, `tool_call`, `plan`) |
| `update_json`          | `TEXT NOT NULL`              | Verbatim ACP `params.update` object                                                 |
| `acp_protocol_version` | `INTEGER NOT NULL DEFAULT 0` | Negotiated ACP protocol version relayed in `AcpUpdate`                              |
| `unix_ms`              | `INTEGER NOT NULL`           | Persist time                                                                        |

Primary key `(session_id, idx)`. One row per stored ACP `session/update`; `update_json` is verbatim (soramux does not re-model the schema) and clients render it with the official ACP SDK types. Consecutive `*_chunk` updates of the same message are coalesced over an ≈50 ms window before insert; live `WatchEvents` subscribers still receive each chunk. `tool_call_update` items are stored as-is and folded by `toolCallId` client-side.

### `asks`

| Column                   | Type                               | Notes                                                  |
| ------------------------ | ---------------------------------- | ------------------------------------------------------ |
| `ask_id`                 | `TEXT PRIMARY KEY`                 | UUIDv7                                                 |
| `cluster_id`             | `TEXT NOT NULL`                    | FK to `clusters.cluster_id`                            |
| `session_id`             | `TEXT NOT NULL`                    | FK to `sessions.session_id`                            |
| `question`               | `TEXT NOT NULL`                    | Human question                                         |
| `suggested_options_json` | `TEXT NOT NULL DEFAULT '[]'`       | Serialized option list                                 |
| `blocking`               | `INTEGER NOT NULL DEFAULT 0`       | Whether the agent waits                                |
| `kind`                   | `TEXT NOT NULL DEFAULT 'QUESTION'` | `AskKind`: `QUESTION`, `PERMISSION`, `ELICITATION`     |
| `options_json`           | `TEXT NOT NULL DEFAULT '[]'`       | Serialized `AskOption[]` (permission asks)             |
| `selected_option_id`     | `TEXT`                             | Chosen ACP `optionId` for permission asks              |
| `acp_tool_call_json`     | `TEXT`                             | Verbatim ACP `ToolCallUpdate` the permission refers to |
| `acp_schema_json`        | `TEXT`                             | Verbatim ACP elicitation schema (elicitation asks)     |
| `cancelled`              | `INTEGER NOT NULL DEFAULT 0`       | Dismissed; ACP receives the `cancelled` outcome        |
| `resolved`               | `INTEGER NOT NULL DEFAULT 0`       | Boolean                                                |
| `answer`                 | `TEXT`                             | Resolution text                                        |
| `resolved_by_client`     | `TEXT`                             | Client identity                                        |
| `created_unix_ms`        | `INTEGER NOT NULL`                 | Creation time                                          |
| `resolved_unix_ms`       | `INTEGER`                          | Resolution time                                        |

Index: `(session_id, resolved, created_unix_ms)`.

### `messages`

| Column                | Type                         | Notes               |
| --------------------- | ---------------------------- | ------------------- |
| `message_id`          | `TEXT PRIMARY KEY`           | UUIDv7              |
| `from_cluster_id`     | `TEXT NOT NULL`              | Source cluster      |
| `from_session_id`     | `TEXT NOT NULL`              | Source session      |
| `to_cluster_id`       | `TEXT NOT NULL`              | Destination cluster |
| `to_session_id`       | `TEXT NOT NULL`              | Destination session |
| `body`                | `TEXT NOT NULL`              | Message body        |
| `artifact_paths_json` | `TEXT NOT NULL DEFAULT '[]'` | Serialized paths    |
| `created_unix_ms`     | `INTEGER NOT NULL`           | Send time           |

Index: `(to_session_id, created_unix_ms)` and `(from_session_id, created_unix_ms)`.

### `task_reports`

| Column                | Type                         | Notes                                   |
| --------------------- | ---------------------------- | --------------------------------------- |
| `report_id`           | `TEXT PRIMARY KEY`           | UUIDv7                                  |
| `cluster_id`          | `TEXT NOT NULL`              | Reporting cluster                       |
| `session_id`          | `TEXT NOT NULL`              | FK to `sessions.session_id`             |
| `state`               | `TEXT NOT NULL`              | `progress`, `done`, `blocked`, `failed` |
| `summary`             | `TEXT NOT NULL`              | Human summary                           |
| `artifact_paths_json` | `TEXT NOT NULL DEFAULT '[]'` | Serialized paths                        |
| `created_unix_ms`     | `INTEGER NOT NULL`           | Report time                             |

Index: `(session_id, created_unix_ms)`.

### `usage_turns`

| Column               | Type                         | Notes                    |
| -------------------- | ---------------------------- | ------------------------ |
| `usage_turn_id`      | `TEXT PRIMARY KEY`           | Provider turn identifier |
| `provider`           | `TEXT NOT NULL`              | `AgentProvider` name     |
| `profile_id`         | `TEXT NOT NULL`              | Account profile          |
| `model`              | `TEXT NOT NULL`              | Model identifier         |
| `input_tokens`       | `INTEGER NOT NULL DEFAULT 0` | Uncached input           |
| `output_tokens`      | `INTEGER NOT NULL DEFAULT 0` | Output                   |
| `cache_read_tokens`  | `INTEGER NOT NULL DEFAULT 0` | Cache reads              |
| `cache_write_tokens` | `INTEGER NOT NULL DEFAULT 0` | Cache writes             |
| `estimated_api_usd`  | `REAL`                       | Estimated cost           |
| `timestamp_unix_ms`  | `INTEGER NOT NULL`           | Turn timestamp           |
| `source_path`        | `TEXT`                       | Origin log path          |

Index: `(provider, profile_id, model, timestamp_unix_ms)` for 24h/7d/30d/90d rollups. History is retained beyond provider-side pruning.

## redb Tables

redb tables are versioned by name suffix. The current tables are:

| Table                   | Key                                                                                               | Value                                                              | Bound                                                                                                   |
| ----------------------- | ------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------- |
| `events_v1`             | `u64` monotonic `seq`                                                                             | `DaemonEvent` protobuf bytes                                       | Latest 50,000 events                                                                                    |
| `pty_scrollback_v1`     | `&str` session ID                                                                                 | Raw terminal bytes                                                 | 256 KiB per session                                                                                     |
| `quota_cache_v1`        | `&str` profile ID                                                                                 | `QuotaSnapshot` protobuf plus backoff metadata                     | One entry per profile                                                                                   |
| `capabilities_cache_v1` | `"{profile_id}:{runtime_kind}"`, plus `":{provider_id}"` for `registry:*` / `custom:*` (ADR 0010) | Versioned JSON `CachedCapabilityEnvelopeV1` (models, efforts, CAS) | One entry per `(resolved_profile_uuid, runtime_kind)` (built-ins) or `(…, provider_id)` (non-built-ins) |

The event table is a capped ring: after insertion, prune the smallest keys until the count is at most 50,000. `WatchEvents(after_seq)` replays from the smallest available key and reports a gap if the requested cursor is older than the retained window. Scrollback writes replace the previous snapshot atomically, truncating from the front when over 256 KiB. Quota cache values carry `fetched_unix_ms`, failure count, and next-allowed-probe time alongside the protobuf payload as a small versioned envelope. Capability cache values store `CachedCapabilityEnvelopeV1` (see `docs/architecture/agent-capability-discovery.md` §4.1) keyed by resolved profile UUID and `RuntimeKind`, with an extra `provider_id` component for `registry:*` / `custom:*` agents so several custom agents on one profile do not collide; legacy two-part rows decode with `provider_id = ""` and are normalized to the built-in id on read. `AccountQuotaActor::delete_profile` sweeps all runtime entries for a deleted profile via prefix removal (`"{profile_id}:"`) directly through `HotStore` (`CapabilityCacheStore::delete_capabilities_cache_for_profile`).

`acp_update` `DaemonEvent`s are the highest-frequency entries in `events_v1`. **Proposed:** only coalesced transcript items are persisted to the ring (matching `transcript_items`), keeping the 50,000-event window useful for cursor replay; a client whose `after_seq` predates the retained window must re-snapshot via `GetTranscript(after_index)` and then resume `WatchEvents` from the current head.

## Traits and Crate Boundaries

`soramux-core` defines the pure traits and domain types; it has no SQLx, redb, filesystem, or network dependency:

```rust
pub trait EventStore: Send + Sync {
    fn append(&self, event: &DaemonEvent) -> Result<u64, StorageError>;
    fn replay(&self, after_seq: u64, limit: usize) -> Result<Vec<DaemonEvent>, StorageError>;
    fn latest_seq(&self) -> Result<u64, StorageError>;
}

pub trait SessionStore: Send + Sync {
    fn upsert(&self, session: &Session) -> Result<(), StorageError>;
    fn get(&self, session_id: &str) -> Result<Option<Session>, StorageError>;
    fn list(&self, include_stopped: bool) -> Result<Vec<Session>, StorageError>;
}

pub trait WorktreeStore: Send + Sync {
    fn upsert(&self, worktree: &WorktreeInfo) -> Result<(), StorageError>;
    fn list(&self, project_id: &str) -> Result<Vec<WorktreeInfo>, StorageError>;
}
```

Additional narrow traits cover clusters, peers, accounts, transcripts, asks, messages, reports, usage, and agent configuration (`AgentConfigStore` for `custom_agents` / `installed_adapters`, validating every path- or key-forming segment before writing). `soramux-storage` provides SQLite and redb implementations. `soramux-runtime`, `soramux-transport`, and `soramux-sdk` depend only on `soramux-core` and `soramux-proto`; they never depend on `soramux-storage`. Only `soramux-daemon` wires store implementations into actors. `soramux-core` uses `thiserror = "2"` for `StorageError`; `anyhow` is confined to the daemon and CLI boundaries.

## Migration Rules

- SQLite migrations live in `soramux-storage/migrations/` and are compiled with `sqlx::migrate!`.
- Migrations are forward-only. Never edit an applied migration; add a new numbered migration for every schema change.
- Migration filenames use `sqlx`'s monotonic version prefix, for example `0001_initial.sql`.
- Additive columns must be nullable or have a safe default so old writers can coexist during a rolling upgrade.
- Destructive changes require a two-step migration: add and backfill, then remove in a later release.
- `PRAGMA foreign_keys = ON` is set per connection and verified by a startup check.
- Pending migrations run on a dedicated connection opened before the pool. A migration that must
  disable foreign keys (such as the `0004` `sessions` rebuild) may only do so with
  `-- no-transaction` on the first line, and must re-enable enforcement and pass
  `PRAGMA foreign_key_check` before `COMMIT`.
- redb tables are versioned by suffix (`events_v1` -> `events_v2`). A new table is created, backfilled, and switched atomically; old tables are retained for at least one release before cleanup.
- Every migration must be tested against a fresh tempdir database and a database created by the previous release.

## Testing Rules

- Every storage test uses a unique `tempfile::TempDir`; no process-wide database path is shared.
- SQLite tests run with WAL enabled and assert foreign-key enforcement.
- redb tests open the store, write, reopen, and verify bounds and replay semantics.
- Migration tests run `sqlx::migrate!` from empty, from the previous fixture, and verify that re-running is a no-op.
- Event replay tests cover empty stores, exact cursors, cursor gaps, and the 50,000-entry cap.
- Quota cache tests cover TTL expiry, 429 backoff, and forced refresh floor.
- Tests must not depend on real user data directories or environment-provided credentials.

## Open Questions

- **Proposed:** The exact SQLite `user_version`/`sqlx` migration table naming and backup policy are not specified.
- **Proposed:** Whether `auth_token` is encrypted in SQLite or stored only in an OS keyring needs a security ADR.
- **Proposed:** The event ring cap is described as an example ("e.g., latest 50,000"); the operational constant should be configurable.
- **Proposed:** Quota backoff envelope fields and maximum backoff are not defined by the spec.
