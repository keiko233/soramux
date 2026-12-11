//! Hybrid persistence (docs/architecture/storage-hybrid.md):
//! SQLite via `sqlx` (WAL) for relational state and usage analytics, `redb` for the
//! hot `events` ring, `pty_scrollback`, `quota_cache`, and `capabilities_cache`.
//!
//! Ledger: depends only on `soramux-core` / `soramux-proto`.

pub mod hot;
pub mod sqlite;
pub mod sqlite_automations_and_specs;
pub mod sqlite_checkpoints_and_queue;
pub mod sqlite_multi_repo_and_failover;
pub mod sqlite_viewed_files;
pub mod sqlite_web_push;

pub use hot::HotStore;
pub use sqlite::SqliteStore;

/// Default SQLite file name under the soramux data directory.
pub const SQLITE_FILE: &str = "soramux.db";
/// Default redb file name under the soramux data directory.
pub const HOT_FILE: &str = "hot.redb";
/// Maximum number of events retained in the redb ring for `WatchEvents` replay.
pub const EVENT_RING_CAPACITY: u64 = 50_000;
/// Maximum raw PTY scrollback retained per session in the redb hot store (256 KiB).
pub const SCROLLBACK_MAX_BYTES: usize = 262_144;

/// Storage-layer errors.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// A domain invariant was violated by stored data.
    #[error(transparent)]
    Core(#[from] soramux_core::CoreError),
    /// A `SQLx` operation failed.
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    /// A `SQLx` migration failed to apply.
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
    /// A redb operation failed.
    #[error(transparent)]
    Redb(#[from] redb::Error),
    /// JSON encoding or decoding of a stored value failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// A blocking filesystem operation failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A blocking task spawned on the Tokio pool failed.
    #[error("blocking task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
    /// Stored data does not satisfy the expected schema or domain encoding.
    #[error("invalid stored data: {0}")]
    InvalidData(String),
    /// A required row or redb entry does not exist.
    #[error("{entity} `{id}` not found")]
    NotFound {
        /// Logical entity name.
        entity: &'static str,
        /// Requested identifier.
        id: String,
    },
}

impl From<redb::DatabaseError> for StorageError {
    fn from(error: redb::DatabaseError) -> Self {
        Self::Redb(error.into())
    }
}

impl From<redb::TransactionError> for StorageError {
    fn from(error: redb::TransactionError) -> Self {
        Self::Redb(error.into())
    }
}

impl From<redb::TableError> for StorageError {
    fn from(error: redb::TableError) -> Self {
        Self::Redb(error.into())
    }
}

impl From<redb::StorageError> for StorageError {
    fn from(error: redb::StorageError) -> Self {
        Self::Redb(error.into())
    }
}

impl From<redb::CommitError> for StorageError {
    fn from(error: redb::CommitError) -> Self {
        Self::Redb(error.into())
    }
}
