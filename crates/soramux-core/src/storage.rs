//! Storage abstractions implemented by `soramux-storage`
//! (docs/architecture/storage-hybrid.md).
//!
//! Pure traits and value types only; concrete SQLite (`sqlx`) and `redb`
//! implementations live in `soramux-storage`.

use std::future::Future;

use crate::agent::{CustomAgentConfig, InstalledAdapterRecord};
use crate::attachment::AttachmentRecord;
use crate::proto::{
    AccountProfile, AcpUpdate, AgentMessage, AgentProvider, AskRequest, AskResolution, ClusterRef,
    DelegatedTask, PeerNode, Project, Session, SessionStatus, TaskReport, UsageSummaryResponse,
    WorkspaceLayoutPreset, WorktreeInfo,
};

/// `(seq, encoded DaemonEvent)` pairs, oldest first.
pub type ReplayBatch = Vec<(u64, Vec<u8>)>;

/// Relational store for daemon-persisted workspace layout presets
/// (docs/architecture/flexible-multi-window-dock.md §2.3).
pub trait WorkspaceLayoutStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Lists presets, optionally filtered by exact `scope` and `client_kind`
    /// (empty filters return all), most recently updated first.
    fn list_workspace_layouts(
        &self,
        scope: &str,
        client_kind: &str,
    ) -> impl Future<Output = Result<Vec<WorkspaceLayoutPreset>, Self::Error>> + Send;

    /// Inserts or updates a preset. When `is_default` is true, clears the flag on sibling rows
    /// sharing `(scope, client_kind)` inside one transaction.
    fn save_workspace_layout(
        &self,
        preset: &WorkspaceLayoutPreset,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Deletes a preset by id. Returns `true` if a row was removed (idempotent otherwise).
    fn delete_workspace_layout(
        &self,
        preset_id: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

/// Append-only, seq-ordered event log backing `WatchEvents(after_seq)` replay (`redb` `events_v1`).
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

    /// Returns the latest assigned sequence number, or `0` if the log is empty.
    fn latest_seq(&self) -> impl Future<Output = Result<u64, Self::Error>> + Send;
}

/// Bounded raw PTY scrollback snapshots (`redb` `pty_scrollback_v1`, 256 KiB cap).
pub trait ScrollbackStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Atomically replaces the scrollback snapshot for `session_id` (truncating from the front
    /// if the bytes exceed the 256 KiB bound).
    fn write_scrollback(
        &self,
        session_id: &str,
        bytes: &[u8],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Reads the latest scrollback snapshot for `session_id`, if any.
    fn read_scrollback(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, Self::Error>> + Send;

    /// Deletes the scrollback snapshot for `session_id`.
    fn delete_scrollback(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Cached quota probe envelope persisted in `redb` (`quota_cache_v1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaCacheEntry {
    /// Protobuf-encoded `QuotaSnapshot`.
    pub encoded_snapshot: Vec<u8>,
    /// Unix timestamp in milliseconds when the snapshot was fetched.
    pub fetched_unix_ms: i64,
    /// Consecutive probe failure count (used for exponential backoff on HTTP 429).
    pub failure_count: u32,
    /// Earliest Unix timestamp in milliseconds when the next probe is allowed.
    pub next_allowed_probe_unix_ms: i64,
}

/// Hot quota cache store (`redb` `quota_cache_v1`).
pub trait QuotaCacheStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Fetches a cached quota entry for `profile_id`.
    fn get_quota_cache(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<Option<QuotaCacheEntry>, Self::Error>> + Send;

    /// Inserts or replaces the cached quota entry for `profile_id`.
    fn put_quota_cache(
        &self,
        profile_id: &str,
        entry: &QuotaCacheEntry,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Removes the cached quota entry for `profile_id`.
    fn delete_quota_cache(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Hot cache store for probed `AccountStatus` snapshots (`redb` `account_status_v1`, ADR 0012).
pub trait AccountStatusCacheStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Fetches the protobuf-encoded `AccountStatus` bytes for `profile_id`.
    fn get_account_status_bytes(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, Self::Error>> + Send;

    /// Inserts or replaces the protobuf-encoded `AccountStatus` bytes for `profile_id`.
    fn put_account_status_bytes(
        &self,
        profile_id: &str,
        encoded_status: &[u8],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Removes the cached `AccountStatus` for `profile_id`.
    fn delete_account_status(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Lists all `(profile_id, encoded_status)` pairs in the cache.
    fn list_account_status_bytes(
        &self,
    ) -> impl Future<Output = Result<Vec<(String, Vec<u8>)>, Self::Error>> + Send;
}

/// Relational record for a registered cluster.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterRecord {
    /// Cluster identity (`"local"` or peer fingerprint/alias).
    pub cluster_ref: ClusterRef,
    /// Daemon version string.
    pub daemon_version: Option<String>,
    /// Creation timestamp (ms).
    pub created_unix_ms: i64,
    /// Last update timestamp (ms).
    pub updated_unix_ms: i64,
}

/// Relational store for cluster metadata and federated peers.
pub trait ClusterStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Inserts or updates a cluster record.
    fn upsert_cluster(
        &self,
        record: &ClusterRecord,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Fetches a cluster record by id.
    fn get_cluster(
        &self,
        cluster_id: &str,
    ) -> impl Future<Output = Result<Option<ClusterRecord>, Self::Error>> + Send;

    /// Inserts or updates a peer node.
    fn upsert_peer(
        &self,
        peer: &PeerNode,
        auth_token: Option<&str>,
        created_unix_ms: i64,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Removes a peer by `cluster_id`. Returns `true` if a row was deleted.
    fn remove_peer(
        &self,
        cluster_id: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// Lists all registered peers.
    fn list_peers(&self) -> impl Future<Output = Result<Vec<PeerNode>, Self::Error>> + Send;

    /// Updates health metrics for an existing peer.
    fn update_peer_health(
        &self,
        cluster_id: &str,
        online: bool,
        rtt_ms: u32,
        last_seen_unix_ms: i64,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Relational store for registered projects.
pub trait ProjectStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Inserts or updates a project.
    fn upsert_project(
        &self,
        project: &Project,
        build_cache_mode: Option<&str>,
        now_unix_ms: i64,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Fetches a project by `project_id`.
    fn get_project(
        &self,
        project_id: &str,
    ) -> impl Future<Output = Result<Option<Project>, Self::Error>> + Send;

    /// Fetches a project by `(cluster_id, repo_root)`.
    fn get_project_by_repo_root(
        &self,
        cluster_id: &str,
        repo_root: &str,
    ) -> impl Future<Output = Result<Option<Project>, Self::Error>> + Send;

    /// Lists all projects for `cluster_id`, most recently used first.
    fn list_projects(
        &self,
        cluster_id: &str,
    ) -> impl Future<Output = Result<Vec<Project>, Self::Error>> + Send;

    /// Records `last_used_unix_ms` on `project_id` (monotonic: never moves backward).
    fn touch_project_last_used(
        &self,
        project_id: &str,
        last_used_unix_ms: i64,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Relational record for a managed git worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeRecord {
    /// UUIDv7 worktree id.
    pub worktree_id: String,
    /// Owning project id.
    pub project_id: String,
    /// Normalized slug under `<repo_root>/.worktree/<slug>`.
    pub slug: String,
    /// Canonical absolute path.
    pub path: String,
    /// Git branch name.
    pub branch: String,
    /// Bound session id, if any.
    pub bound_session_id: Option<String>,
    /// Whether the worktree is locked against pruning.
    pub locked: bool,
    /// Optional lock reason / owner.
    pub lock_reason: Option<String>,
    /// Creation timestamp (ms).
    pub created_unix_ms: i64,
    /// Last analysis timestamp (ms).
    pub last_analyzed_unix_ms: Option<i64>,
    /// Observed disk usage in bytes.
    pub disk_bytes: u64,
    /// Observed dirty state.
    pub is_dirty: bool,
    /// Observed unmerged commit count.
    pub unmerged_commits: u32,
}

impl WorktreeRecord {
    /// Converts this record to the wire [`WorktreeInfo`] message.
    #[must_use]
    pub fn to_proto(&self) -> WorktreeInfo {
        WorktreeInfo {
            path: self.path.clone(),
            branch: self.branch.clone(),
            bound_session_id: self.bound_session_id.clone().unwrap_or_default(),
            disk_bytes: self.disk_bytes,
            is_dirty: self.is_dirty,
            unmerged_commits: self.unmerged_commits,
            slug: self.slug.clone(),
            locked: self.locked,
            lock_reason: self.lock_reason.clone().unwrap_or_default(),
            ..Default::default()
        }
    }
}

/// Relational store for managed git worktrees.
pub trait WorktreeStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Inserts or updates a worktree record.
    fn upsert_worktree(
        &self,
        record: &WorktreeRecord,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Fetches a worktree by `(project_id, slug)`.
    fn get_worktree_by_slug(
        &self,
        project_id: &str,
        slug: &str,
    ) -> impl Future<Output = Result<Option<WorktreeRecord>, Self::Error>> + Send;

    /// Fetches a worktree by canonical `path`.
    fn get_worktree_by_path(
        &self,
        path: &str,
    ) -> impl Future<Output = Result<Option<WorktreeRecord>, Self::Error>> + Send;

    /// Lists all worktrees belonging to `project_id`.
    fn list_worktrees(
        &self,
        project_id: &str,
    ) -> impl Future<Output = Result<Vec<WorktreeRecord>, Self::Error>> + Send;

    /// Deletes a worktree record by `path`. Returns `true` if a row was deleted.
    fn delete_worktree_by_path(
        &self,
        path: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

/// Relational store for isolated agent account profiles.
pub trait AccountStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Inserts or updates an account profile.
    fn upsert_profile(
        &self,
        profile: &AccountProfile,
        updated_unix_ms: i64,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Fetches an account profile by `profile_id`.
    fn get_profile(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<Option<AccountProfile>, Self::Error>> + Send;

    /// Lists account profiles, optionally filtered by `provider`.
    fn list_profiles(
        &self,
        provider_filter: Option<AgentProvider>,
    ) -> impl Future<Output = Result<Vec<AccountProfile>, Self::Error>> + Send;

    /// Deletes an account profile by `profile_id`. Returns `true` if deleted.
    fn delete_profile(
        &self,
        profile_id: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

/// Relational store for uploaded prompt-attachment metadata.
pub trait AttachmentStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Inserts an immutable attachment record.
    fn insert_attachment(
        &self,
        record: &AttachmentRecord,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Fetches an attachment record by id.
    fn get_attachment(
        &self,
        attachment_id: &str,
    ) -> impl Future<Output = Result<Option<AttachmentRecord>, Self::Error>> + Send;

    /// Fetches attachment records by id, preserving input order and omitting missing ids.
    fn get_attachments(
        &self,
        attachment_ids: &[String],
    ) -> impl Future<Output = Result<Vec<AttachmentRecord>, Self::Error>> + Send;
}

/// Relational store for agent sessions.
pub trait SessionStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Inserts or updates a session snapshot.
    fn upsert_session(
        &self,
        session: &Session,
        failure_reason: Option<&str>,
        stopped_unix_ms: Option<i64>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Fetches a session by `session_id`.
    fn get_session(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<Option<Session>, Self::Error>> + Send;

    /// Lists sessions, optionally including terminal (`STOPPED`, `COMPLETED`, `FAILED`) ones and
    /// archived ones.
    fn list_sessions(
        &self,
        include_stopped: bool,
        include_archived: bool,
    ) -> impl Future<Output = Result<Vec<Session>, Self::Error>> + Send;

    /// Replaces a session's title. Fails with `NotFound` for unknown sessions.
    fn rename_session(
        &self,
        session_id: &str,
        title: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Sets or clears the archived flag. Fails with `NotFound` for unknown sessions.
    fn set_session_archived(
        &self,
        session_id: &str,
        archived: bool,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Reads the internal first-turn primer delivery flag. Kept out of
    /// `upsert_session` so ordinary session updates never reset it (ADR 0015 §7.6).
    fn get_primer_delivered(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// Sets the internal first-turn primer delivery flag. Fails with `NotFound`
    /// for unknown sessions.
    fn set_primer_delivered(
        &self,
        session_id: &str,
        delivered: bool,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Hard-deletes a session together with its transcript, asks and task reports. Child sessions
    /// are detached (their parent link is cleared) and worktree bindings are released. Fails with
    /// `NotFound` for unknown sessions.
    fn delete_session(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Updates a session's status and timestamps.
    fn update_session_status(
        &self,
        session_id: &str,
        status: SessionStatus,
        failure_reason: Option<&str>,
        updated_unix_ms: i64,
        stopped_unix_ms: Option<i64>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// Persisted delegated subagent task (`delegated_tasks`, ADR 0011 §6.2).
///
/// The wire [`DelegatedTask`] is stored as-is; `client_request_id` is unique per parent session
/// when non-empty (idempotent `DelegateTask` retries).
pub type DelegatedTaskRecord = DelegatedTask;

/// Relational store for delegated subagent tasks (`delegated_tasks`).
pub trait DelegatedTaskStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Inserts or replaces a delegated task keyed by `task_id`.
    fn upsert_delegated_task(
        &self,
        task: &DelegatedTaskRecord,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Fetches a delegated task by `task_id`.
    fn get_delegated_task(
        &self,
        task_id: &str,
    ) -> impl Future<Output = Result<Option<DelegatedTaskRecord>, Self::Error>> + Send;

    /// Fetches the task a parent created with `client_request_id` (idempotency lookup).
    fn get_delegated_task_by_client_request(
        &self,
        parent_session_id: &str,
        client_request_id: &str,
    ) -> impl Future<Output = Result<Option<DelegatedTaskRecord>, Self::Error>> + Send;

    /// Fetches the task whose child session is `child_session_id`, if any.
    fn get_delegated_task_by_child(
        &self,
        child_session_id: &str,
    ) -> impl Future<Output = Result<Option<DelegatedTaskRecord>, Self::Error>> + Send;

    /// Lists tasks spawned by `parent_session_id`, oldest first. With `include_finished = false`
    /// only non-terminal tasks (`WORKING`, `WAITING_ASK`, `WAITING_FOR_CHILDREN`) are returned.
    fn list_delegated_tasks(
        &self,
        parent_session_id: &str,
        include_finished: bool,
    ) -> impl Future<Output = Result<Vec<DelegatedTaskRecord>, Self::Error>> + Send;

    /// Marks a task's final result as delivered to its parent. Returns `true` if a row changed.
    fn mark_delegated_task_delivered(
        &self,
        task_id: &str,
        updated_unix_ms: i64,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

/// Page of persisted ACP transcript updates.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptPage {
    /// Ordered updates with `index > after_index`.
    pub updates: Vec<AcpUpdate>,
    /// Next cursor index to pass to `GetTranscript`.
    pub next_index: u64,
    /// Whether more items exist beyond this page.
    pub has_more: bool,
}

/// Relational store for verbatim ACP transcript items (`transcript_items`).
pub trait TranscriptStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Persists one ACP transcript update.
    fn append_transcript(
        &self,
        update: &AcpUpdate,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Pages transcript updates with `idx > after_index` (oldest first), capped at `limit`.
    fn list_transcript_after(
        &self,
        session_id: &str,
        after_index: u64,
        limit: u32,
    ) -> impl Future<Output = Result<TranscriptPage, Self::Error>> + Send;
}

/// Relational store for human-in-the-loop asks (questions, ACP permissions, elicitations).
pub trait AskStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Inserts a new pending ask.
    fn insert_ask(
        &self,
        ask: &AskRequest,
        blocking: bool,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Fetches an ask by `ask_id`.
    fn get_ask(
        &self,
        ask_id: &str,
    ) -> impl Future<Output = Result<Option<AskRequest>, Self::Error>> + Send;

    /// Marks an ask resolved and returns the [`AskResolution`].
    fn resolve_ask(
        &self,
        ask_id: &str,
        answer: &str,
        selected_option_id: &str,
        cancelled: bool,
        resolved_by_client: &str,
        resolved_unix_ms: i64,
    ) -> impl Future<Output = Result<Option<AskResolution>, Self::Error>> + Send;

    /// Lists all unresolved asks, oldest first.
    fn list_pending_asks(
        &self,
    ) -> impl Future<Output = Result<Vec<AskRequest>, Self::Error>> + Send;
}

/// Relational store for inter-agent coordination messages.
pub trait MessageStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Persists an agent message.
    fn insert_message(
        &self,
        message: &AgentMessage,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Lists recent messages addressed to or sent by `session_id`, newest last, up to `limit`.
    fn list_messages(
        &self,
        session_id: &str,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<AgentMessage>, Self::Error>> + Send;
}

/// Relational store for task status reports.
pub trait TaskReportStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Persists a task report.
    fn insert_task_report(
        &self,
        report: &TaskReport,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Lists task reports for `session_id`, oldest first.
    fn list_task_reports(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<Vec<TaskReport>, Self::Error>> + Send;
}

/// One token-usage turn row stored in `usage_turns`.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageTurnRecord {
    /// Provider-unique turn id (idempotent upsert key).
    pub usage_turn_id: String,
    /// Agent provider.
    pub provider: AgentProvider,
    /// Account profile id.
    pub profile_id: String,
    /// Model identifier.
    pub model: String,
    /// Uncached input tokens.
    pub input_tokens: u64,
    /// Output tokens.
    pub output_tokens: u64,
    /// Cache read tokens.
    pub cache_read_tokens: u64,
    /// Cache write tokens.
    pub cache_write_tokens: u64,
    /// Estimated API cost in USD.
    pub estimated_api_usd: f64,
    /// Turn timestamp (ms).
    pub timestamp_unix_ms: i64,
    /// Optional origin log path.
    pub source_path: Option<String>,
}

/// Relational store for token/cost usage analytics (`usage_turns`).
pub trait UsageStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Idempotently inserts a usage turn record.
    fn insert_usage_turn(
        &self,
        turn: &UsageTurnRecord,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Aggregates token and cost totals over `[from_unix_ms, to_unix_ms]`, optionally
    /// filtered to a single `profile_id`.
    fn summarize_usage(
        &self,
        from_unix_ms: i64,
        to_unix_ms: i64,
        profile_id: Option<&str>,
    ) -> impl Future<Output = Result<UsageSummaryResponse, Self::Error>> + Send;
}

/// Relational store for RPC-managed agent configuration: SQLite `custom_agents` and
/// `installed_adapters` (ADR 0010 §4.1, §4.2).
///
/// `agents.toml` is read-only to the daemon and layered above this store; implementations must
/// validate every path- or key-forming segment with
/// [`validate_identifier_segment`](crate::agent::validate_identifier_segment) before writing.
pub trait AgentConfigStore: Send + Sync {
    /// Storage error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Lists all custom agents, ordered by slug.
    fn list_custom_agents(
        &self,
    ) -> impl Future<Output = Result<Vec<CustomAgentConfig>, Self::Error>> + Send;

    /// Inserts or updates a custom agent keyed by `slug`, preserving the stored creation time.
    fn upsert_custom_agent(
        &self,
        agent: &CustomAgentConfig,
        now_unix_ms: i64,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Removes a custom agent by `slug`. Returns `true` if a row was deleted.
    fn remove_custom_agent(
        &self,
        slug: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// Lists all installed Tier 3 adapters, ordered by `(agent_id, version, target)`.
    fn list_installed_adapters(
        &self,
    ) -> impl Future<Output = Result<Vec<InstalledAdapterRecord>, Self::Error>> + Send;

    /// Inserts or updates an installed adapter keyed by `(agent_id, version, target)`.
    fn upsert_installed_adapter(
        &self,
        adapter: &InstalledAdapterRecord,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Removes an installed adapter by its `(agent_id, version, target)` key.
    /// Returns `true` if a row was deleted.
    fn remove_installed_adapter(
        &self,
        agent_id: &str,
        version: &str,
        target: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}
