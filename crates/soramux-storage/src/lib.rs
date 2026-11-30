//! Hybrid persistence (docs/architecture/storage-hybrid.md):
//! SQLite via `sqlx` (WAL) for relational state and usage analytics, `redb` for the
//! hot `events` ring, `pty_scrollback` and `quota_cache`.
//!
//! Ledger: depends only on `soramux-core` / `soramux-proto`.
//!
//! Phase 1 TODO: `SqliteStore` (migrations under `migrations/`), `HotStore` (redb),
//! implementing the traits in [`soramux_core::storage`].

/// Default SQLite file name under the soramux data directory.
pub const SQLITE_FILE: &str = "soramux.db";
/// Default redb file name under the soramux data directory.
pub const HOT_FILE: &str = "hot.redb";
/// Maximum number of events retained in the redb ring for `WatchEvents` replay.
pub const EVENT_RING_CAPACITY: u64 = 50_000;

/// Storage-layer errors.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// A domain invariant was violated by stored data.
    #[error(transparent)]
    Core(#[from] soramux_core::CoreError),
}
