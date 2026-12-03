//! redb-backed hot store for high-frequency binary data
//! (docs/architecture/storage-hybrid.md#redb-tables).
//!
//! redb transactions are blocking; every trait method runs them on a Tokio
//! blocking thread so async callers never stall the executor.

use std::fmt;
use std::future::Future;
use std::ops::Bound;
use std::path::Path;
use std::sync::Arc;

use redb::{
    Database, KeyRange, ReadableDatabase as _, ReadableTable as _, ReadableTableMetadata as _,
    TableDefinition,
};
use soramux_core::capability::{
    CAPABILITY_ENVELOPE_SCHEMA_VERSION, CachedCapabilityEnvelopeV1, CapabilityCacheStore,
    capability_cache_key, capability_cache_profile_prefix,
};
use soramux_core::proto::RuntimeKind;
use soramux_core::storage::{
    AccountStatusCacheStore, EventLog, QuotaCacheEntry, QuotaCacheStore, ReplayBatch,
    ScrollbackStore,
};

use crate::{EVENT_RING_CAPACITY, SCROLLBACK_MAX_BYTES, StorageError};

/// `DaemonEvent` protobuf bytes keyed by monotonic sequence number.
const EVENTS_TABLE: TableDefinition<'static, u64, &'static [u8]> =
    TableDefinition::new("events_v1");
/// Raw PTY scrollback bytes keyed by session id.
const SCROLLBACK_TABLE: TableDefinition<'static, &'static str, &'static [u8]> =
    TableDefinition::new("pty_scrollback_v1");
/// Versioned quota cache envelope keyed by profile id.
const QUOTA_TABLE: TableDefinition<'static, &'static str, &'static [u8]> =
    TableDefinition::new("quota_cache_v1");
/// Versioned capability cache envelope keyed by `"{profile_id}:{runtime_kind}"`.
const CAPABILITIES_TABLE: TableDefinition<'static, &'static str, &'static [u8]> =
    TableDefinition::new("capabilities_cache_v1");
/// Protobuf-encoded `AccountStatus` snapshot keyed by `profile_id` (ADR 0012).
const ACCOUNT_STATUS_TABLE: TableDefinition<'static, &'static str, &'static [u8]> =
    TableDefinition::new("account_status_v1");

/// Current quota cache envelope version.
const QUOTA_ENVELOPE_VERSION: u8 = 1;
/// Little-endian `u32` header length preceding the serialized header.
const QUOTA_HEADER_LEN_BYTES: usize = 4;

/// redb-backed hot store (`hot.redb`).
///
/// Holds the `events_v1` replay ring, per-session PTY scrollback snapshots,
/// the quota probe cache, and the agent capability cache. Cloning is cheap: all
/// clones share one database.
#[derive(Clone)]
pub struct HotStore {
    db: Arc<Database>,
    event_ring_capacity: u64,
}

impl fmt::Debug for HotStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HotStore")
            .field("event_ring_capacity", &self.event_ring_capacity)
            .finish_non_exhaustive()
    }
}

impl HotStore {
    /// Opens (or creates) `hot.redb` with the default event ring capacity of
    /// [`EVENT_RING_CAPACITY`].
    ///
    /// # Errors
    /// Returns [`StorageError`] if the parent directory cannot be created, the
    /// redb database cannot be opened, or the hot tables cannot be initialized.
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        Self::open_with_capacity(path, EVENT_RING_CAPACITY)
    }

    /// Opens (or creates) `hot.redb` with an explicit event ring capacity.
    ///
    /// Capacities below one are clamped to one so the sequence counter always
    /// has a retained key to derive from.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the parent directory cannot be created, the
    /// redb database cannot be opened, or the hot tables cannot be initialized.
    pub fn open_with_capacity(path: &Path, event_ring_capacity: u64) -> Result<Self, StorageError> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }

        let db = Database::create(path)?;
        let write = db.begin_write()?;
        {
            write.open_table(EVENTS_TABLE)?;
            write.open_table(SCROLLBACK_TABLE)?;
            write.open_table(QUOTA_TABLE)?;
            write.open_table(CAPABILITIES_TABLE)?;
            write.open_table(ACCOUNT_STATUS_TABLE)?;
        }
        write.commit()?;

        let event_ring_capacity = event_ring_capacity.max(1);
        tracing::debug!(
            path = %path.display(),
            event_ring_capacity,
            "opened hot store"
        );
        Ok(Self {
            db: Arc::new(db),
            event_ring_capacity,
        })
    }
}

/// Runs one blocking redb operation on the Tokio blocking pool.
async fn run_blocking<T, F>(task: F) -> Result<T, StorageError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, StorageError> + Send + 'static,
{
    match tokio::task::spawn_blocking(task).await {
        Ok(result) => result,
        Err(error) => Err(StorageError::Join(error)),
    }
}

fn append_event(db: &Database, capacity: u64, encoded_event: &[u8]) -> Result<u64, StorageError> {
    let write = db.begin_write()?;
    let seq;
    {
        let mut table = write.open_table(EVENTS_TABLE)?;
        seq = table
            .last()?
            .map_or(1, |(key, _)| key.value().saturating_add(1));
        table.insert(seq, encoded_event)?;

        while table.len()? > capacity {
            let Some(first_key) = table.first()?.map(|(key, _)| key.value()) else {
                break;
            };
            table.remove(first_key)?;
        }
    }
    write.commit()?;
    Ok(seq)
}

fn collect_events(
    table: &impl redb::ReadableTable<u64, &'static [u8]>,
    range: impl KeyRange<u64>,
    limit: usize,
) -> Result<ReplayBatch, StorageError> {
    let mut batch = Vec::new();
    for item in table.range(range)?.take(limit) {
        let (key, value) = item?;
        batch.push((key.value(), value.value().to_vec()));
    }
    Ok(batch)
}

fn replay_after(
    db: &Database,
    after_seq: u64,
    limit: usize,
) -> Result<Option<ReplayBatch>, StorageError> {
    let read = db.begin_read()?;
    let table = read.open_table(EVENTS_TABLE)?;

    let Some((first_key, _)) = table.first()? else {
        return Ok(if after_seq == 0 {
            Some(Vec::new())
        } else {
            None
        });
    };
    let min_seq = first_key.value();

    if after_seq == 0 {
        return Ok(Some(collect_events(&table, .., limit)?));
    }

    let max_seq = table.last()?.map_or(min_seq, |(key, _)| key.value());
    if after_seq < min_seq.saturating_sub(1) {
        // The entry immediately following the cursor was already evicted.
        return Ok(None);
    }
    if after_seq >= max_seq {
        return Ok(Some(Vec::new()));
    }

    Ok(Some(collect_events(
        &table,
        (Bound::Excluded(after_seq), Bound::Unbounded),
        limit,
    )?))
}

fn latest_seq(db: &Database) -> Result<u64, StorageError> {
    let read = db.begin_read()?;
    let table = read.open_table(EVENTS_TABLE)?;
    Ok(table.last()?.map_or(0, |(key, _)| key.value()))
}

fn write_scrollback(db: &Database, session_id: &str, bytes: &[u8]) -> Result<(), StorageError> {
    let bytes = if bytes.len() > SCROLLBACK_MAX_BYTES {
        &bytes[bytes.len() - SCROLLBACK_MAX_BYTES..]
    } else {
        bytes
    };

    let write = db.begin_write()?;
    {
        let mut table = write.open_table(SCROLLBACK_TABLE)?;
        table.insert(session_id, bytes)?;
    }
    write.commit()?;
    Ok(())
}

fn read_scrollback(db: &Database, session_id: &str) -> Result<Option<Vec<u8>>, StorageError> {
    let read = db.begin_read()?;
    let table = read.open_table(SCROLLBACK_TABLE)?;
    Ok(table.get(session_id)?.map(|value| value.value().to_vec()))
}

fn delete_scrollback(db: &Database, session_id: &str) -> Result<(), StorageError> {
    let write = db.begin_write()?;
    {
        let mut table = write.open_table(SCROLLBACK_TABLE)?;
        table.remove(session_id)?;
    }
    write.commit()?;
    Ok(())
}

/// Small versioned metadata header; the protobuf payload follows as raw bytes.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct QuotaCacheHeader {
    version: u8,
    fetched_unix_ms: i64,
    failure_count: u32,
    next_allowed_probe_unix_ms: i64,
}

fn encode_quota_entry(entry: &QuotaCacheEntry) -> Result<Vec<u8>, StorageError> {
    let header = serde_json::to_vec(&QuotaCacheHeader {
        version: QUOTA_ENVELOPE_VERSION,
        fetched_unix_ms: entry.fetched_unix_ms,
        failure_count: entry.failure_count,
        next_allowed_probe_unix_ms: entry.next_allowed_probe_unix_ms,
    })?;
    let header_len = u32::try_from(header.len())
        .map_err(|_| StorageError::InvalidData("quota cache header is too large".to_owned()))?;
    let mut encoded =
        Vec::with_capacity(QUOTA_HEADER_LEN_BYTES + header.len() + entry.encoded_snapshot.len());
    encoded.extend_from_slice(&header_len.to_le_bytes());
    encoded.extend_from_slice(&header);
    encoded.extend_from_slice(&entry.encoded_snapshot);
    Ok(encoded)
}

fn decode_quota_entry(bytes: &[u8]) -> Result<QuotaCacheEntry, StorageError> {
    if bytes.len() < QUOTA_HEADER_LEN_BYTES {
        return Err(StorageError::InvalidData(format!(
            "quota cache envelope is {} bytes, expected at least {QUOTA_HEADER_LEN_BYTES}",
            bytes.len()
        )));
    }
    let mut header_len = [0u8; 4];
    header_len.copy_from_slice(&bytes[..QUOTA_HEADER_LEN_BYTES]);
    let header_len = usize::try_from(u32::from_le_bytes(header_len))
        .map_err(|_| StorageError::InvalidData("quota cache header is too large".to_owned()))?;
    let payload_start = QUOTA_HEADER_LEN_BYTES
        .checked_add(header_len)
        .ok_or_else(|| {
            StorageError::InvalidData("quota cache header length overflow".to_owned())
        })?;
    if bytes.len() < payload_start {
        return Err(StorageError::InvalidData(format!(
            "quota cache envelope is {} bytes, header needs {payload_start}",
            bytes.len()
        )));
    }

    let header: QuotaCacheHeader =
        serde_json::from_slice(&bytes[QUOTA_HEADER_LEN_BYTES..payload_start])?;
    if header.version != QUOTA_ENVELOPE_VERSION {
        return Err(StorageError::InvalidData(format!(
            "unsupported quota cache envelope version {}",
            header.version
        )));
    }

    Ok(QuotaCacheEntry {
        encoded_snapshot: bytes[payload_start..].to_vec(),
        fetched_unix_ms: header.fetched_unix_ms,
        failure_count: header.failure_count,
        next_allowed_probe_unix_ms: header.next_allowed_probe_unix_ms,
    })
}

fn get_quota_cache(
    db: &Database,
    profile_id: &str,
) -> Result<Option<QuotaCacheEntry>, StorageError> {
    let read = db.begin_read()?;
    let table = read.open_table(QUOTA_TABLE)?;
    table
        .get(profile_id)?
        .map(|value| decode_quota_entry(value.value()))
        .transpose()
}

fn put_quota_cache(
    db: &Database,
    profile_id: &str,
    entry: &QuotaCacheEntry,
) -> Result<(), StorageError> {
    let encoded = encode_quota_entry(entry)?;
    let write = db.begin_write()?;
    {
        let mut table = write.open_table(QUOTA_TABLE)?;
        table.insert(profile_id, encoded.as_slice())?;
    }
    write.commit()?;
    Ok(())
}

fn delete_quota_cache(db: &Database, profile_id: &str) -> Result<(), StorageError> {
    let write = db.begin_write()?;
    {
        let mut table = write.open_table(QUOTA_TABLE)?;
        table.remove(profile_id)?;
    }
    write.commit()?;
    Ok(())
}

fn encode_capability_envelope(entry: &CachedCapabilityEnvelopeV1) -> Result<Vec<u8>, StorageError> {
    if entry.schema_version != CAPABILITY_ENVELOPE_SCHEMA_VERSION {
        return Err(StorageError::InvalidData(format!(
            "unsupported capability cache envelope schema_version {}",
            entry.schema_version
        )));
    }
    Ok(serde_json::to_vec(entry)?)
}

fn decode_capability_envelope(bytes: &[u8]) -> Result<CachedCapabilityEnvelopeV1, StorageError> {
    let mut envelope: CachedCapabilityEnvelopeV1 = serde_json::from_slice(bytes)?;
    if envelope.schema_version != CAPABILITY_ENVELOPE_SCHEMA_VERSION {
        return Err(StorageError::InvalidData(format!(
            "unsupported capability cache envelope schema_version {}",
            envelope.schema_version
        )));
    }
    envelope.normalize_provider_id();
    Ok(envelope)
}

fn get_capability_cache(
    db: &Database,
    profile_id: &str,
    runtime_kind: RuntimeKind,
    provider_id: &str,
) -> Result<Option<CachedCapabilityEnvelopeV1>, StorageError> {
    let key = capability_cache_key(profile_id, runtime_kind, provider_id);
    let read = db.begin_read()?;
    let table = read.open_table(CAPABILITIES_TABLE)?;
    table
        .get(key.as_str())?
        .map(|value| decode_capability_envelope(value.value()))
        .transpose()
}

fn put_capability_cache(
    db: &Database,
    entry: &CachedCapabilityEnvelopeV1,
) -> Result<(), StorageError> {
    let key = entry.cache_key();
    let encoded = encode_capability_envelope(entry)?;
    let write = db.begin_write()?;
    {
        let mut table = write.open_table(CAPABILITIES_TABLE)?;
        table.insert(key.as_str(), encoded.as_slice())?;
    }
    write.commit()?;
    Ok(())
}

fn delete_capabilities_cache_for_profile(
    db: &Database,
    profile_id: &str,
) -> Result<(), StorageError> {
    let prefix = capability_cache_profile_prefix(profile_id);
    let write = db.begin_write()?;
    {
        let mut table = write.open_table(CAPABILITIES_TABLE)?;
        let keys_to_remove: Vec<String> = {
            let mut matched = Vec::new();
            for item in table.range(prefix.as_str()..)? {
                let (key, _) = item?;
                let key_str = key.value();
                if !key_str.starts_with(&prefix) {
                    break;
                }
                matched.push(key_str.to_owned());
            }
            matched
        };
        for key in keys_to_remove {
            table.remove(key.as_str())?;
        }
    }
    write.commit()?;
    Ok(())
}

fn list_capability_cache(db: &Database) -> Result<Vec<CachedCapabilityEnvelopeV1>, StorageError> {
    let read = db.begin_read()?;
    let table = read.open_table(CAPABILITIES_TABLE)?;
    let mut entries = Vec::new();
    for item in table.iter()? {
        let (_, value) = item?;
        entries.push(decode_capability_envelope(value.value())?);
    }
    Ok(entries)
}

impl EventLog for HotStore {
    type Error = StorageError;

    fn append(
        &self,
        encoded_event: Vec<u8>,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let capacity = self.event_ring_capacity;
        async move { run_blocking(move || append_event(&db, capacity, &encoded_event)).await }
    }

    fn replay_after(
        &self,
        after_seq: u64,
        limit: usize,
    ) -> impl Future<Output = Result<Option<ReplayBatch>, Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        async move { run_blocking(move || replay_after(&db, after_seq, limit)).await }
    }

    fn latest_seq(&self) -> impl Future<Output = Result<u64, Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        async move { run_blocking(move || latest_seq(&db)).await }
    }
}

impl ScrollbackStore for HotStore {
    type Error = StorageError;

    fn write_scrollback(
        &self,
        session_id: &str,
        bytes: &[u8],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let session_id = session_id.to_owned();
        let bytes = bytes.to_vec();
        async move { run_blocking(move || write_scrollback(&db, &session_id, &bytes)).await }
    }

    fn read_scrollback(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let session_id = session_id.to_owned();
        async move { run_blocking(move || read_scrollback(&db, &session_id)).await }
    }

    fn delete_scrollback(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let session_id = session_id.to_owned();
        async move { run_blocking(move || delete_scrollback(&db, &session_id)).await }
    }
}

impl QuotaCacheStore for HotStore {
    type Error = StorageError;

    fn get_quota_cache(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<Option<QuotaCacheEntry>, Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let profile_id = profile_id.to_owned();
        async move { run_blocking(move || get_quota_cache(&db, &profile_id)).await }
    }

    fn put_quota_cache(
        &self,
        profile_id: &str,
        entry: &QuotaCacheEntry,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let profile_id = profile_id.to_owned();
        let entry = entry.clone();
        async move { run_blocking(move || put_quota_cache(&db, &profile_id, &entry)).await }
    }

    fn delete_quota_cache(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let profile_id = profile_id.to_owned();
        async move { run_blocking(move || delete_quota_cache(&db, &profile_id)).await }
    }
}

fn get_account_status_bytes(
    db: &Database,
    profile_id: &str,
) -> Result<Option<Vec<u8>>, StorageError> {
    let read = db.begin_read()?;
    let table = read.open_table(ACCOUNT_STATUS_TABLE)?;
    Ok(table.get(profile_id)?.map(|v| v.value().to_vec()))
}

fn put_account_status_bytes(
    db: &Database,
    profile_id: &str,
    encoded: &[u8],
) -> Result<(), StorageError> {
    let write = db.begin_write()?;
    {
        let mut table = write.open_table(ACCOUNT_STATUS_TABLE)?;
        table.insert(profile_id, encoded)?;
    }
    write.commit()?;
    Ok(())
}

fn delete_account_status(db: &Database, profile_id: &str) -> Result<(), StorageError> {
    let write = db.begin_write()?;
    {
        let mut table = write.open_table(ACCOUNT_STATUS_TABLE)?;
        table.remove(profile_id)?;
    }
    write.commit()?;
    Ok(())
}

fn list_account_status_bytes(db: &Database) -> Result<Vec<(String, Vec<u8>)>, StorageError> {
    let read = db.begin_read()?;
    let table = read.open_table(ACCOUNT_STATUS_TABLE)?;
    let mut out = Vec::new();
    for entry in table.iter()? {
        let (k, v) = entry?;
        out.push((k.value().to_owned(), v.value().to_vec()));
    }
    Ok(out)
}

impl AccountStatusCacheStore for HotStore {
    type Error = StorageError;

    fn get_account_status_bytes(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let profile_id = profile_id.to_owned();
        async move { run_blocking(move || get_account_status_bytes(&db, &profile_id)).await }
    }

    fn put_account_status_bytes(
        &self,
        profile_id: &str,
        encoded_status: &[u8],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let profile_id = profile_id.to_owned();
        let encoded_status = encoded_status.to_vec();
        async move {
            run_blocking(move || put_account_status_bytes(&db, &profile_id, &encoded_status)).await
        }
    }

    fn delete_account_status(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let profile_id = profile_id.to_owned();
        async move { run_blocking(move || delete_account_status(&db, &profile_id)).await }
    }

    fn list_account_status_bytes(
        &self,
    ) -> impl Future<Output = Result<Vec<(String, Vec<u8>)>, Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        async move { run_blocking(move || list_account_status_bytes(&db)).await }
    }
}

impl CapabilityCacheStore for HotStore {
    type Error = StorageError;

    fn get_capability_cache(
        &self,
        profile_id: &str,
        runtime_kind: RuntimeKind,
        provider_id: &str,
    ) -> impl Future<Output = Result<Option<CachedCapabilityEnvelopeV1>, Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let profile_id = profile_id.to_owned();
        let provider_id = provider_id.to_owned();
        async move {
            run_blocking(move || get_capability_cache(&db, &profile_id, runtime_kind, &provider_id))
                .await
        }
    }

    fn put_capability_cache(
        &self,
        entry: &CachedCapabilityEnvelopeV1,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let entry = entry.clone();
        async move { run_blocking(move || put_capability_cache(&db, &entry)).await }
    }

    fn delete_capabilities_cache_for_profile(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        let profile_id = profile_id.to_owned();
        async move {
            run_blocking(move || delete_capabilities_cache_for_profile(&db, &profile_id)).await
        }
    }

    fn list_capability_cache(
        &self,
    ) -> impl Future<Output = Result<Vec<CachedCapabilityEnvelopeV1>, Self::Error>> + Send {
        let db = Arc::clone(&self.db);
        async move { run_blocking(move || list_capability_cache(&db)).await }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn temp_store(capacity: u64) -> (TempDir, HotStore) {
        let dir = TempDir::new().unwrap();
        let store = HotStore::open_with_capacity(&dir.path().join("hot.redb"), capacity).unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn empty_log_replay_semantics() {
        let (_dir, store) = temp_store(8);

        assert_eq!(store.latest_seq().await.unwrap(), 0);
        assert_eq!(store.replay_after(0, 10).await.unwrap(), Some(Vec::new()));
        assert_eq!(store.replay_after(7, 10).await.unwrap(), None);
    }

    #[tokio::test]
    async fn event_ring_prunes_and_replays_with_gap_detection() {
        let (_dir, store) = temp_store(3);

        for value in 1u8..=5 {
            let seq = store.append(vec![value]).await.unwrap();
            assert_eq!(seq, u64::from(value));
        }

        assert_eq!(store.latest_seq().await.unwrap(), 5);

        let oldest = store.replay_after(0, 10).await.unwrap().unwrap();
        assert_eq!(
            oldest.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        assert_eq!(oldest[0].1, vec![3]);

        let exact = store.replay_after(3, 10).await.unwrap().unwrap();
        assert_eq!(
            exact.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
            vec![4, 5]
        );

        let at_retained_boundary = store.replay_after(2, 10).await.unwrap().unwrap();
        assert_eq!(
            at_retained_boundary
                .iter()
                .map(|(seq, _)| *seq)
                .collect::<Vec<_>>(),
            vec![3, 4, 5]
        );

        // Sequence 2 is retained but sequence 3's predecessor (2) is the
        // boundary; cursor 1 misses sequence 2 entirely.
        assert_eq!(store.replay_after(1, 10).await.unwrap(), None);
        assert_eq!(store.replay_after(5, 10).await.unwrap(), Some(Vec::new()));
    }

    #[tokio::test]
    async fn event_replay_respects_limit() {
        let (_dir, store) = temp_store(10);
        for value in 0u8..6 {
            store.append(vec![value]).await.unwrap();
        }

        let batch = store.replay_after(0, 2).await.unwrap().unwrap();
        assert_eq!(
            batch.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
            vec![1, 2]
        );

        let batch = store.replay_after(4, 10).await.unwrap().unwrap();
        assert_eq!(
            batch.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
            vec![5, 6]
        );
    }

    #[tokio::test]
    async fn hot_data_survives_reopen() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("hot.redb");
        let entry = QuotaCacheEntry {
            encoded_snapshot: vec![9, 8, 7],
            fetched_unix_ms: 1_700_000_000_000,
            failure_count: 2,
            next_allowed_probe_unix_ms: 1_700_000_060_000,
        };

        {
            let store = HotStore::open(&path).unwrap();
            store.append(vec![42]).await.unwrap();
            store
                .write_scrollback("session-a", b"scrollback")
                .await
                .unwrap();
            store.put_quota_cache("profile-a", &entry).await.unwrap();
        }

        let reopened = HotStore::open(&path).unwrap();
        assert_eq!(reopened.latest_seq().await.unwrap(), 1);
        assert_eq!(
            reopened.replay_after(0, 10).await.unwrap().unwrap(),
            vec![(1, vec![42])]
        );
        assert_eq!(
            reopened.read_scrollback("session-a").await.unwrap(),
            Some(b"scrollback".to_vec())
        );
        assert_eq!(
            reopened.get_quota_cache("profile-a").await.unwrap(),
            Some(entry)
        );
    }

    #[tokio::test]
    async fn scrollback_is_capped_by_truncating_the_front() {
        let (_dir, store) = temp_store(8);
        let bytes = (0..SCROLLBACK_MAX_BYTES + 1024)
            .map(|index| u8::try_from(index % 251).unwrap())
            .collect::<Vec<_>>();

        store.write_scrollback("session-a", &bytes).await.unwrap();
        let stored = store.read_scrollback("session-a").await.unwrap().unwrap();
        assert_eq!(stored.len(), SCROLLBACK_MAX_BYTES);
        assert_eq!(stored, bytes[bytes.len() - SCROLLBACK_MAX_BYTES..]);

        store.delete_scrollback("session-a").await.unwrap();
        assert_eq!(store.read_scrollback("session-a").await.unwrap(), None);
    }

    #[tokio::test]
    async fn quota_cache_round_trip_and_delete() {
        let (_dir, store) = temp_store(8);
        let entry = QuotaCacheEntry {
            encoded_snapshot: vec![1, 2, 3, 4],
            fetched_unix_ms: 123,
            failure_count: 4,
            next_allowed_probe_unix_ms: 456,
        };

        assert_eq!(store.get_quota_cache("missing").await.unwrap(), None);
        store.put_quota_cache("profile", &entry).await.unwrap();
        assert_eq!(
            store.get_quota_cache("profile").await.unwrap(),
            Some(entry.clone())
        );

        store.put_quota_cache("profile", &entry).await.unwrap();
        store.delete_quota_cache("profile").await.unwrap();
        assert_eq!(store.get_quota_cache("profile").await.unwrap(), None);
    }

    fn sample_envelope(
        provider: soramux_core::proto::AgentProvider,
        profile_id: &str,
        runtime_kind: RuntimeKind,
        fetched_unix_ms: i64,
    ) -> CachedCapabilityEnvelopeV1 {
        let mut env = CachedCapabilityEnvelopeV1::new(provider, profile_id, runtime_kind);
        env.generation = 1;
        env.fetched_unix_ms = fetched_unix_ms;
        env.recompute_catalog_hash();
        env
    }

    #[tokio::test]
    async fn capability_cache_round_trip_reopen_and_delete_for_profile() {
        use soramux_core::proto::{AgentProvider, CapabilitySource, EffortOption, ModelOption};

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("hot.redb");

        let mut primary_host = sample_envelope(
            AgentProvider::AGENT_PROVIDER_CODEX,
            "prof-1",
            RuntimeKind::RUNTIME_KIND_HOST,
            1_700_000_000_000,
        );
        primary_host.models = vec![ModelOption {
            id: "gpt-5.3-codex".to_owned(),
            name: "GPT-5.3 Codex".to_owned(),
            supported_efforts: vec![EffortOption {
                id: "high".to_owned(),
                name: "High".to_owned(),
                ..Default::default()
            }],
            default_effort: "high".to_owned(),
            ..Default::default()
        }];
        primary_host.default_model_id = "gpt-5.3-codex".to_owned();
        primary_host.models_source = CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE;
        primary_host.efforts_source = CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE;
        primary_host.generation = 2;
        primary_host.recompute_catalog_hash();

        let primary_podman = sample_envelope(
            AgentProvider::AGENT_PROVIDER_CODEX,
            "prof-1",
            RuntimeKind::RUNTIME_KIND_PODMAN,
            1_700_000_000_100,
        );
        let sibling_host = sample_envelope(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            "prof-10",
            RuntimeKind::RUNTIME_KIND_HOST,
            1_700_000_000_200,
        );

        {
            let store = HotStore::open(&path).unwrap();
            assert_eq!(
                store
                    .get_capability_cache("prof-1", RuntimeKind::RUNTIME_KIND_HOST, "codex")
                    .await
                    .unwrap(),
                None
            );
            store.put_capability_cache(&primary_host).await.unwrap();
            store.put_capability_cache(&primary_podman).await.unwrap();
            store.put_capability_cache(&sibling_host).await.unwrap();
            assert_eq!(store.list_capability_cache().await.unwrap().len(), 3);
        }

        // Survives reopen, and deleting "prof-1" removes every runtime for "prof-1"
        // without touching "prof-10".
        let reopened = HotStore::open(&path).unwrap();
        assert_eq!(
            reopened
                .get_capability_cache("prof-1", RuntimeKind::RUNTIME_KIND_HOST, "codex")
                .await
                .unwrap(),
            Some(primary_host)
        );
        assert_eq!(
            reopened
                .get_capability_cache("prof-1", RuntimeKind::RUNTIME_KIND_PODMAN, "codex")
                .await
                .unwrap(),
            Some(primary_podman)
        );

        reopened
            .delete_capabilities_cache_for_profile("prof-1")
            .await
            .unwrap();
        assert_eq!(
            reopened
                .get_capability_cache("prof-1", RuntimeKind::RUNTIME_KIND_HOST, "codex")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            reopened
                .get_capability_cache("prof-1", RuntimeKind::RUNTIME_KIND_PODMAN, "codex")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            reopened.list_capability_cache().await.unwrap(),
            vec![sibling_host]
        );
    }

    #[tokio::test]
    async fn capability_cache_reads_legacy_two_part_rows_and_normalizes_provider_id() {
        use soramux_core::proto::AgentProvider;

        let (_dir, store) = temp_store(8);

        // Simulate a pre-ADR-0010 row written under the two-part key without `provider_id`.
        let mut legacy = sample_envelope(
            AgentProvider::AGENT_PROVIDER_CODEX,
            "prof-legacy",
            RuntimeKind::RUNTIME_KIND_HOST,
            1_700_000_000_000,
        );
        legacy.provider_id.clear();
        let mut raw_json: serde_json::Value = serde_json::to_value(&legacy).unwrap();
        raw_json.as_object_mut().unwrap().remove("provider_id");
        let raw_bytes = serde_json::to_vec(&raw_json).unwrap();
        {
            let write = store.db.begin_write().unwrap();
            {
                let mut table = write.open_table(CAPABILITIES_TABLE).unwrap();
                table
                    .insert("prof-legacy:RUNTIME_KIND_HOST", raw_bytes.as_slice())
                    .unwrap();
            }
            write.commit().unwrap();
        }

        // Reading by built-in provider_id or empty provider_id hits the two-part key and
        // normalizes `provider_id` to `"codex"`.
        let fetched = store
            .get_capability_cache("prof-legacy", RuntimeKind::RUNTIME_KIND_HOST, "codex")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fetched.provider_id, "codex");
        assert_eq!(fetched.schema_version, CAPABILITY_ENVELOPE_SCHEMA_VERSION);

        let fetched_empty = store
            .get_capability_cache("prof-legacy", RuntimeKind::RUNTIME_KIND_HOST, "")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fetched_empty.provider_id, "codex");

        let listed = store.list_capability_cache().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].provider_id, "codex");
    }

    #[tokio::test]
    async fn capability_cache_three_part_keys_round_trip_and_prefix_delete() {
        use soramux_core::proto::AgentProvider;

        let (_dir, store) = temp_store(8);

        let mut goose = CachedCapabilityEnvelopeV1::new_for_provider_id(
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            "registry:goose",
            "prof-custom",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        goose.default_model_id = "goose-1".to_owned();
        goose.generation = 1;
        goose.recompute_catalog_hash();

        let mut internal = CachedCapabilityEnvelopeV1::new_for_provider_id(
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            "custom:internal-agent",
            "prof-custom",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        internal.default_model_id = "internal-1".to_owned();
        internal.generation = 2;
        internal.recompute_catalog_hash();

        let sibling = CachedCapabilityEnvelopeV1::new_for_provider_id(
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            "registry:goose",
            "prof-custom-2",
            RuntimeKind::RUNTIME_KIND_HOST,
        );

        store.put_capability_cache(&goose).await.unwrap();
        store.put_capability_cache(&internal).await.unwrap();
        store.put_capability_cache(&sibling).await.unwrap();

        // Both custom/registry agents share "prof-custom" without colliding.
        assert_eq!(
            store
                .get_capability_cache(
                    "prof-custom",
                    RuntimeKind::RUNTIME_KIND_HOST,
                    "registry:goose"
                )
                .await
                .unwrap(),
            Some(goose)
        );
        assert_eq!(
            store
                .get_capability_cache(
                    "prof-custom",
                    RuntimeKind::RUNTIME_KIND_HOST,
                    "custom:internal-agent"
                )
                .await
                .unwrap(),
            Some(internal)
        );
        assert_eq!(
            store
                .get_capability_cache(
                    "prof-custom",
                    RuntimeKind::RUNTIME_KIND_HOST,
                    "custom:other"
                )
                .await
                .unwrap(),
            None
        );

        // Prefix delete removes all three-part keys for "prof-custom" without touching "prof-custom-2".
        store
            .delete_capabilities_cache_for_profile("prof-custom")
            .await
            .unwrap();
        assert_eq!(
            store
                .get_capability_cache(
                    "prof-custom",
                    RuntimeKind::RUNTIME_KIND_HOST,
                    "registry:goose"
                )
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .get_capability_cache(
                    "prof-custom",
                    RuntimeKind::RUNTIME_KIND_HOST,
                    "custom:internal-agent"
                )
                .await
                .unwrap(),
            None
        );
        assert_eq!(store.list_capability_cache().await.unwrap(), vec![sibling]);
    }
}
