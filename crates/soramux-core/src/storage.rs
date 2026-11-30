//! Storage abstractions implemented by `soramux-storage`
//! (docs/architecture/storage-hybrid.md). Draft shapes.

use std::future::Future;

/// `(seq, encoded DaemonEvent)` pairs, oldest first.
pub type ReplayBatch = Vec<(u64, Vec<u8>)>;

/// Append-only, seq-ordered event log backing `WatchEvents(after_seq)` replay (redb `events`).
pub trait EventLog: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Persists an encoded `DaemonEvent` and returns its assigned, strictly monotonic `seq`.
    fn append(
        &self,
        encoded_event: Vec<u8>,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;

    /// Returns retained events with `seq > after_seq`, oldest first, or `None` if
    /// `after_seq` predates the retained window (client must re-snapshot).
    fn replay_after(
        &self,
        after_seq: u64,
        limit: usize,
    ) -> impl Future<Output = Result<Option<ReplayBatch>, Self::Error>> + Send;
}
