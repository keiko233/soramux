//! SQLite relational store (`sqlx`, WAL, foreign keys ON).
//!
//! Schema and migration rules: docs/architecture/storage-hybrid.md#sqlite-schema.

use std::fmt;
use std::path::Path;

use buffa::Enumeration as _;
use buffa::MessageField;
use soramux_core::agent::{
    AdapterDistributionKind, CustomAgentConfig, InstalledAdapterRecord, ProviderId,
    validate_identifier_segment,
};
use soramux_core::attachment::AttachmentRecord;
use soramux_core::proto::{
    AccountProfile, AcpUpdate, AgentMessage, AgentProvider, AgentTransport, AskKind, AskRequest,
    AskResolution, ClusterRef, DelegatedTask, McpSurface, ModelUsageRow, PeerNode, Project,
    RuntimeKind, RuntimeMode, Session, SessionStatus, TaskIsolation, TaskReport, TaskWorkState,
    ToolIntegrationMode, UsageSummaryResponse, WorkspaceLayoutPreset,
};
use soramux_core::storage::{
    AccountStore, AgentConfigStore, AskStore, AttachmentStore, ClusterRecord, ClusterStore,
    DelegatedTaskStore, MessageStore, ProjectStore, SessionStore, TaskReportStore, TranscriptPage,
    TranscriptStore, UsageStore, UsageTurnRecord, WorkspaceLayoutStore, WorktreeRecord,
    WorktreeStore,
};
use sqlx::ConnectOptions as _;
use sqlx::Connection as _;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::{Row as _, SqlitePool};

use crate::StorageError;

/// Embedded schema migrations, applied on every [`SqliteStore::open`].
static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// SQLite-backed relational store (`soramux.db`).
pub struct SqliteStore {
    pub(crate) pool: SqlitePool,
}

impl fmt::Debug for SqliteStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqliteStore").finish_non_exhaustive()
    }
}

impl SqliteStore {
    /// Opens (or creates) the SQLite database at `path`, enables WAL +
    /// foreign-key enforcement, and applies pending migrations.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the parent directory or database file cannot
    /// be created, migrations fail, `PRAGMA foreign_keys` is not active, or a
    /// connection cannot be established.
    pub async fn open(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            tokio::fs::create_dir_all(parent).await?;
        }

        let options = Self::connect_options(path);

        // Migrations run on a dedicated connection, never on the pool: migration 0004 disables
        // `PRAGMA foreign_keys` and manages its own transaction (ADR 0010 §4.3), so a failure must
        // never hand a connection with enforcement off or an open transaction to the pool.
        let mut migration_conn = options.clone().connect().await?;
        match Self::migrate_and_verify(&mut migration_conn).await {
            Ok(()) => migration_conn.close().await?,
            Err(error) => {
                if let Err(close_error) = migration_conn.close().await {
                    tracing::debug!(
                        error = %close_error,
                        "closing migration connection after a failed migration"
                    );
                }
                return Err(error);
            }
        }

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;

        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&pool)
            .await?;
        if foreign_keys != 1 {
            return Err(StorageError::InvalidData(
                "SQLite foreign_keys pragma is not ON".to_owned(),
            ));
        }

        tracing::debug!(path = %path.display(), "opened sqlite store");
        Ok(Self { pool })
    }

    fn connect_options(path: &Path) -> SqliteConnectOptions {
        SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
    }

    /// Applies pending migrations on `conn` and verifies foreign-key integrity before the
    /// connection is allowed to be replaced by the pool (ADR 0010 §4.3).
    async fn migrate_and_verify(conn: &mut SqliteConnection) -> Result<(), StorageError> {
        MIGRATOR.run(&mut *conn).await?;

        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&mut *conn)
            .await?;
        if foreign_keys != 1 {
            return Err(StorageError::InvalidData(
                "SQLite foreign_keys pragma is not ON after migrations".to_owned(),
            ));
        }

        let violations = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&mut *conn)
            .await?;
        if !violations.is_empty() {
            return Err(StorageError::InvalidData(format!(
                "SQLite foreign_key_check reported {} violation(s) after migrations",
                violations.len()
            )));
        }

        Ok(())
    }

    /// Checkpoints the WAL and closes the pool.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the checkpoint or pool shutdown fails.
    pub async fn close(&self) -> Result<(), StorageError> {
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.pool)
            .await?;
        self.pool.close().await;
        Ok(())
    }
}

type SqliteRow = sqlx::sqlite::SqliteRow;
type EnvMap = buffa::__private::HashMap<String, String>;

fn required_text(row: &SqliteRow, column: &str) -> Result<String, StorageError> {
    Ok(row.try_get::<String, _>(column)?)
}

fn optional_text(row: &SqliteRow, column: &str) -> Result<Option<String>, StorageError> {
    Ok(row.try_get::<Option<String>, _>(column)?)
}

fn required_integer(row: &SqliteRow, column: &str) -> Result<i64, StorageError> {
    Ok(row.try_get::<i64, _>(column)?)
}

fn optional_integer(row: &SqliteRow, column: &str) -> Result<Option<i64>, StorageError> {
    Ok(row.try_get::<Option<i64>, _>(column)?)
}

fn required_bool(row: &SqliteRow, column: &str) -> Result<bool, StorageError> {
    Ok(row.try_get::<i64, _>(column)? != 0)
}

fn optional_bool(row: &SqliteRow, column: &str) -> Result<Option<bool>, StorageError> {
    Ok(optional_integer(row, column)?.map(|value| value != 0))
}

fn nullable(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

fn to_i64(value: u64, field: &str) -> Result<i64, StorageError> {
    i64::try_from(value).map_err(|_| {
        StorageError::InvalidData(format!(
            "{field} value {value} does not fit into SQLite INTEGER"
        ))
    })
}

fn to_u64(value: i64, field: &str) -> Result<u64, StorageError> {
    u64::try_from(value)
        .map_err(|_| StorageError::InvalidData(format!("{field} stored value {value} is negative")))
}

fn to_u32(value: i64, field: &str) -> Result<u32, StorageError> {
    u32::try_from(value).map_err(|_| {
        StorageError::InvalidData(format!(
            "{field} stored value {value} does not fit into u32"
        ))
    })
}

fn invalid_enum(kind: &str, value: &str) -> StorageError {
    StorageError::InvalidData(format!("unknown {kind} `{value}`"))
}

fn parse_provider(value: &str) -> Result<AgentProvider, StorageError> {
    AgentProvider::from_proto_name(value).ok_or_else(|| invalid_enum("AgentProvider", value))
}

fn parse_runtime_kind(value: &str) -> Result<RuntimeKind, StorageError> {
    RuntimeKind::from_proto_name(value).ok_or_else(|| invalid_enum("RuntimeKind", value))
}

fn parse_session_status(value: &str) -> Result<SessionStatus, StorageError> {
    SessionStatus::from_proto_name(value).ok_or_else(|| invalid_enum("SessionStatus", value))
}

fn parse_task_isolation(value: &str) -> Result<TaskIsolation, StorageError> {
    TaskIsolation::from_proto_name(value).ok_or_else(|| invalid_enum("TaskIsolation", value))
}

fn parse_task_work_state(value: &str) -> Result<TaskWorkState, StorageError> {
    TaskWorkState::from_proto_name(value).ok_or_else(|| invalid_enum("TaskWorkState", value))
}

fn runtime_mode_from_row(row: &SqliteRow) -> Result<RuntimeMode, StorageError> {
    let value = required_integer(row, "runtime_mode")?;
    i32::try_from(value)
        .ok()
        .and_then(<RuntimeMode as buffa::Enumeration>::from_i32)
        .ok_or_else(|| invalid_enum("RuntimeMode", &value.to_string()))
}

fn tool_integration_mode_from_row(
    row: &SqliteRow,
    column: &str,
) -> Result<ToolIntegrationMode, StorageError> {
    let value = required_integer(row, column)?;
    i32::try_from(value)
        .ok()
        .and_then(<ToolIntegrationMode as buffa::Enumeration>::from_i32)
        .ok_or_else(|| invalid_enum("ToolIntegrationMode", &value.to_string()))
}

fn mcp_surface_from_row(row: &SqliteRow, column: &str) -> Result<McpSurface, StorageError> {
    let value = required_integer(row, column)?;
    i32::try_from(value)
        .ok()
        .and_then(<McpSurface as buffa::Enumeration>::from_i32)
        .ok_or_else(|| invalid_enum("McpSurface", &value.to_string()))
}

fn delegated_task_from_row(row: &SqliteRow) -> Result<DelegatedTask, StorageError> {
    let artifact_paths: Vec<String> =
        serde_json::from_str(&required_text(row, "artifact_paths_json")?)?;
    Ok(DelegatedTask {
        task_id: required_text(row, "task_id")?,
        cluster_id: required_text(row, "cluster_id")?,
        parent_session_id: required_text(row, "parent_session_id")?,
        child_session_id: required_text(row, "child_session_id")?,
        client_request_id: optional_text(row, "client_request_id")?.unwrap_or_default(),
        role: required_text(row, "role")?,
        title: required_text(row, "title")?,
        isolation: parse_task_isolation(&required_text(row, "isolation")?)?.into(),
        work_state: parse_task_work_state(&required_text(row, "work_state")?)?.into(),
        summary: required_text(row, "summary")?,
        artifact_paths,
        delivered: required_bool(row, "delivered")?,
        created_unix_ms: required_integer(row, "created_unix_ms")?,
        updated_unix_ms: required_integer(row, "updated_unix_ms")?,
        completed_unix_ms: required_integer(row, "completed_unix_ms")?,
        provider_id: required_text(row, "provider_id")?,
        model_id: required_text(row, "model_id")?,
        reasoning_effort: required_text(row, "reasoning_effort")?,
        ..Default::default()
    })
}

fn workspace_layout_from_row(row: &SqliteRow) -> Result<WorkspaceLayoutPreset, StorageError> {
    Ok(WorkspaceLayoutPreset {
        preset_id: required_text(row, "preset_id")?,
        name: required_text(row, "name")?,
        scope: required_text(row, "scope")?,
        client_kind: required_text(row, "client_kind")?,
        schema_version: to_u32(required_integer(row, "schema_version")?, "schema_version")?,
        layout_json: required_text(row, "layout_json")?,
        is_default: required_bool(row, "is_default")?,
        updated_unix_ms: required_integer(row, "updated_unix_ms")?,
        ..Default::default()
    })
}

fn parse_transport(value: &str) -> Result<AgentTransport, StorageError> {
    AgentTransport::from_proto_name(value).ok_or_else(|| invalid_enum("AgentTransport", value))
}

fn parse_ask_kind(value: &str) -> Result<AskKind, StorageError> {
    AskKind::from_proto_name(value).ok_or_else(|| invalid_enum("AskKind", value))
}

fn cluster_from_row(row: &SqliteRow) -> Result<ClusterRecord, StorageError> {
    Ok(ClusterRecord {
        cluster_ref: ClusterRef {
            cluster_id: required_text(row, "cluster_id")?,
            display_name: required_text(row, "display_name")?,
            os: required_text(row, "os")?,
            arch: required_text(row, "arch")?,
            ..Default::default()
        },
        daemon_version: optional_text(row, "daemon_version")?,
        created_unix_ms: required_integer(row, "created_unix_ms")?,
        updated_unix_ms: required_integer(row, "updated_unix_ms")?,
    })
}

fn peer_from_row(row: &SqliteRow) -> Result<PeerNode, StorageError> {
    Ok(PeerNode {
        r#ref: ClusterRef {
            cluster_id: required_text(row, "cluster_id")?,
            display_name: optional_text(row, "alias")?.unwrap_or_default(),
            ..Default::default()
        }
        .into(),
        endpoint_url: required_text(row, "endpoint_url")?,
        ed25519_pubkey: required_text(row, "ed25519_pubkey")?,
        online: required_bool(row, "online")?,
        last_seen_unix_ms: optional_integer(row, "last_seen_unix_ms")?.unwrap_or_default(),
        rtt_ms: optional_integer(row, "rtt_ms")?
            .map(|value| to_u32(value, "peers.rtt_ms"))
            .transpose()?
            .unwrap_or_default(),
        ..Default::default()
    })
}

fn project_from_row(row: &SqliteRow) -> Result<Project, StorageError> {
    Ok(Project {
        project_id: required_text(row, "project_id")?,
        cluster_id: required_text(row, "cluster_id")?,
        name: required_text(row, "name")?,
        repo_root: required_text(row, "repo_root")?,
        default_runtime: parse_runtime_kind(&required_text(row, "default_runtime")?)?.into(),
        share_rust_build_cache: required_bool(row, "share_rust_build_cache")?,
        last_used_unix_ms: required_integer(row, "last_used_unix_ms")?,
        cluster_display_name: optional_text(row, "cluster_display_name")?.unwrap_or_default(),
        ..Default::default()
    })
}

fn slug_from_path(path: &str) -> Result<String, StorageError> {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            StorageError::InvalidData(format!("worktree path `{path}` has no final component"))
        })
}

fn worktree_from_row(row: &SqliteRow) -> Result<WorktreeRecord, StorageError> {
    let path = required_text(row, "path")?;
    Ok(WorktreeRecord {
        worktree_id: required_text(row, "worktree_id")?,
        project_id: required_text(row, "project_id")?,
        slug: slug_from_path(&path)?,
        path,
        branch: required_text(row, "branch")?,
        bound_session_id: optional_text(row, "bound_session_id")?,
        locked: required_bool(row, "locked")?,
        lock_reason: optional_text(row, "lock_owner")?,
        created_unix_ms: required_integer(row, "created_unix_ms")?,
        last_analyzed_unix_ms: optional_integer(row, "last_analyzed_unix_ms")?,
        disk_bytes: optional_integer(row, "disk_bytes")?
            .map(|value| to_u64(value, "worktrees.disk_bytes"))
            .transpose()?
            .unwrap_or_default(),
        is_dirty: optional_bool(row, "is_dirty")?.unwrap_or_default(),
        unmerged_commits: optional_integer(row, "unmerged_commits")?
            .map(|value| to_u32(value, "worktrees.unmerged_commits"))
            .transpose()?
            .unwrap_or_default(),
    })
}

fn profile_from_row(row: &SqliteRow) -> Result<AccountProfile, StorageError> {
    let extra_env_json = required_text(row, "extra_env_json")?;
    let extra_env: EnvMap = serde_json::from_str(&extra_env_json)?;
    let launch_args_json =
        optional_text(row, "launch_args_json")?.unwrap_or_else(|| "[]".to_owned());
    let launch_args: Vec<String> = serde_json::from_str(&launch_args_json)?;
    let provider = parse_provider(&required_text(row, "provider")?)?;
    let mut provider_id = optional_text(row, "provider_id")?.unwrap_or_default();
    if provider_id.is_empty()
        && let Some(builtin) = soramux_core::agent::builtin_provider_id(provider)
    {
        builtin.clone_into(&mut provider_id);
    }
    Ok(AccountProfile {
        profile_id: required_text(row, "profile_id")?,
        cluster_id: required_text(row, "cluster_id")?,
        name: required_text(row, "name")?,
        provider: provider.into(),
        isolated_config_dir: required_text(row, "isolated_config_dir")?,
        extra_env,
        auth_ready: required_bool(row, "auth_ready")?,
        created_unix_ms: required_integer(row, "created_unix_ms")?,
        short_badge: optional_text(row, "short_badge")?.unwrap_or_default(),
        provider_id,
        enabled: optional_bool(row, "enabled")?.unwrap_or(true),
        usage_access_enabled: optional_bool(row, "usage_access_enabled")?.unwrap_or(true),
        executable_path: optional_text(row, "executable_path")?.unwrap_or_default(),
        provider_home_dir: optional_text(row, "provider_home_dir")?.unwrap_or_default(),
        launch_args,
        tool_integration_mode: tool_integration_mode_from_row(row, "tool_integration_mode")?.into(),
        mcp_surface: mcp_surface_from_row(row, "mcp_surface")?.into(),
        ..Default::default()
    })
}

fn attachment_from_row(row: &SqliteRow) -> Result<AttachmentRecord, StorageError> {
    Ok(AttachmentRecord {
        attachment_id: required_text(row, "attachment_id")?,
        name: required_text(row, "name")?,
        mime_type: required_text(row, "mime_type")?,
        size_bytes: to_u64(
            required_integer(row, "size_bytes")?,
            "attachments.size_bytes",
        )?,
        sha256: required_text(row, "sha256")?,
        storage_rel_path: required_text(row, "storage_rel_path")?,
        is_image: required_bool(row, "is_image")?,
        created_unix_ms: required_integer(row, "created_unix_ms")?,
    })
}

fn session_from_row(row: &SqliteRow) -> Result<Session, StorageError> {
    Ok(Session {
        session_id: required_text(row, "session_id")?,
        cluster_id: required_text(row, "cluster_id")?,
        title: required_text(row, "title")?,
        provider: parse_provider(&required_text(row, "provider")?)?.into(),
        provider_id: optional_text(row, "provider_id")?.unwrap_or_default(),
        // SQL NULL (standalone Terminal sessions) maps to the empty wire string.
        profile_id: optional_text(row, "profile_id")?.unwrap_or_default(),
        runtime_kind: parse_runtime_kind(&required_text(row, "runtime_kind")?)?.into(),
        container_id: optional_text(row, "container_id")?.unwrap_or_default(),
        project_id: optional_text(row, "project_id")?.unwrap_or_default(),
        working_dir: required_text(row, "working_dir")?,
        git_branch: optional_text(row, "git_branch")?.unwrap_or_default(),
        is_worktree: required_bool(row, "is_worktree")?,
        status: parse_session_status(&required_text(row, "status")?)?.into(),
        parent_session_id: optional_text(row, "parent_session_id")?.unwrap_or_default(),
        created_unix_ms: required_integer(row, "created_unix_ms")?,
        updated_unix_ms: required_integer(row, "updated_unix_ms")?,
        transport: parse_transport(&required_text(row, "transport")?)?.into(),
        acp_session_id: optional_text(row, "acp_session_id")?.unwrap_or_default(),
        current_mode_id: optional_text(row, "current_mode_id")?.unwrap_or_default(),
        acp_init_json: optional_text(row, "acp_init_json")?.unwrap_or_default(),
        model_id: optional_text(row, "model_id")?.unwrap_or_default(),
        reasoning_effort: optional_text(row, "reasoning_effort")?.unwrap_or_default(),
        runtime_mode: runtime_mode_from_row(row)?.into(),
        archived: required_bool(row, "archived")?,
        tool_integration_mode: tool_integration_mode_from_row(row, "tool_integration_mode")?.into(),
        effective_tool_integration_mode: tool_integration_mode_from_row(
            row,
            "effective_tool_integration_mode",
        )?
        .into(),
        integration_warnings: serde_json::from_str(&required_text(
            row,
            "integration_warnings_json",
        )?)?,
        ..Default::default()
    })
}

fn transcript_from_row(row: &SqliteRow) -> Result<AcpUpdate, StorageError> {
    Ok(AcpUpdate {
        session_id: required_text(row, "session_id")?,
        index: to_u64(required_integer(row, "idx")?, "transcript_items.idx")?,
        kind: required_text(row, "kind")?,
        update_json: required_text(row, "update_json")?,
        acp_protocol_version: to_u32(
            required_integer(row, "acp_protocol_version")?,
            "transcript_items.acp_protocol_version",
        )?,
        unix_ms: required_integer(row, "unix_ms")?,
        ..Default::default()
    })
}

fn ask_from_row(row: &SqliteRow) -> Result<AskRequest, StorageError> {
    let suggested_options: Vec<String> =
        serde_json::from_str(&required_text(row, "suggested_options_json")?)?;
    let options = serde_json::from_str(&required_text(row, "options_json")?)?;
    let resolved = required_bool(row, "resolved")?;
    let resolution = if resolved {
        MessageField::some(AskResolution {
            ask_id: required_text(row, "ask_id")?,
            answer: optional_text(row, "answer")?.unwrap_or_default(),
            resolved_unix_ms: optional_integer(row, "resolved_unix_ms")?.unwrap_or_default(),
            selected_option_id: optional_text(row, "selected_option_id")?.unwrap_or_default(),
            cancelled: required_bool(row, "cancelled")?,
            ..Default::default()
        })
    } else {
        MessageField::none()
    };
    Ok(AskRequest {
        ask_id: required_text(row, "ask_id")?,
        cluster_id: required_text(row, "cluster_id")?,
        session_id: required_text(row, "session_id")?,
        question: required_text(row, "question")?,
        suggested_options,
        created_unix_ms: required_integer(row, "created_unix_ms")?,
        resolved,
        kind: parse_ask_kind(&required_text(row, "kind")?)?.into(),
        options,
        acp_tool_call_json: optional_text(row, "acp_tool_call_json")?.unwrap_or_default(),
        acp_schema_json: optional_text(row, "acp_schema_json")?.unwrap_or_default(),
        resolution,
        ..Default::default()
    })
}

fn message_from_row(row: &SqliteRow) -> Result<AgentMessage, StorageError> {
    let artifact_paths: Vec<String> =
        serde_json::from_str(&required_text(row, "artifact_paths_json")?)?;
    Ok(AgentMessage {
        message_id: required_text(row, "message_id")?,
        from_cluster_id: required_text(row, "from_cluster_id")?,
        from_session_id: required_text(row, "from_session_id")?,
        to_cluster_id: required_text(row, "to_cluster_id")?,
        to_session_id: required_text(row, "to_session_id")?,
        body: required_text(row, "body")?,
        artifact_paths,
        unix_ms: required_integer(row, "created_unix_ms")?,
        ..Default::default()
    })
}

fn task_report_from_row(row: &SqliteRow) -> Result<TaskReport, StorageError> {
    let artifact_paths: Vec<String> =
        serde_json::from_str(&required_text(row, "artifact_paths_json")?)?;
    Ok(TaskReport {
        report_id: required_text(row, "report_id")?,
        cluster_id: required_text(row, "cluster_id")?,
        session_id: required_text(row, "session_id")?,
        state: required_text(row, "state")?,
        summary: required_text(row, "summary")?,
        artifact_paths,
        unix_ms: required_integer(row, "created_unix_ms")?,
        ..Default::default()
    })
}

impl ClusterStore for SqliteStore {
    type Error = StorageError;

    async fn upsert_cluster(&self, record: &ClusterRecord) -> Result<(), Self::Error> {
        sqlx::query(
            "INSERT INTO clusters (
                cluster_id, display_name, os, arch, daemon_version,
                created_unix_ms, updated_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (cluster_id) DO UPDATE SET
                display_name = excluded.display_name,
                os = excluded.os,
                arch = excluded.arch,
                daemon_version = excluded.daemon_version,
                updated_unix_ms = excluded.updated_unix_ms",
        )
        .bind(&record.cluster_ref.cluster_id)
        .bind(&record.cluster_ref.display_name)
        .bind(&record.cluster_ref.os)
        .bind(&record.cluster_ref.arch)
        .bind(record.daemon_version.as_deref())
        .bind(record.created_unix_ms)
        .bind(record.updated_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_cluster(&self, cluster_id: &str) -> Result<Option<ClusterRecord>, Self::Error> {
        let row = sqlx::query("SELECT * FROM clusters WHERE cluster_id = ?")
            .bind(cluster_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(cluster_from_row).transpose()
    }

    async fn upsert_peer(
        &self,
        peer: &PeerNode,
        auth_token: Option<&str>,
        created_unix_ms: i64,
    ) -> Result<(), Self::Error> {
        sqlx::query(
            "INSERT INTO peers (
                cluster_id, endpoint_url, ed25519_pubkey, alias, online,
                last_seen_unix_ms, rtt_ms, auth_token, created_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (cluster_id) DO UPDATE SET
                endpoint_url = excluded.endpoint_url,
                ed25519_pubkey = excluded.ed25519_pubkey,
                alias = excluded.alias,
                online = excluded.online,
                last_seen_unix_ms = excluded.last_seen_unix_ms,
                rtt_ms = excluded.rtt_ms,
                auth_token = excluded.auth_token",
        )
        .bind(&peer.r#ref.cluster_id)
        .bind(&peer.endpoint_url)
        .bind(&peer.ed25519_pubkey)
        .bind(nullable(&peer.r#ref.display_name))
        .bind(peer.online)
        .bind((peer.last_seen_unix_ms != 0).then_some(peer.last_seen_unix_ms))
        .bind(i64::from(peer.rtt_ms))
        .bind(auth_token)
        .bind(created_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn remove_peer(&self, cluster_id: &str) -> Result<bool, Self::Error> {
        let result = sqlx::query("DELETE FROM peers WHERE cluster_id = ?")
            .bind(cluster_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn list_peers(&self) -> Result<Vec<PeerNode>, Self::Error> {
        let rows = sqlx::query("SELECT * FROM peers ORDER BY created_unix_ms, cluster_id")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(peer_from_row).collect()
    }

    async fn update_peer_health(
        &self,
        cluster_id: &str,
        online: bool,
        rtt_ms: u32,
        last_seen_unix_ms: i64,
    ) -> Result<(), Self::Error> {
        let result = sqlx::query(
            "UPDATE peers SET online = ?, rtt_ms = ?, last_seen_unix_ms = ?
             WHERE cluster_id = ?",
        )
        .bind(online)
        .bind(i64::from(rtt_ms))
        .bind(last_seen_unix_ms)
        .bind(cluster_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound {
                entity: "peer",
                id: cluster_id.to_owned(),
            });
        }
        Ok(())
    }
}

impl ProjectStore for SqliteStore {
    type Error = StorageError;

    async fn upsert_project(
        &self,
        project: &Project,
        build_cache_mode: Option<&str>,
        now_unix_ms: i64,
    ) -> Result<(), Self::Error> {
        let last_used = if project.last_used_unix_ms > 0 {
            project.last_used_unix_ms
        } else {
            now_unix_ms
        };
        sqlx::query(
            "INSERT INTO projects (
                project_id, cluster_id, name, repo_root, default_runtime,
                share_rust_build_cache, build_cache_mode, created_unix_ms, updated_unix_ms,
                last_used_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (project_id) DO UPDATE SET
                cluster_id = excluded.cluster_id,
                name = excluded.name,
                repo_root = excluded.repo_root,
                default_runtime = excluded.default_runtime,
                share_rust_build_cache = excluded.share_rust_build_cache,
                build_cache_mode = excluded.build_cache_mode,
                updated_unix_ms = excluded.updated_unix_ms,
                last_used_unix_ms = MAX(projects.last_used_unix_ms, excluded.last_used_unix_ms)",
        )
        .bind(&project.project_id)
        .bind(&project.cluster_id)
        .bind(&project.name)
        .bind(&project.repo_root)
        .bind(project.default_runtime.to_string())
        .bind(project.share_rust_build_cache)
        .bind(build_cache_mode)
        .bind(now_unix_ms)
        .bind(now_unix_ms)
        .bind(last_used)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_project(&self, project_id: &str) -> Result<Option<Project>, Self::Error> {
        let row = sqlx::query(
            "SELECT p.*, c.display_name AS cluster_display_name
             FROM projects p
             LEFT JOIN clusters c ON c.cluster_id = p.cluster_id
             WHERE p.project_id = ?",
        )
        .bind(project_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(project_from_row).transpose()
    }

    async fn get_project_by_repo_root(
        &self,
        cluster_id: &str,
        repo_root: &str,
    ) -> Result<Option<Project>, Self::Error> {
        let row = sqlx::query(
            "SELECT p.*, c.display_name AS cluster_display_name
             FROM projects p
             LEFT JOIN clusters c ON c.cluster_id = p.cluster_id
             WHERE p.cluster_id = ? AND p.repo_root = ?",
        )
        .bind(cluster_id)
        .bind(repo_root)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(project_from_row).transpose()
    }

    async fn list_projects(&self, cluster_id: &str) -> Result<Vec<Project>, Self::Error> {
        let rows = sqlx::query(
            "SELECT p.*, c.display_name AS cluster_display_name
             FROM projects p
             LEFT JOIN clusters c ON c.cluster_id = p.cluster_id
             WHERE p.cluster_id = ?
             ORDER BY p.last_used_unix_ms DESC, p.name ASC, p.project_id ASC",
        )
        .bind(cluster_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(project_from_row).collect()
    }

    async fn touch_project_last_used(
        &self,
        project_id: &str,
        last_used_unix_ms: i64,
    ) -> Result<(), Self::Error> {
        sqlx::query(
            "UPDATE projects
             SET last_used_unix_ms = MAX(last_used_unix_ms, ?),
                 updated_unix_ms = MAX(updated_unix_ms, ?)
             WHERE project_id = ?",
        )
        .bind(last_used_unix_ms)
        .bind(last_used_unix_ms)
        .bind(project_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

impl WorktreeStore for SqliteStore {
    type Error = StorageError;

    async fn upsert_worktree(&self, record: &WorktreeRecord) -> Result<(), Self::Error> {
        sqlx::query(
            "INSERT INTO worktrees (
                worktree_id, project_id, path, branch, bound_session_id, locked,
                lock_owner, created_unix_ms, last_analyzed_unix_ms, disk_bytes,
                is_dirty, unmerged_commits
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (worktree_id) DO UPDATE SET
                project_id = excluded.project_id,
                path = excluded.path,
                branch = excluded.branch,
                bound_session_id = excluded.bound_session_id,
                locked = excluded.locked,
                lock_owner = excluded.lock_owner,
                last_analyzed_unix_ms = excluded.last_analyzed_unix_ms,
                disk_bytes = excluded.disk_bytes,
                is_dirty = excluded.is_dirty,
                unmerged_commits = excluded.unmerged_commits",
        )
        .bind(&record.worktree_id)
        .bind(&record.project_id)
        .bind(&record.path)
        .bind(&record.branch)
        .bind(record.bound_session_id.as_deref())
        .bind(record.locked)
        .bind(record.lock_reason.as_deref())
        .bind(record.created_unix_ms)
        .bind(record.last_analyzed_unix_ms)
        .bind(to_i64(record.disk_bytes, "worktrees.disk_bytes")?)
        .bind(record.is_dirty)
        .bind(i64::from(record.unmerged_commits))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_worktree_by_slug(
        &self,
        project_id: &str,
        slug: &str,
    ) -> Result<Option<WorktreeRecord>, Self::Error> {
        let rows = sqlx::query("SELECT * FROM worktrees WHERE project_id = ? ORDER BY path")
            .bind(project_id)
            .fetch_all(&self.pool)
            .await?;
        for row in &rows {
            let record = worktree_from_row(row)?;
            if record.slug == slug {
                return Ok(Some(record));
            }
        }
        Ok(None)
    }

    async fn get_worktree_by_path(
        &self,
        path: &str,
    ) -> Result<Option<WorktreeRecord>, Self::Error> {
        let row = sqlx::query("SELECT * FROM worktrees WHERE path = ?")
            .bind(path)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(worktree_from_row).transpose()
    }

    async fn list_worktrees(&self, project_id: &str) -> Result<Vec<WorktreeRecord>, Self::Error> {
        let rows = sqlx::query("SELECT * FROM worktrees WHERE project_id = ? ORDER BY path")
            .bind(project_id)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(worktree_from_row).collect()
    }

    async fn delete_worktree_by_path(&self, path: &str) -> Result<bool, Self::Error> {
        let result = sqlx::query("DELETE FROM worktrees WHERE path = ?")
            .bind(path)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}

impl WorkspaceLayoutStore for SqliteStore {
    type Error = StorageError;

    async fn list_workspace_layouts(
        &self,
        scope: &str,
        client_kind: &str,
    ) -> Result<Vec<WorkspaceLayoutPreset>, Self::Error> {
        let rows = sqlx::query(
            "SELECT * FROM workspace_layouts
             WHERE (?1 = '' OR scope = ?1)
               AND (?2 = '' OR client_kind = ?2)
             ORDER BY updated_unix_ms DESC, preset_id ASC",
        )
        .bind(scope)
        .bind(client_kind)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(workspace_layout_from_row).collect()
    }

    async fn save_workspace_layout(
        &self,
        preset: &WorkspaceLayoutPreset,
    ) -> Result<(), Self::Error> {
        let mut tx = self.pool.begin().await?;
        if preset.is_default {
            sqlx::query(
                "UPDATE workspace_layouts SET is_default = 0
                 WHERE scope = ? AND client_kind = ? AND preset_id != ?",
            )
            .bind(&preset.scope)
            .bind(&preset.client_kind)
            .bind(&preset.preset_id)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "INSERT INTO workspace_layouts (
                preset_id, name, scope, client_kind, schema_version, layout_json,
                is_default, updated_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (preset_id) DO UPDATE SET
                name = excluded.name,
                scope = excluded.scope,
                client_kind = excluded.client_kind,
                schema_version = excluded.schema_version,
                layout_json = excluded.layout_json,
                is_default = excluded.is_default,
                updated_unix_ms = excluded.updated_unix_ms",
        )
        .bind(&preset.preset_id)
        .bind(&preset.name)
        .bind(&preset.scope)
        .bind(&preset.client_kind)
        .bind(i64::from(preset.schema_version))
        .bind(&preset.layout_json)
        .bind(preset.is_default)
        .bind(preset.updated_unix_ms)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn delete_workspace_layout(&self, preset_id: &str) -> Result<bool, Self::Error> {
        let result = sqlx::query("DELETE FROM workspace_layouts WHERE preset_id = ?")
            .bind(preset_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}

impl AccountStore for SqliteStore {
    type Error = StorageError;

    async fn upsert_profile(
        &self,
        profile: &AccountProfile,
        updated_unix_ms: i64,
    ) -> Result<(), Self::Error> {
        let extra_env_json = serde_json::to_string(&profile.extra_env)?;
        let launch_args_json = serde_json::to_string(&profile.launch_args)?;
        let provider_id = soramux_core::runtime::resolve_profile_provider_id(profile);
        sqlx::query(
            "INSERT INTO account_profiles (
                profile_id, cluster_id, name, provider, isolated_config_dir,
                extra_env_json, auth_ready, created_unix_ms, updated_unix_ms,
                short_badge, provider_id, enabled, usage_access_enabled,
                executable_path, provider_home_dir, launch_args_json,
                tool_integration_mode, mcp_surface
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (profile_id) DO UPDATE SET
                cluster_id = excluded.cluster_id,
                name = excluded.name,
                provider = excluded.provider,
                isolated_config_dir = excluded.isolated_config_dir,
                extra_env_json = excluded.extra_env_json,
                auth_ready = excluded.auth_ready,
                updated_unix_ms = excluded.updated_unix_ms,
                short_badge = excluded.short_badge,
                provider_id = excluded.provider_id,
                enabled = excluded.enabled,
                usage_access_enabled = excluded.usage_access_enabled,
                executable_path = excluded.executable_path,
                provider_home_dir = excluded.provider_home_dir,
                launch_args_json = excluded.launch_args_json,
                tool_integration_mode = excluded.tool_integration_mode,
                mcp_surface = excluded.mcp_surface",
        )
        .bind(&profile.profile_id)
        .bind(&profile.cluster_id)
        .bind(&profile.name)
        .bind(profile.provider.to_string())
        .bind(&profile.isolated_config_dir)
        .bind(extra_env_json)
        .bind(profile.auth_ready)
        .bind(profile.created_unix_ms)
        .bind(updated_unix_ms)
        .bind(&profile.short_badge)
        .bind(&provider_id)
        .bind(profile.enabled)
        .bind(profile.usage_access_enabled)
        .bind(&profile.executable_path)
        .bind(&profile.provider_home_dir)
        .bind(launch_args_json)
        .bind(profile.tool_integration_mode.to_i32())
        .bind(profile.mcp_surface.to_i32())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_profile(&self, profile_id: &str) -> Result<Option<AccountProfile>, Self::Error> {
        let row = sqlx::query("SELECT * FROM account_profiles WHERE profile_id = ?")
            .bind(profile_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(profile_from_row).transpose()
    }

    async fn list_profiles(
        &self,
        provider_filter: Option<AgentProvider>,
    ) -> Result<Vec<AccountProfile>, Self::Error> {
        let rows = if let Some(provider) = provider_filter {
            sqlx::query("SELECT * FROM account_profiles WHERE provider = ? ORDER BY name")
                .bind(provider.proto_name())
                .fetch_all(&self.pool)
                .await?
        } else {
            sqlx::query("SELECT * FROM account_profiles ORDER BY name")
                .fetch_all(&self.pool)
                .await?
        };
        rows.iter().map(profile_from_row).collect()
    }

    async fn delete_profile(&self, profile_id: &str) -> Result<bool, Self::Error> {
        // Historical sessions keep their transcript but lose the profile reference
        // (`sessions.profile_id` is nullable and foreign-keyed to `account_profiles`).
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE sessions SET profile_id = NULL WHERE profile_id = ?")
            .bind(profile_id)
            .execute(&mut *tx)
            .await?;
        let result = sqlx::query("DELETE FROM account_profiles WHERE profile_id = ?")
            .bind(profile_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() > 0)
    }
}

impl AttachmentStore for SqliteStore {
    type Error = StorageError;

    async fn insert_attachment(&self, record: &AttachmentRecord) -> Result<(), Self::Error> {
        sqlx::query(
            "INSERT INTO attachments (
                attachment_id, name, mime_type, size_bytes, sha256, storage_rel_path,
                is_image, created_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&record.attachment_id)
        .bind(&record.name)
        .bind(&record.mime_type)
        .bind(to_i64(record.size_bytes, "attachments.size_bytes")?)
        .bind(&record.sha256)
        .bind(&record.storage_rel_path)
        .bind(record.is_image)
        .bind(record.created_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_attachment(
        &self,
        attachment_id: &str,
    ) -> Result<Option<AttachmentRecord>, Self::Error> {
        let row = sqlx::query("SELECT * FROM attachments WHERE attachment_id = ?")
            .bind(attachment_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(attachment_from_row).transpose()
    }

    async fn get_attachments(
        &self,
        attachment_ids: &[String],
    ) -> Result<Vec<AttachmentRecord>, Self::Error> {
        if attachment_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut records = Vec::with_capacity(attachment_ids.len());
        for attachment_id in attachment_ids {
            if let Some(record) = self.get_attachment(attachment_id).await? {
                records.push(record);
            }
        }
        Ok(records)
    }
}

impl SessionStore for SqliteStore {
    type Error = StorageError;

    async fn upsert_session(
        &self,
        session: &Session,
        failure_reason: Option<&str>,
        stopped_unix_ms: Option<i64>,
    ) -> Result<(), Self::Error> {
        sqlx::query(
            "INSERT INTO sessions (
                session_id, cluster_id, title, provider, provider_id, profile_id,
                runtime_kind, container_id, project_id, working_dir, git_branch,
                is_worktree, status, parent_session_id, failure_reason, transport,
                acp_session_id, current_mode_id, acp_init_json, model_id,
                reasoning_effort, created_unix_ms, updated_unix_ms, stopped_unix_ms,
                runtime_mode, tool_integration_mode, effective_tool_integration_mode,
                integration_warnings_json
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (session_id) DO UPDATE SET
                cluster_id = excluded.cluster_id,
                title = excluded.title,
                provider = excluded.provider,
                provider_id = excluded.provider_id,
                profile_id = excluded.profile_id,
                runtime_kind = excluded.runtime_kind,
                container_id = excluded.container_id,
                project_id = excluded.project_id,
                working_dir = excluded.working_dir,
                git_branch = excluded.git_branch,
                is_worktree = excluded.is_worktree,
                status = excluded.status,
                parent_session_id = excluded.parent_session_id,
                failure_reason = excluded.failure_reason,
                transport = excluded.transport,
                acp_session_id = excluded.acp_session_id,
                current_mode_id = excluded.current_mode_id,
                acp_init_json = excluded.acp_init_json,
                model_id = excluded.model_id,
                reasoning_effort = excluded.reasoning_effort,
                updated_unix_ms = excluded.updated_unix_ms,
                stopped_unix_ms = excluded.stopped_unix_ms,
                runtime_mode = excluded.runtime_mode,
                tool_integration_mode = excluded.tool_integration_mode,
                effective_tool_integration_mode = excluded.effective_tool_integration_mode,
                integration_warnings_json = excluded.integration_warnings_json",
        )
        .bind(&session.session_id)
        .bind(&session.cluster_id)
        .bind(&session.title)
        .bind(session.provider.to_string())
        .bind(&session.provider_id)
        // Empty `profile_id` means "no profile" (standalone Terminal sessions) and is stored NULL.
        .bind(nullable(&session.profile_id))
        .bind(session.runtime_kind.to_string())
        .bind(nullable(&session.container_id))
        .bind(nullable(&session.project_id))
        .bind(&session.working_dir)
        .bind(nullable(&session.git_branch))
        .bind(session.is_worktree)
        .bind(session.status.to_string())
        .bind(nullable(&session.parent_session_id))
        .bind(failure_reason)
        .bind(session.transport.to_string())
        .bind(nullable(&session.acp_session_id))
        .bind(nullable(&session.current_mode_id))
        .bind(nullable(&session.acp_init_json))
        .bind(nullable(&session.model_id))
        .bind(nullable(&session.reasoning_effort))
        .bind(session.created_unix_ms)
        .bind(session.updated_unix_ms)
        .bind(stopped_unix_ms)
        .bind(session.runtime_mode.to_i32())
        .bind(session.tool_integration_mode.to_i32())
        .bind(session.effective_tool_integration_mode.to_i32())
        .bind(serde_json::to_string(&session.integration_warnings)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_session(&self, session_id: &str) -> Result<Option<Session>, Self::Error> {
        let row = sqlx::query("SELECT * FROM sessions WHERE session_id = ?")
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(session_from_row).transpose()
    }

    async fn list_sessions(
        &self,
        include_stopped: bool,
        include_archived: bool,
    ) -> Result<Vec<Session>, Self::Error> {
        // Static SQL per filter combination; the `archived` / `status` predicates are literal.
        let rows = match (include_stopped, include_archived) {
            (true, true) => {
                sqlx::query("SELECT * FROM sessions ORDER BY updated_unix_ms DESC, session_id DESC")
                    .fetch_all(&self.pool)
                    .await?
            }
            (true, false) => {
                sqlx::query(
                    "SELECT * FROM sessions WHERE archived = 0
                     ORDER BY updated_unix_ms DESC, session_id DESC",
                )
                .fetch_all(&self.pool)
                .await?
            }
            (false, true) => {
                sqlx::query(
                    "SELECT * FROM sessions
                     WHERE status NOT IN (
                        'SESSION_STATUS_COMPLETED', 'SESSION_STATUS_FAILED', 'SESSION_STATUS_STOPPED'
                     )
                     ORDER BY updated_unix_ms DESC, session_id DESC",
                )
                .fetch_all(&self.pool)
                .await?
            }
            (false, false) => {
                sqlx::query(
                    "SELECT * FROM sessions
                     WHERE archived = 0 AND status NOT IN (
                        'SESSION_STATUS_COMPLETED', 'SESSION_STATUS_FAILED', 'SESSION_STATUS_STOPPED'
                     )
                     ORDER BY updated_unix_ms DESC, session_id DESC",
                )
                .fetch_all(&self.pool)
                .await?
            }
        };
        rows.iter().map(session_from_row).collect()
    }

    async fn rename_session(&self, session_id: &str, title: &str) -> Result<(), Self::Error> {
        let result = sqlx::query("UPDATE sessions SET title = ? WHERE session_id = ?")
            .bind(title)
            .bind(session_id)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound {
                entity: "session",
                id: session_id.to_owned(),
            });
        }
        Ok(())
    }

    async fn set_session_archived(
        &self,
        session_id: &str,
        archived: bool,
    ) -> Result<(), Self::Error> {
        let result = sqlx::query("UPDATE sessions SET archived = ? WHERE session_id = ?")
            .bind(archived)
            .bind(session_id)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound {
                entity: "session",
                id: session_id.to_owned(),
            });
        }
        Ok(())
    }

    async fn get_primer_delivered(&self, session_id: &str) -> Result<bool, Self::Error> {
        let row = sqlx::query("SELECT primer_delivered FROM sessions WHERE session_id = ?")
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| StorageError::NotFound {
                entity: "session",
                id: session_id.to_owned(),
            })?;
        required_bool(&row, "primer_delivered")
    }

    async fn set_primer_delivered(
        &self,
        session_id: &str,
        delivered: bool,
    ) -> Result<(), Self::Error> {
        let result = sqlx::query("UPDATE sessions SET primer_delivered = ? WHERE session_id = ?")
            .bind(delivered)
            .bind(session_id)
            .execute(&self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound {
                entity: "session",
                id: session_id.to_owned(),
            });
        }
        Ok(())
    }

    async fn delete_session(&self, session_id: &str) -> Result<(), Self::Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM transcript_items WHERE session_id = ?")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM asks WHERE session_id = ?")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM task_reports WHERE session_id = ?")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE worktrees SET bound_session_id = NULL WHERE bound_session_id = ?")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM delegated_tasks WHERE parent_session_id = ?")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE delegated_tasks SET child_session_id = '' WHERE child_session_id = ?")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE sessions SET parent_session_id = NULL WHERE parent_session_id = ?")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        let result = sqlx::query("DELETE FROM sessions WHERE session_id = ?")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound {
                entity: "session",
                id: session_id.to_owned(),
            });
        }
        tx.commit().await?;
        Ok(())
    }

    async fn update_session_status(
        &self,
        session_id: &str,
        status: SessionStatus,
        failure_reason: Option<&str>,
        updated_unix_ms: i64,
        stopped_unix_ms: Option<i64>,
    ) -> Result<(), Self::Error> {
        let result = sqlx::query(
            "UPDATE sessions
             SET status = ?, failure_reason = ?, updated_unix_ms = ?, stopped_unix_ms = ?
             WHERE session_id = ?",
        )
        .bind(status.proto_name())
        .bind(failure_reason)
        .bind(updated_unix_ms)
        .bind(stopped_unix_ms)
        .bind(session_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Err(StorageError::NotFound {
                entity: "session",
                id: session_id.to_owned(),
            });
        }
        Ok(())
    }
}

impl TranscriptStore for SqliteStore {
    type Error = StorageError;

    async fn append_transcript(&self, update: &AcpUpdate) -> Result<(), Self::Error> {
        sqlx::query(
            "INSERT INTO transcript_items (
                session_id, idx, kind, update_json, acp_protocol_version, unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?)
            ON CONFLICT (session_id, idx) DO UPDATE SET
                kind = excluded.kind,
                update_json = excluded.update_json,
                acp_protocol_version = excluded.acp_protocol_version,
                unix_ms = excluded.unix_ms",
        )
        .bind(&update.session_id)
        .bind(to_i64(update.index, "transcript_items.idx")?)
        .bind(&update.kind)
        .bind(&update.update_json)
        .bind(i64::from(update.acp_protocol_version))
        .bind(update.unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_transcript_after(
        &self,
        session_id: &str,
        after_index: u64,
        limit: u32,
    ) -> Result<TranscriptPage, Self::Error> {
        if limit == 0 {
            return Ok(TranscriptPage {
                updates: Vec::new(),
                next_index: after_index,
                has_more: false,
            });
        }

        let limit = limit.min(1000);
        let fetch = i64::from(limit) + 1;
        let rows = sqlx::query(
            "SELECT * FROM transcript_items
             WHERE session_id = ? AND idx > ?
             ORDER BY idx ASC
             LIMIT ?",
        )
        .bind(session_id)
        .bind(to_i64(after_index, "transcript_items.idx")?)
        .bind(fetch)
        .fetch_all(&self.pool)
        .await?;

        let mut updates = rows
            .iter()
            .map(transcript_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = updates.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        if has_more {
            updates.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        }
        let next_index = updates.last().map_or(after_index, |update| update.index);
        Ok(TranscriptPage {
            updates,
            next_index,
            has_more,
        })
    }
}

impl AskStore for SqliteStore {
    type Error = StorageError;

    async fn insert_ask(&self, ask: &AskRequest, blocking: bool) -> Result<(), Self::Error> {
        let suggested_options_json = serde_json::to_string(&ask.suggested_options)?;
        let options_json = serde_json::to_string(&ask.options)?;
        sqlx::query(
            "INSERT INTO asks (
                ask_id, cluster_id, session_id, question, suggested_options_json,
                blocking, kind, options_json, acp_tool_call_json, acp_schema_json,
                cancelled, resolved, created_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
        )
        .bind(&ask.ask_id)
        .bind(&ask.cluster_id)
        .bind(&ask.session_id)
        .bind(&ask.question)
        .bind(suggested_options_json)
        .bind(blocking)
        .bind(ask.kind.to_string())
        .bind(options_json)
        .bind(nullable(&ask.acp_tool_call_json))
        .bind(nullable(&ask.acp_schema_json))
        .bind(ask.resolved)
        .bind(ask.created_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_ask(&self, ask_id: &str) -> Result<Option<AskRequest>, Self::Error> {
        let row = sqlx::query("SELECT * FROM asks WHERE ask_id = ?")
            .bind(ask_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(ask_from_row).transpose()
    }

    async fn resolve_ask(
        &self,
        ask_id: &str,
        answer: &str,
        selected_option_id: &str,
        cancelled: bool,
        resolved_by_client: &str,
        resolved_unix_ms: i64,
    ) -> Result<Option<AskResolution>, Self::Error> {
        let result = sqlx::query(
            "UPDATE asks SET
                resolved = 1,
                answer = ?,
                selected_option_id = ?,
                cancelled = ?,
                resolved_by_client = ?,
                resolved_unix_ms = ?
             WHERE ask_id = ?",
        )
        .bind(answer)
        .bind(nullable(selected_option_id))
        .bind(cancelled)
        .bind(resolved_by_client)
        .bind(resolved_unix_ms)
        .bind(ask_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 0 {
            return Ok(None);
        }
        Ok(Some(AskResolution {
            ask_id: ask_id.to_owned(),
            answer: answer.to_owned(),
            resolved_unix_ms,
            selected_option_id: selected_option_id.to_owned(),
            cancelled,
            ..Default::default()
        }))
    }

    async fn list_pending_asks(&self) -> Result<Vec<AskRequest>, Self::Error> {
        let rows = sqlx::query(
            "SELECT * FROM asks WHERE resolved = 0 ORDER BY created_unix_ms ASC, ask_id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(ask_from_row).collect()
    }
}

impl MessageStore for SqliteStore {
    type Error = StorageError;

    async fn insert_message(&self, message: &AgentMessage) -> Result<(), Self::Error> {
        let artifact_paths_json = serde_json::to_string(&message.artifact_paths)?;
        sqlx::query(
            "INSERT INTO messages (
                message_id, from_cluster_id, from_session_id, to_cluster_id,
                to_session_id, body, artifact_paths_json, created_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&message.message_id)
        .bind(&message.from_cluster_id)
        .bind(&message.from_session_id)
        .bind(&message.to_cluster_id)
        .bind(&message.to_session_id)
        .bind(&message.body)
        .bind(artifact_paths_json)
        .bind(message.unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_messages(
        &self,
        session_id: &str,
        limit: u32,
    ) -> Result<Vec<AgentMessage>, Self::Error> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT * FROM messages
             WHERE from_session_id = ? OR to_session_id = ?
             ORDER BY created_unix_ms DESC, message_id DESC
             LIMIT ?",
        )
        .bind(session_id)
        .bind(session_id)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;

        let mut messages = rows
            .iter()
            .map(message_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        messages.reverse();
        Ok(messages)
    }
}

impl TaskReportStore for SqliteStore {
    type Error = StorageError;

    async fn insert_task_report(&self, report: &TaskReport) -> Result<(), Self::Error> {
        let artifact_paths_json = serde_json::to_string(&report.artifact_paths)?;
        sqlx::query(
            "INSERT INTO task_reports (
                report_id, cluster_id, session_id, state, summary,
                artifact_paths_json, created_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&report.report_id)
        .bind(&report.cluster_id)
        .bind(&report.session_id)
        .bind(&report.state)
        .bind(&report.summary)
        .bind(artifact_paths_json)
        .bind(report.unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_task_reports(&self, session_id: &str) -> Result<Vec<TaskReport>, Self::Error> {
        let rows = sqlx::query(
            "SELECT * FROM task_reports
             WHERE session_id = ?
             ORDER BY created_unix_ms ASC, report_id ASC",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(task_report_from_row).collect()
    }
}

impl DelegatedTaskStore for SqliteStore {
    type Error = StorageError;

    async fn upsert_delegated_task(&self, task: &DelegatedTask) -> Result<(), Self::Error> {
        let artifact_paths_json = serde_json::to_string(&task.artifact_paths)?;
        sqlx::query(
            "INSERT INTO delegated_tasks (
                task_id, cluster_id, parent_session_id, child_session_id, client_request_id,
                role, title, isolation, work_state, summary, artifact_paths_json, delivered,
                provider_id, model_id, reasoning_effort, created_unix_ms, updated_unix_ms,
                completed_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (task_id) DO UPDATE SET
                cluster_id = excluded.cluster_id,
                parent_session_id = excluded.parent_session_id,
                child_session_id = excluded.child_session_id,
                client_request_id = excluded.client_request_id,
                role = excluded.role,
                title = excluded.title,
                isolation = excluded.isolation,
                work_state = excluded.work_state,
                summary = excluded.summary,
                artifact_paths_json = excluded.artifact_paths_json,
                delivered = excluded.delivered,
                provider_id = excluded.provider_id,
                model_id = excluded.model_id,
                reasoning_effort = excluded.reasoning_effort,
                updated_unix_ms = excluded.updated_unix_ms,
                completed_unix_ms = excluded.completed_unix_ms",
        )
        .bind(&task.task_id)
        .bind(&task.cluster_id)
        .bind(&task.parent_session_id)
        .bind(&task.child_session_id)
        .bind(nullable(&task.client_request_id))
        .bind(&task.role)
        .bind(&task.title)
        .bind(task.isolation.to_string())
        .bind(task.work_state.to_string())
        .bind(&task.summary)
        .bind(artifact_paths_json)
        .bind(task.delivered)
        .bind(&task.provider_id)
        .bind(&task.model_id)
        .bind(&task.reasoning_effort)
        .bind(task.created_unix_ms)
        .bind(task.updated_unix_ms)
        .bind(task.completed_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_delegated_task(
        &self,
        task_id: &str,
    ) -> Result<Option<DelegatedTask>, Self::Error> {
        let row = sqlx::query("SELECT * FROM delegated_tasks WHERE task_id = ?")
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(delegated_task_from_row).transpose()
    }

    async fn get_delegated_task_by_client_request(
        &self,
        parent_session_id: &str,
        client_request_id: &str,
    ) -> Result<Option<DelegatedTask>, Self::Error> {
        if client_request_id.is_empty() {
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT * FROM delegated_tasks WHERE parent_session_id = ? AND client_request_id = ?",
        )
        .bind(parent_session_id)
        .bind(client_request_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(delegated_task_from_row).transpose()
    }

    async fn get_delegated_task_by_child(
        &self,
        child_session_id: &str,
    ) -> Result<Option<DelegatedTask>, Self::Error> {
        if child_session_id.is_empty() {
            return Ok(None);
        }
        let row = sqlx::query(
            "SELECT * FROM delegated_tasks WHERE child_session_id = ?
             ORDER BY created_unix_ms DESC LIMIT 1",
        )
        .bind(child_session_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(delegated_task_from_row).transpose()
    }

    async fn list_delegated_tasks(
        &self,
        parent_session_id: &str,
        include_finished: bool,
    ) -> Result<Vec<DelegatedTask>, Self::Error> {
        let sql = if include_finished {
            "SELECT * FROM delegated_tasks WHERE parent_session_id = ?
             ORDER BY created_unix_ms ASC, task_id ASC"
        } else {
            "SELECT * FROM delegated_tasks
             WHERE parent_session_id = ? AND work_state NOT IN (
                'TASK_WORK_STATE_RESULT_AVAILABLE', 'TASK_WORK_STATE_FAILED',
                'TASK_WORK_STATE_CANCELLED'
             )
             ORDER BY created_unix_ms ASC, task_id ASC"
        };
        let rows = sqlx::query(sql)
            .bind(parent_session_id)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(delegated_task_from_row).collect()
    }

    async fn mark_delegated_task_delivered(
        &self,
        task_id: &str,
        updated_unix_ms: i64,
    ) -> Result<bool, Self::Error> {
        let result = sqlx::query(
            "UPDATE delegated_tasks SET delivered = 1, updated_unix_ms = ?
             WHERE task_id = ? AND delivered = 0",
        )
        .bind(updated_unix_ms)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
}

impl UsageStore for SqliteStore {
    type Error = StorageError;

    async fn insert_usage_turn(&self, turn: &UsageTurnRecord) -> Result<(), Self::Error> {
        sqlx::query(
            "INSERT INTO usage_turns (
                usage_turn_id, provider, profile_id, model, input_tokens,
                output_tokens, cache_read_tokens, cache_write_tokens,
                estimated_api_usd, timestamp_unix_ms, source_path
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (usage_turn_id) DO UPDATE SET
                provider = excluded.provider,
                profile_id = excluded.profile_id,
                model = excluded.model,
                input_tokens = excluded.input_tokens,
                output_tokens = excluded.output_tokens,
                cache_read_tokens = excluded.cache_read_tokens,
                cache_write_tokens = excluded.cache_write_tokens,
                estimated_api_usd = excluded.estimated_api_usd,
                timestamp_unix_ms = excluded.timestamp_unix_ms,
                source_path = excluded.source_path",
        )
        .bind(&turn.usage_turn_id)
        .bind(turn.provider.proto_name())
        .bind(&turn.profile_id)
        .bind(&turn.model)
        .bind(to_i64(turn.input_tokens, "usage_turns.input_tokens")?)
        .bind(to_i64(turn.output_tokens, "usage_turns.output_tokens")?)
        .bind(to_i64(
            turn.cache_read_tokens,
            "usage_turns.cache_read_tokens",
        )?)
        .bind(to_i64(
            turn.cache_write_tokens,
            "usage_turns.cache_write_tokens",
        )?)
        .bind(turn.estimated_api_usd)
        .bind(turn.timestamp_unix_ms)
        .bind(turn.source_path.as_deref())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "token totals fit comfortably in f64 for a display ratio"
    )]
    async fn summarize_usage(
        &self,
        from_unix_ms: i64,
        to_unix_ms: i64,
        profile_id: Option<&str>,
    ) -> Result<UsageSummaryResponse, Self::Error> {
        let rows = if let Some(profile_id) = profile_id {
            sqlx::query(
                "SELECT provider, profile_id, model,
                    CAST(COALESCE(SUM(input_tokens), 0) AS INTEGER) AS input_tokens,
                    CAST(COALESCE(SUM(output_tokens), 0) AS INTEGER) AS output_tokens,
                    CAST(COALESCE(SUM(cache_read_tokens), 0) AS INTEGER) AS cache_read_tokens,
                    CAST(COALESCE(SUM(cache_write_tokens), 0) AS INTEGER) AS cache_write_tokens,
                    COALESCE(SUM(estimated_api_usd), 0.0) AS estimated_api_usd
                 FROM usage_turns
                 WHERE timestamp_unix_ms >= ? AND timestamp_unix_ms <= ? AND profile_id = ?
                 GROUP BY provider, profile_id, model
                 ORDER BY provider, profile_id, model",
            )
            .bind(from_unix_ms)
            .bind(to_unix_ms)
            .bind(profile_id)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT provider, profile_id, model,
                    CAST(COALESCE(SUM(input_tokens), 0) AS INTEGER) AS input_tokens,
                    CAST(COALESCE(SUM(output_tokens), 0) AS INTEGER) AS output_tokens,
                    CAST(COALESCE(SUM(cache_read_tokens), 0) AS INTEGER) AS cache_read_tokens,
                    CAST(COALESCE(SUM(cache_write_tokens), 0) AS INTEGER) AS cache_write_tokens,
                    COALESCE(SUM(estimated_api_usd), 0.0) AS estimated_api_usd
                 FROM usage_turns
                 WHERE timestamp_unix_ms >= ? AND timestamp_unix_ms <= ?
                 GROUP BY provider, profile_id, model
                 ORDER BY provider, profile_id, model",
            )
            .bind(from_unix_ms)
            .bind(to_unix_ms)
            .fetch_all(&self.pool)
            .await?
        };

        let mut summary = UsageSummaryResponse::default();
        let mut total_cache_read: u64 = 0;
        let mut total_input: u64 = 0;
        for row in &rows {
            let input_tokens = to_u64(required_integer(row, "input_tokens")?, "input_tokens")?;
            let cache_read_tokens = to_u64(
                required_integer(row, "cache_read_tokens")?,
                "cache_read_tokens",
            )?;
            total_input = total_input.saturating_add(input_tokens);
            total_cache_read = total_cache_read.saturating_add(cache_read_tokens);

            let provider = parse_provider(&required_text(row, "provider")?)?;
            summary.rows.push(ModelUsageRow {
                provider: provider.into(),
                profile_id: required_text(row, "profile_id")?,
                model: required_text(row, "model")?,
                input_tokens,
                output_tokens: to_u64(required_integer(row, "output_tokens")?, "output_tokens")?,
                cache_read_tokens,
                cache_write_tokens: to_u64(
                    required_integer(row, "cache_write_tokens")?,
                    "cache_write_tokens",
                )?,
                estimated_api_usd: row.try_get::<f64, _>("estimated_api_usd")?,
                ..Default::default()
            });
        }

        summary.total_estimated_api_usd =
            summary.rows.iter().map(|row| row.estimated_api_usd).sum();
        let cache_denominator = total_input.saturating_add(total_cache_read);
        summary.avg_cache_hit_ratio = if cache_denominator == 0 {
            0.0
        } else {
            // Weighted cache hit ratio across all matching turns.
            total_cache_read as f64 / cache_denominator as f64
        };
        Ok(summary)
    }
}

/// Maps a stored `AgentTransport` proto name to a custom-agent transport, rejecting
/// `UNSPECIFIED` (a stored custom agent must always declare how it launches).
fn parse_custom_agent_transport(value: &str) -> Result<AgentTransport, StorageError> {
    match parse_transport(value)? {
        AgentTransport::AGENT_TRANSPORT_UNSPECIFIED => Err(StorageError::InvalidData(
            "custom_agents.transport must not be AGENT_TRANSPORT_UNSPECIFIED".to_owned(),
        )),
        transport => Ok(transport),
    }
}

fn custom_agent_from_row(row: &SqliteRow) -> Result<CustomAgentConfig, StorageError> {
    let command: Vec<String> = serde_json::from_str(&required_text(row, "command_json")?)?;
    let env: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&required_text(row, "env_json")?)?;
    Ok(CustomAgentConfig {
        slug: required_text(row, "slug")?,
        display_name: required_text(row, "display_name")?,
        transport: parse_custom_agent_transport(&required_text(row, "transport")?)?,
        command,
        env,
        config_dir_env: optional_text(row, "config_dir_env")?,
        from_config_file: false,
        tool_integration_mode: None,
        mcp_surface: None,
        skill_dir: None,
    })
}

fn installed_adapter_from_row(row: &SqliteRow) -> Result<InstalledAdapterRecord, StorageError> {
    let distribution_kind = required_text(row, "distribution_kind")?;
    let distribution_kind =
        AdapterDistributionKind::parse(&distribution_kind).ok_or_else(|| {
            StorageError::InvalidData(format!(
                "unknown adapter distribution kind `{distribution_kind}`"
            ))
        })?;
    let args: Vec<String> = serde_json::from_str(&required_text(row, "args_json")?)?;
    let env: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&required_text(row, "env_json")?)?;
    Ok(InstalledAdapterRecord {
        agent_id: required_text(row, "agent_id")?,
        provider_id: required_text(row, "provider_id")?,
        display_name: required_text(row, "display_name")?,
        version: required_text(row, "version")?,
        distribution_kind,
        target: required_text(row, "target")?,
        entry_rel_path: required_text(row, "entry_rel_path")?,
        args,
        env,
        sha256: optional_text(row, "sha256")?,
        installed_unix_ms: required_integer(row, "installed_unix_ms")?,
    })
}

impl AgentConfigStore for SqliteStore {
    type Error = StorageError;

    async fn list_custom_agents(&self) -> Result<Vec<CustomAgentConfig>, Self::Error> {
        let rows = sqlx::query("SELECT * FROM custom_agents ORDER BY slug")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(custom_agent_from_row).collect()
    }

    async fn upsert_custom_agent(
        &self,
        agent: &CustomAgentConfig,
        now_unix_ms: i64,
    ) -> Result<(), Self::Error> {
        validate_identifier_segment("custom agent", &agent.slug)?;
        if agent.display_name.trim().is_empty() {
            return Err(StorageError::InvalidData(
                "custom agent display_name must not be empty".to_owned(),
            ));
        }
        if agent.command.is_empty() {
            return Err(StorageError::InvalidData(
                "custom agent command must not be empty".to_owned(),
            ));
        }
        if agent.transport == AgentTransport::AGENT_TRANSPORT_UNSPECIFIED {
            return Err(StorageError::InvalidData(
                "custom agent transport must be ACP or TERMINAL".to_owned(),
            ));
        }
        let command_json = serde_json::to_string(&agent.command)?;
        let env_json = serde_json::to_string(&agent.env)?;
        sqlx::query(
            "INSERT INTO custom_agents (
                slug, display_name, transport, command_json, env_json, config_dir_env,
                created_unix_ms, updated_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (slug) DO UPDATE SET
                display_name = excluded.display_name,
                transport = excluded.transport,
                command_json = excluded.command_json,
                env_json = excluded.env_json,
                config_dir_env = excluded.config_dir_env,
                updated_unix_ms = excluded.updated_unix_ms",
        )
        .bind(&agent.slug)
        .bind(&agent.display_name)
        .bind(agent.transport.proto_name())
        .bind(command_json)
        .bind(env_json)
        .bind(nullable(
            agent.config_dir_env.as_deref().unwrap_or_default(),
        ))
        .bind(now_unix_ms)
        .bind(now_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn remove_custom_agent(&self, slug: &str) -> Result<bool, Self::Error> {
        validate_identifier_segment("custom agent", slug)?;
        let result = sqlx::query("DELETE FROM custom_agents WHERE slug = ?")
            .bind(slug)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn list_installed_adapters(&self) -> Result<Vec<InstalledAdapterRecord>, Self::Error> {
        let rows =
            sqlx::query("SELECT * FROM installed_adapters ORDER BY agent_id, version, target")
                .fetch_all(&self.pool)
                .await?;
        rows.iter().map(installed_adapter_from_row).collect()
    }

    async fn upsert_installed_adapter(
        &self,
        adapter: &InstalledAdapterRecord,
    ) -> Result<(), Self::Error> {
        validate_identifier_segment("adapter agent", &adapter.agent_id)?;
        validate_identifier_segment("adapter version", &adapter.version)?;
        // `npx` / `uvx` installs may persist an empty platform target; a present target must be a
        // safe segment because it keys the install directory.
        if !adapter.target.is_empty() {
            validate_identifier_segment("adapter target", &adapter.target)?;
        }
        validate_installed_adapter_provider_id(&adapter.provider_id)?;
        validate_relative_install_path("entry_rel_path", &adapter.entry_rel_path)?;
        let args_json = serde_json::to_string(&adapter.args)?;
        let env_json = serde_json::to_string(&adapter.env)?;
        sqlx::query(
            "INSERT INTO installed_adapters (
                agent_id, provider_id, display_name, version, target, distribution_kind,
                entry_rel_path, args_json, env_json, sha256, installed_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (agent_id, version, target) DO UPDATE SET
                provider_id = excluded.provider_id,
                display_name = excluded.display_name,
                distribution_kind = excluded.distribution_kind,
                entry_rel_path = excluded.entry_rel_path,
                args_json = excluded.args_json,
                env_json = excluded.env_json,
                sha256 = excluded.sha256,
                installed_unix_ms = excluded.installed_unix_ms",
        )
        .bind(&adapter.agent_id)
        .bind(&adapter.provider_id)
        .bind(&adapter.display_name)
        .bind(&adapter.version)
        .bind(&adapter.target)
        .bind(adapter.distribution_kind.as_str())
        .bind(&adapter.entry_rel_path)
        .bind(args_json)
        .bind(env_json)
        .bind(&adapter.sha256)
        .bind(adapter.installed_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn remove_installed_adapter(
        &self,
        agent_id: &str,
        version: &str,
        target: &str,
    ) -> Result<bool, Self::Error> {
        validate_identifier_segment("adapter agent", agent_id)?;
        validate_identifier_segment("adapter version", version)?;
        if !target.is_empty() {
            validate_identifier_segment("adapter target", target)?;
        }
        let result = sqlx::query(
            "DELETE FROM installed_adapters WHERE agent_id = ? AND version = ? AND target = ?",
        )
        .bind(agent_id)
        .bind(version)
        .bind(target)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
}

/// Installed adapters belong to built-in providers (`claude_code`, `codex`) or registry agents
/// (`registry:<id>`); custom agents are Tier 1 overrides, not installed adapters.
fn validate_installed_adapter_provider_id(provider_id: &str) -> Result<(), StorageError> {
    let parsed = ProviderId::parse(provider_id)?;
    if parsed.is_registry() || parsed.is_builtin() {
        Ok(())
    } else {
        Err(StorageError::InvalidData(format!(
            "installed adapter provider_id `{provider_id}` must be a built-in or registry id"
        )))
    }
}

/// Adapter paths are persisted relative to `<data_dir>/tools/`; absolute paths, `..`, and `.`
/// components would escape that root (ADR 0010 §4.2).
fn validate_relative_install_path(field: &'static str, value: &str) -> Result<(), StorageError> {
    let path = Path::new(value);
    let escapes = value.is_empty()
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::CurDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        });
    if escapes {
        return Err(StorageError::InvalidData(format!(
            "installed adapter {field} `{value}` must be a normalized relative path"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[expect(
    clippy::assert_is_empty,
    reason = "tests assert empty collections where an equality diff adds no signal"
)]
mod tests {
    use super::*;
    use soramux_core::agent::MAX_IDENTIFIER_SEGMENT_LEN;
    use soramux_core::proto::{AskOption, PermissionOptionKind};
    use tempfile::TempDir;

    fn db_path(dir: &TempDir) -> std::path::PathBuf {
        dir.path().join("nested").join("soramux.db")
    }

    async fn open_store(dir: &TempDir) -> SqliteStore {
        SqliteStore::open(&db_path(dir)).await.unwrap()
    }

    fn sample_cluster() -> ClusterRecord {
        ClusterRecord {
            cluster_ref: ClusterRef {
                cluster_id: "local".to_owned(),
                display_name: "Local daemon".to_owned(),
                os: "linux".to_owned(),
                arch: "x86_64".to_owned(),
                ..Default::default()
            },
            daemon_version: Some("0.1.0".to_owned()),
            created_unix_ms: 1_000,
            updated_unix_ms: 2_000,
        }
    }

    fn sample_project() -> Project {
        Project {
            project_id: "project-1".to_owned(),
            cluster_id: "local".to_owned(),
            name: "soramux".to_owned(),
            repo_root: "/tmp/soramux".to_owned(),
            default_runtime: RuntimeKind::RUNTIME_KIND_HOST.into(),
            share_rust_build_cache: true,
            last_used_unix_ms: 2_000,
            cluster_display_name: "Local daemon".to_owned(),
            ..Default::default()
        }
    }

    fn sample_profile() -> AccountProfile {
        let mut extra_env = EnvMap::default();
        extra_env.insert("CLAUDE_CONFIG_DIR".to_owned(), "/tmp/profile".to_owned());
        AccountProfile {
            profile_id: "profile-1".to_owned(),
            cluster_id: "local".to_owned(),
            name: "claude-work".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            isolated_config_dir: "/tmp/profile".to_owned(),
            extra_env,
            auth_ready: true,
            created_unix_ms: 500,
            short_badge: "CW".to_owned(),
            provider_id: "claude_code".to_owned(),
            enabled: true,
            usage_access_enabled: true,
            executable_path: "/usr/local/bin/claude".to_owned(),
            provider_home_dir: "/tmp/claude-home".to_owned(),
            launch_args: vec!["--verbose".to_owned()],
            tool_integration_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID.into(),
            mcp_surface: McpSurface::MCP_SURFACE_CORE.into(),
            ..Default::default()
        }
    }

    fn sample_session() -> Session {
        Session {
            session_id: "session-1".to_owned(),
            cluster_id: "local".to_owned(),
            title: "Fix the storage layer".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            profile_id: "profile-1".to_owned(),
            runtime_kind: RuntimeKind::RUNTIME_KIND_HOST.into(),
            container_id: String::new(),
            project_id: "project-1".to_owned(),
            working_dir: "/tmp/soramux/.worktree/fix-storage".to_owned(),
            git_branch: "feat/storage".to_owned(),
            is_worktree: true,
            status: SessionStatus::SESSION_STATUS_RUNNING.into(),
            parent_session_id: String::new(),
            created_unix_ms: 10_000,
            updated_unix_ms: 20_000,
            transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
            acp_session_id: "acp-session-1".to_owned(),
            current_mode_id: "default".to_owned(),
            acp_init_json: "{}".to_owned(),
            model_id: "opus".to_owned(),
            reasoning_effort: "high".to_owned(),
            runtime_mode: RuntimeMode::RUNTIME_MODE_AUTO.into(),
            tool_integration_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID.into(),
            effective_tool_integration_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP.into(),
            integration_warnings: vec![
                "profile skill directory is host-overlapping".to_owned(),
                "Codex sandbox advisory".to_owned(),
            ],
            ..Default::default()
        }
    }

    async fn seed_cluster(store: &SqliteStore) {
        store.upsert_cluster(&sample_cluster()).await.unwrap();
    }

    async fn seed_project_and_profile(store: &SqliteStore) {
        seed_cluster(store).await;
        store
            .upsert_project(&sample_project(), Some("a"), 2_000)
            .await
            .unwrap();
        store
            .upsert_profile(&sample_profile(), 2_000)
            .await
            .unwrap();
    }

    async fn seed_session(store: &SqliteStore) -> Session {
        seed_project_and_profile(store).await;
        let session = sample_session();
        store.upsert_session(&session, None, None).await.unwrap();
        session
    }

    /// Creates a database at schema version 0003 (the last release before ADR 0010) using the
    /// migration files exactly as they shipped.
    async fn seed_v3_database(dir: &TempDir, foreign_keys: bool) -> std::path::PathBuf {
        let path = db_path(dir);
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        let migrations_dir = dir.path().join("v3_migrations");
        tokio::fs::create_dir_all(&migrations_dir).await.unwrap();
        for (name, sql) in [
            (
                "0001_initial.sql",
                include_str!("../migrations/0001_initial.sql"),
            ),
            (
                "0002_project_last_used.sql",
                include_str!("../migrations/0002_project_last_used.sql"),
            ),
            (
                "0003_session_model_effort.sql",
                include_str!("../migrations/0003_session_model_effort.sql"),
            ),
        ] {
            tokio::fs::write(migrations_dir.join(name), sql)
                .await
                .unwrap();
        }
        let migrator = sqlx::migrate::Migrator::new(migrations_dir).await.unwrap();
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(foreign_keys);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        migrator.run(&pool).await.unwrap();
        path
    }

    async fn raw_connect(path: &Path) -> SqliteConnection {
        SqliteConnectOptions::new()
            .filename(path)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .connect()
            .await
            .unwrap()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one fixture inserting a row into every FK-referencing v3 table"
    )]
    async fn seed_v3_rows(pool: &SqlitePool, include_orphan: bool) {
        sqlx::query(
            "INSERT INTO clusters (cluster_id, display_name, os, arch, created_unix_ms, updated_unix_ms)
             VALUES ('local', 'Local box', 'linux', 'x86_64', 100, 100)",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO projects (
                project_id, cluster_id, name, repo_root, default_runtime,
                share_rust_build_cache, created_unix_ms, updated_unix_ms, last_used_unix_ms
             ) VALUES ('p1', 'local', 'soramux', '/tmp/soramux', 'RUNTIME_KIND_HOST', 0, 500, 600, 600)",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO account_profiles (
                profile_id, cluster_id, name, provider, isolated_config_dir,
                extra_env_json, auth_ready, created_unix_ms, updated_unix_ms
             ) VALUES ('prof1', 'local', 'default', 'AGENT_PROVIDER_CLAUDE_CODE', '/tmp/prof1', '{}', 1, 500, 500)",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (
                session_id, cluster_id, title, provider, profile_id, runtime_kind,
                container_id, project_id, working_dir, git_branch, is_worktree, status,
                parent_session_id, created_unix_ms, updated_unix_ms, transport,
                acp_session_id, current_mode_id, acp_init_json, model_id, reasoning_effort
             ) VALUES (
                'parent', 'local', 'parent', 'AGENT_PROVIDER_CLAUDE_CODE', 'prof1',
                'RUNTIME_KIND_HOST', NULL, 'p1', '/tmp/soramux', 'main', 0,
                'SESSION_STATUS_IDLE', NULL, 1000, 1000, 'AGENT_TRANSPORT_ACP',
                'acp-parent', 'default', '{}', 'opus', 'high'
             )",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (
                session_id, cluster_id, title, provider, profile_id, runtime_kind,
                container_id, project_id, working_dir, git_branch, is_worktree, status,
                parent_session_id, created_unix_ms, updated_unix_ms, transport,
                acp_session_id, current_mode_id, acp_init_json
             ) VALUES (
                'child', 'local', 'child', 'AGENT_PROVIDER_CODEX', 'prof1',
                'RUNTIME_KIND_HOST', NULL, 'p1', '/tmp/soramux', 'main', 0,
                'SESSION_STATUS_RUNNING', 'parent', 2000, 2000, 'AGENT_TRANSPORT_ACP',
                'acp-child', 'default', '{}'
             )",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (
                session_id, cluster_id, title, provider, profile_id, runtime_kind,
                container_id, project_id, working_dir, git_branch, is_worktree, status,
                parent_session_id, created_unix_ms, updated_unix_ms, transport,
                acp_session_id, current_mode_id, acp_init_json
             ) VALUES (
                'legacy-custom', 'local', 'legacy custom', 'AGENT_PROVIDER_CUSTOM', 'prof1',
                'RUNTIME_KIND_HOST', NULL, 'p1', '/tmp/soramux', 'main', 0,
                'SESSION_STATUS_IDLE', NULL, 3000, 3000, 'AGENT_TRANSPORT_PTY',
                NULL, 'default', '{}'
             )",
        )
        .execute(pool)
        .await
        .unwrap();
        let bound_session_id = if include_orphan {
            "missing-session"
        } else {
            "child"
        };
        sqlx::query(
            "INSERT INTO worktrees (
                worktree_id, project_id, path, branch, bound_session_id, created_unix_ms
             ) VALUES ('w1', 'p1', '/tmp/soramux/.worktree/child', 'feat/child', ?, 2000)",
        )
        .bind(bound_session_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO transcript_items (
                session_id, idx, kind, update_json, acp_protocol_version, unix_ms
             ) VALUES ('parent', 1, 'agent_message_chunk', '{\"text\":\"hi\"}', 1, 1000)",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO asks (
                ask_id, cluster_id, session_id, question, created_unix_ms
             ) VALUES ('ask1', 'local', 'child', 'proceed?', 2000)",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO task_reports (
                report_id, cluster_id, session_id, state, summary, created_unix_ms
             ) VALUES ('report1', 'local', 'child', 'done', 'ok', 2000)",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn open_sets_wal_foreign_keys_and_creates_parent_dir() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;

        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(foreign_keys, 1);

        let orphan = Project {
            project_id: "orphan".to_owned(),
            cluster_id: "missing-cluster".to_owned(),
            name: "orphan".to_owned(),
            repo_root: "/tmp/orphan".to_owned(),
            default_runtime: RuntimeKind::RUNTIME_KIND_HOST.into(),
            ..Default::default()
        };
        assert!(
            store.upsert_project(&orphan, None, 1).await.is_err(),
            "foreign-key violation must be rejected"
        );

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn migrations_apply_from_empty_and_reopen_is_idempotent() {
        let dir = TempDir::new().unwrap();
        let expected_migrations = i64::try_from(MIGRATOR.iter().count()).unwrap();
        {
            let store = open_store(&dir).await;
            seed_cluster(&store).await;
            let migrations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
                .fetch_one(&store.pool)
                .await
                .unwrap();
            assert_eq!(migrations, expected_migrations);
            store.close().await.unwrap();
        }

        let reopened = open_store(&dir).await;
        let migrations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
        assert_eq!(migrations, expected_migrations);
        assert_eq!(
            reopened.get_cluster("local").await.unwrap(),
            Some(sample_cluster())
        );
        reopened.close().await.unwrap();
    }

    #[tokio::test]
    async fn cluster_and_peer_store_round_trip() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;

        seed_cluster(&store).await;
        assert_eq!(
            store.get_cluster("local").await.unwrap(),
            Some(sample_cluster())
        );
        assert_eq!(store.get_cluster("missing").await.unwrap(), None);

        let mut updated = sample_cluster();
        updated.cluster_ref.display_name = "Renamed".to_owned();
        updated.updated_unix_ms = 3_000;
        store.upsert_cluster(&updated).await.unwrap();
        let stored = store.get_cluster("local").await.unwrap().unwrap();
        assert_eq!(stored.cluster_ref.display_name, "Renamed");
        assert_eq!(stored.created_unix_ms, sample_cluster().created_unix_ms);

        let peer = PeerNode {
            r#ref: ClusterRef {
                cluster_id: "peer-1".to_owned(),
                display_name: "peer one".to_owned(),
                ..Default::default()
            }
            .into(),
            endpoint_url: "https://peer.example".to_owned(),
            ed25519_pubkey: "pubkey".to_owned(),
            online: true,
            last_seen_unix_ms: 1_234,
            rtt_ms: 42,
            ..Default::default()
        };
        store
            .upsert_peer(&peer, Some("token"), 4_000)
            .await
            .unwrap();
        let peers = store.list_peers().await.unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].r#ref.cluster_id, "peer-1");
        assert_eq!(peers[0].r#ref.display_name, "peer one");
        assert_eq!(peers[0].endpoint_url, "https://peer.example");
        assert_eq!(peers[0].rtt_ms, 42);

        store
            .update_peer_health("peer-1", false, 7, 5_000)
            .await
            .unwrap();
        let peers = store.list_peers().await.unwrap();
        assert!(!peers[0].online);
        assert_eq!(peers[0].rtt_ms, 7);
        assert_eq!(peers[0].last_seen_unix_ms, 5_000);

        assert!(store.remove_peer("peer-1").await.unwrap());
        assert!(!store.remove_peer("peer-1").await.unwrap());
        assert!(store.list_peers().await.unwrap().is_empty());
        assert!(matches!(
            store.update_peer_health("peer-1", true, 1, 1).await,
            Err(StorageError::NotFound { .. })
        ));

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn project_store_round_trip() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        seed_cluster(&store).await;

        let project = sample_project();
        store
            .upsert_project(&project, Some("a"), 2_000)
            .await
            .unwrap();
        assert_eq!(
            store.get_project("project-1").await.unwrap(),
            Some(project.clone())
        );
        assert_eq!(
            store
                .get_project_by_repo_root("local", "/tmp/soramux")
                .await
                .unwrap(),
            Some(project.clone())
        );
        assert_eq!(
            store
                .get_project_by_repo_root("local", "/tmp/other")
                .await
                .unwrap(),
            None
        );
        assert_eq!(store.list_projects("local").await.unwrap(), vec![project]);
        assert!(store.list_projects("other").await.unwrap().is_empty());

        let mut renamed = sample_project();
        renamed.name = "renamed".to_owned();
        store.upsert_project(&renamed, None, 3_000).await.unwrap();
        let stored = store.get_project("project-1").await.unwrap().unwrap();
        assert_eq!(stored.name, "renamed");
        assert_eq!(stored.cluster_display_name, "Local daemon");
        assert_eq!(stored.last_used_unix_ms, 2_000);

        let second = Project {
            project_id: "project-2".to_owned(),
            cluster_id: "local".to_owned(),
            name: "alpha".to_owned(),
            repo_root: "/tmp/alpha".to_owned(),
            default_runtime: RuntimeKind::RUNTIME_KIND_HOST.into(),
            last_used_unix_ms: 5_000,
            ..Default::default()
        };
        store.upsert_project(&second, None, 5_000).await.unwrap();
        let ordered = store.list_projects("local").await.unwrap();
        assert_eq!(
            ordered
                .iter()
                .map(|p| p.project_id.as_str())
                .collect::<Vec<_>>(),
            vec!["project-2", "project-1"]
        );

        // Touching project-1 moves it to the top; older timestamps never move it backward.
        store
            .touch_project_last_used("project-1", 9_000)
            .await
            .unwrap();
        store
            .touch_project_last_used("project-1", 1_000)
            .await
            .unwrap();
        let ordered = store.list_projects("local").await.unwrap();
        assert_eq!(
            ordered
                .iter()
                .map(|p| p.project_id.as_str())
                .collect::<Vec<_>>(),
            vec!["project-1", "project-2"]
        );
        assert_eq!(ordered[0].last_used_unix_ms, 9_000);

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn worktree_store_round_trip() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        let session = seed_session(&store).await;

        let worktree = WorktreeRecord {
            worktree_id: "worktree-1".to_owned(),
            project_id: "project-1".to_owned(),
            slug: "fix-storage".to_owned(),
            path: "/tmp/soramux/.worktree/fix-storage".to_owned(),
            branch: "feat/storage".to_owned(),
            bound_session_id: Some(session.session_id.clone()),
            locked: true,
            lock_reason: Some("session-1".to_owned()),
            created_unix_ms: 30_000,
            last_analyzed_unix_ms: Some(31_000),
            disk_bytes: 4_096,
            is_dirty: true,
            unmerged_commits: 2,
        };
        store.upsert_worktree(&worktree).await.unwrap();

        assert_eq!(
            store
                .get_worktree_by_slug("project-1", "fix-storage")
                .await
                .unwrap(),
            Some(worktree.clone())
        );
        assert_eq!(
            store
                .get_worktree_by_path("/tmp/soramux/.worktree/fix-storage")
                .await
                .unwrap(),
            Some(worktree.clone())
        );
        assert_eq!(
            store.list_worktrees("project-1").await.unwrap(),
            vec![worktree.clone()]
        );

        let mut updated = worktree.clone();
        updated.disk_bytes = 8_192;
        updated.is_dirty = false;
        updated.unmerged_commits = 0;
        store.upsert_worktree(&updated).await.unwrap();
        let stored = store
            .get_worktree_by_slug("project-1", "fix-storage")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.disk_bytes, 8_192);
        assert!(!stored.is_dirty);

        assert!(
            store
                .delete_worktree_by_path("/tmp/soramux/.worktree/fix-storage")
                .await
                .unwrap()
        );
        assert!(
            !store
                .delete_worktree_by_path("/tmp/soramux/.worktree/fix-storage")
                .await
                .unwrap()
        );

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn account_store_round_trip() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        seed_cluster(&store).await;

        let profile = sample_profile();
        store.upsert_profile(&profile, 2_000).await.unwrap();
        assert_eq!(
            store.get_profile("profile-1").await.unwrap(),
            Some(profile.clone())
        );
        assert_eq!(
            store
                .list_profiles(Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE))
                .await
                .unwrap(),
            vec![profile.clone()]
        );
        assert!(
            store
                .list_profiles(Some(AgentProvider::AGENT_PROVIDER_CODEX))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store.list_profiles(None).await.unwrap(),
            vec![profile.clone()]
        );

        let mut updated = profile;
        updated.auth_ready = false;
        updated.extra_env.insert("EXTRA".to_owned(), "1".to_owned());
        store.upsert_profile(&updated, 3_000).await.unwrap();
        assert_eq!(store.get_profile("profile-1").await.unwrap(), Some(updated));

        assert!(store.delete_profile("profile-1").await.unwrap());
        assert!(!store.delete_profile("profile-1").await.unwrap());
        assert_eq!(store.get_profile("profile-1").await.unwrap(), None);

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn account_profile_tool_integration_fields_round_trip() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        seed_cluster(&store).await;

        let profile = sample_profile();
        store.upsert_profile(&profile, 2_000).await.unwrap();
        let loaded = store.get_profile("profile-1").await.unwrap().unwrap();
        assert_eq!(
            loaded.tool_integration_mode.as_known(),
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID)
        );
        assert_eq!(
            loaded.mcp_surface.as_known(),
            Some(McpSurface::MCP_SURFACE_CORE)
        );

        let mut updated = loaded;
        updated.tool_integration_mode =
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI.into();
        updated.mcp_surface = McpSurface::MCP_SURFACE_UNSPECIFIED.into();
        store.upsert_profile(&updated, 3_000).await.unwrap();
        let loaded = store.get_profile("profile-1").await.unwrap().unwrap();
        assert_eq!(
            loaded.tool_integration_mode.as_known(),
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI)
        );
        assert_eq!(
            loaded.mcp_surface.as_known(),
            Some(McpSurface::MCP_SURFACE_UNSPECIFIED)
        );

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn session_integration_fields_and_primer_delivery_round_trip() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        let mut session = seed_session(&store).await;

        let loaded = store.get_session("session-1").await.unwrap().unwrap();
        assert_eq!(
            loaded.tool_integration_mode.as_known(),
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID)
        );
        assert_eq!(
            loaded.effective_tool_integration_mode.as_known(),
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP)
        );
        assert_eq!(
            loaded.integration_warnings,
            vec![
                "profile skill directory is host-overlapping".to_owned(),
                "Codex sandbox advisory".to_owned()
            ]
        );

        assert!(!store.get_primer_delivered("session-1").await.unwrap());
        store.set_primer_delivered("session-1", true).await.unwrap();
        assert!(store.get_primer_delivered("session-1").await.unwrap());

        // A later status snapshot upsert must preserve primer_delivered and update integration
        // fields from the new snapshot.
        session.updated_unix_ms = 30_000;
        session.tool_integration_mode = ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI.into();
        session.effective_tool_integration_mode =
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI.into();
        session.integration_warnings.clear();
        store.upsert_session(&session, None, None).await.unwrap();
        assert!(store.get_primer_delivered("session-1").await.unwrap());
        let loaded = store.get_session("session-1").await.unwrap().unwrap();
        assert_eq!(
            loaded.tool_integration_mode.as_known(),
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI)
        );
        assert_eq!(
            loaded.effective_tool_integration_mode.as_known(),
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI)
        );
        assert!(loaded.integration_warnings.is_empty());

        store
            .set_primer_delivered("session-1", false)
            .await
            .unwrap();
        assert!(!store.get_primer_delivered("session-1").await.unwrap());
        assert!(matches!(
            store.get_primer_delivered("missing").await,
            Err(StorageError::NotFound { .. })
        ));
        assert!(matches!(
            store.set_primer_delivered("missing", true).await,
            Err(StorageError::NotFound { .. })
        ));

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn session_rename_archive_and_delete() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        let session = seed_session(&store).await;
        let mut child = session.clone();
        child.session_id = "session-child".to_owned();
        child.parent_session_id = "session-1".to_owned();
        store.upsert_session(&child, None, None).await.unwrap();

        store.rename_session("session-1", "Renamed").await.unwrap();
        assert_eq!(
            store.get_session("session-1").await.unwrap().unwrap().title,
            "Renamed"
        );
        assert!(matches!(
            store.rename_session("missing", "x").await,
            Err(StorageError::NotFound { .. })
        ));

        store.set_session_archived("session-1", true).await.unwrap();
        assert!(
            store
                .get_session("session-1")
                .await
                .unwrap()
                .unwrap()
                .archived
        );
        assert!(
            store
                .list_sessions(true, false)
                .await
                .unwrap()
                .iter()
                .all(|s| s.session_id != "session-1")
        );
        assert!(
            store
                .list_sessions(true, true)
                .await
                .unwrap()
                .iter()
                .any(|s| s.session_id == "session-1")
        );

        // Upserting a live snapshot must not clear the archived flag.
        store.upsert_session(&session, None, None).await.unwrap();
        assert!(
            store
                .get_session("session-1")
                .await
                .unwrap()
                .unwrap()
                .archived
        );

        store.delete_session("session-1").await.unwrap();
        assert!(store.get_session("session-1").await.unwrap().is_none());
        let orphan = store.get_session("session-child").await.unwrap().unwrap();
        assert!(orphan.parent_session_id.is_empty());
        assert!(matches!(
            store.delete_session("session-1").await,
            Err(StorageError::NotFound { .. })
        ));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn session_store_round_trip_and_status_filtering() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        let session = seed_session(&store).await;

        assert_eq!(
            store.get_session("session-1").await.unwrap(),
            Some(session.clone())
        );
        assert_eq!(
            store.list_sessions(false, true).await.unwrap(),
            vec![session.clone()]
        );
        assert_eq!(
            store.list_sessions(true, true).await.unwrap(),
            vec![session.clone()]
        );

        store
            .update_session_status(
                "session-1",
                SessionStatus::SESSION_STATUS_COMPLETED,
                None,
                40_000,
                Some(40_000),
            )
            .await
            .unwrap();
        let stored = store.get_session("session-1").await.unwrap().unwrap();
        assert_eq!(stored.status, SessionStatus::SESSION_STATUS_COMPLETED);
        assert_eq!(stored.updated_unix_ms, 40_000);
        assert!(store.list_sessions(false, true).await.unwrap().is_empty());
        assert_eq!(store.list_sessions(true, true).await.unwrap().len(), 1);

        store
            .update_session_status(
                "session-1",
                SessionStatus::SESSION_STATUS_FAILED,
                Some("agent crashed"),
                41_000,
                Some(41_000),
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .get_session("session-1")
                .await
                .unwrap()
                .unwrap()
                .status,
            SessionStatus::SESSION_STATUS_FAILED
        );

        assert!(matches!(
            store
                .update_session_status(
                    "missing",
                    SessionStatus::SESSION_STATUS_STOPPED,
                    None,
                    1,
                    Some(1),
                )
                .await,
            Err(StorageError::NotFound { .. })
        ));

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn attachment_store_round_trip_and_ordered_bulk_lookup() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;

        let first = AttachmentRecord {
            attachment_id: "att_0199c0de-0000-7000-8000-000000000001".to_owned(),
            name: "image.png".to_owned(),
            mime_type: "image/png".to_owned(),
            size_bytes: 128,
            sha256: "a".repeat(64),
            storage_rel_path: "att_0199c0de-0000-7000-8000-000000000001.png".to_owned(),
            is_image: true,
            created_unix_ms: 1_000,
        };
        let second = AttachmentRecord {
            attachment_id: "att_0199c0de-0000-7000-8000-000000000002".to_owned(),
            name: "spec.pdf".to_owned(),
            mime_type: "application/pdf".to_owned(),
            size_bytes: 4_096,
            sha256: "b".repeat(64),
            storage_rel_path: "att_0199c0de-0000-7000-8000-000000000002.pdf".to_owned(),
            is_image: false,
            created_unix_ms: 2_000,
        };
        store.insert_attachment(&first).await.unwrap();
        store.insert_attachment(&second).await.unwrap();

        assert_eq!(
            store.get_attachment(&first.attachment_id).await.unwrap(),
            Some(first.clone())
        );
        assert_eq!(
            store
                .get_attachments(&[
                    second.attachment_id.clone(),
                    "att_missing".to_owned(),
                    first.attachment_id.clone(),
                ])
                .await
                .unwrap(),
            vec![second.clone(), first.clone()]
        );
        assert!(store.get_attachments(&[]).await.unwrap().is_empty());

        let mut duplicate = second.clone();
        duplicate.name = "duplicate.pdf".to_owned();
        assert!(
            store.insert_attachment(&duplicate).await.is_err(),
            "attachment ids are immutable"
        );
        let mut duplicate_path = second.clone();
        duplicate_path.attachment_id = "att_0199c0de-0000-7000-8000-000000000003".to_owned();
        assert!(
            store.insert_attachment(&duplicate_path).await.is_err(),
            "storage paths are unique"
        );

        let index: String = sqlx::query_scalar(
            "SELECT name FROM sqlite_master
             WHERE type = 'index' AND name = 'idx_attachments_created_unix_ms'",
        )
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert_eq!(index, "idx_attachments_created_unix_ms");

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn workspace_layout_crud_filtering_and_transactional_default_switch() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;

        let layout = |preset_id: &str, scope: &str, client_kind: &str, is_default: bool, at| {
            WorkspaceLayoutPreset {
                preset_id: preset_id.to_owned(),
                name: format!("Layout {preset_id}"),
                scope: scope.to_owned(),
                client_kind: client_kind.to_owned(),
                schema_version: 1,
                layout_json: format!(r#"{{"preset":"{preset_id}"}}"#),
                is_default,
                updated_unix_ms: at,
                ..Default::default()
            }
        };

        let first = layout("default", "global", "web", true, 1_000);
        store.save_workspace_layout(&first).await.unwrap();
        assert_eq!(
            store.list_workspace_layouts("", "").await.unwrap(),
            vec![first.clone()]
        );

        // Saving a sibling default in the same (scope, client_kind) clears the previous flag.
        let second = layout("review", "global", "web", true, 2_000);
        store.save_workspace_layout(&second).await.unwrap();
        let web = store.list_workspace_layouts("global", "web").await.unwrap();
        assert_eq!(web.len(), 2);
        assert_eq!(web[0].preset_id, "review");
        assert!(web[0].is_default);
        assert_eq!(web[1].preset_id, "default");
        assert!(!web[1].is_default);

        // Defaults in another scope or client kind are independent.
        let native = layout("native-default", "global", "native", true, 3_000);
        store.save_workspace_layout(&native).await.unwrap();
        let project = layout("project-default", "project:proj-1", "web", true, 4_000);
        store.save_workspace_layout(&project).await.unwrap();
        assert_eq!(
            store
                .list_workspace_layouts("global", "web")
                .await
                .unwrap()
                .iter()
                .filter(|preset| preset.is_default)
                .count(),
            1
        );
        assert!(
            store
                .list_workspace_layouts("global", "native")
                .await
                .unwrap()
                .iter()
                .any(|preset| preset.preset_id == "native-default" && preset.is_default)
        );

        // Upsert updates content without creating a duplicate; `is_default = false` leaves
        // the current default alone.
        let mut updated = second.clone();
        updated.name = "Review (updated)".to_owned();
        updated.layout_json = r#"{"preset":"review","v":2}"#.to_owned();
        updated.is_default = false;
        store.save_workspace_layout(&updated).await.unwrap();
        let web = store.list_workspace_layouts("global", "web").await.unwrap();
        assert_eq!(web.len(), 2);
        let review = web.iter().find(|p| p.preset_id == "review").unwrap();
        assert_eq!(review.name, "Review (updated)");
        assert_eq!(review.layout_json, updated.layout_json);
        assert!(!review.is_default);

        // Scoped and client-kind filters combine.
        let scoped = store
            .list_workspace_layouts("project:proj-1", "web")
            .await
            .unwrap();
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].preset_id, "project-default");

        // Delete is idempotent for callers that check the return value.
        assert!(
            store
                .delete_workspace_layout("project-default")
                .await
                .unwrap()
        );
        assert!(
            !store
                .delete_workspace_layout("project-default")
                .await
                .unwrap()
        );
        assert!(
            store
                .list_workspace_layouts("project:proj-1", "")
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store.list_workspace_layouts("", "native").await.unwrap(),
            vec![native]
        );

        // The migration survives close/reopen.
        store.close().await.unwrap();
        let reopened = SqliteStore::open(&db_path(&dir)).await.unwrap();
        assert_eq!(
            reopened.list_workspace_layouts("", "").await.unwrap().len(),
            3
        );
        reopened.close().await.unwrap();
    }

    #[tokio::test]
    async fn transcript_store_paginates_in_index_order() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        let session = seed_session(&store).await;

        for index in 1u64..=5 {
            store
                .append_transcript(&AcpUpdate {
                    session_id: session.session_id.clone(),
                    index,
                    kind: "agent_message_chunk".to_owned(),
                    update_json: format!(r#"{{"n":{index}}}"#),
                    acp_protocol_version: 1,
                    unix_ms: i64::try_from(index).unwrap() * 1_000,
                    ..Default::default()
                })
                .await
                .unwrap();
        }

        let first = store
            .list_transcript_after("session-1", 0, 2)
            .await
            .unwrap();
        assert_eq!(
            first
                .updates
                .iter()
                .map(|update| update.index)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(first.updates[0].acp_protocol_version, 1);
        assert_eq!(first.next_index, 2);
        assert!(first.has_more);

        let second = store
            .list_transcript_after("session-1", first.next_index, 2)
            .await
            .unwrap();
        assert_eq!(
            second
                .updates
                .iter()
                .map(|update| update.index)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        assert_eq!(second.next_index, 4);
        assert!(second.has_more);

        let third = store
            .list_transcript_after("session-1", second.next_index, 2)
            .await
            .unwrap();
        assert_eq!(third.updates.len(), 1);
        assert_eq!(third.next_index, 5);
        assert!(!third.has_more);

        let empty = store
            .list_transcript_after("session-1", 5, 10)
            .await
            .unwrap();
        assert!(empty.updates.is_empty());
        assert_eq!(empty.next_index, 5);
        assert!(!empty.has_more);

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn ask_store_round_trip_and_resolution() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        let session = seed_session(&store).await;

        let ask = AskRequest {
            ask_id: "ask-1".to_owned(),
            cluster_id: "local".to_owned(),
            session_id: session.session_id,
            question: "Allow the edit?".to_owned(),
            suggested_options: vec!["yes".to_owned(), "no".to_owned()],
            created_unix_ms: 50_000,
            resolved: false,
            kind: AskKind::ASK_KIND_PERMISSION.into(),
            options: vec![AskOption {
                option_id: "allow-once".to_owned(),
                label: "Allow once".to_owned(),
                permission_kind: PermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ONCE.into(),
                ..Default::default()
            }],
            acp_tool_call_json: r#"{"toolCallId":"tool-1"}"#.to_owned(),
            acp_schema_json: String::new(),
            ..Default::default()
        };
        store.insert_ask(&ask, true).await.unwrap();

        assert_eq!(store.list_pending_asks().await.unwrap(), vec![ask.clone()]);
        assert_eq!(store.get_ask("ask-1").await.unwrap(), Some(ask));

        let resolution = store
            .resolve_ask("ask-1", "", "allow-once", false, "web", 51_000)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resolution.ask_id, "ask-1");
        assert_eq!(resolution.selected_option_id, "allow-once");
        assert_eq!(resolution.resolved_unix_ms, 51_000);
        assert!(!resolution.cancelled);
        assert!(store.list_pending_asks().await.unwrap().is_empty());
        assert!(store.get_ask("ask-1").await.unwrap().unwrap().resolved);

        assert!(
            store
                .resolve_ask("missing", "", "", false, "web", 1)
                .await
                .unwrap()
                .is_none()
        );

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn message_store_returns_recent_window_oldest_first() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        let session = seed_session(&store).await;

        for (id, from, to, timestamp) in [
            ("message-1", "session-1", "session-2", 1_000),
            ("message-2", "session-2", "session-1", 2_000),
            ("message-3", "session-1", "session-3", 3_000),
        ] {
            store
                .insert_message(&AgentMessage {
                    message_id: id.to_owned(),
                    from_cluster_id: "local".to_owned(),
                    from_session_id: from.to_owned(),
                    to_cluster_id: "local".to_owned(),
                    to_session_id: to.to_owned(),
                    body: format!("body {id}"),
                    artifact_paths: vec![format!("/tmp/{id}")],
                    unix_ms: timestamp,
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        assert!(!session.session_id.is_empty());

        let messages = store.list_messages("session-1", 2).await.unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|message| message.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["message-2", "message-3"]
        );
        assert_eq!(messages[0].artifact_paths, vec!["/tmp/message-2"]);

        assert!(
            store
                .list_messages("session-1", 0)
                .await
                .unwrap()
                .is_empty()
        );

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn task_report_store_round_trip() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        let session = seed_session(&store).await;

        for (id, state, timestamp) in [("report-1", "progress", 1_000), ("report-2", "done", 2_000)]
        {
            store
                .insert_task_report(&TaskReport {
                    report_id: id.to_owned(),
                    cluster_id: "local".to_owned(),
                    session_id: session.session_id.clone(),
                    state: state.to_owned(),
                    summary: format!("summary {id}"),
                    artifact_paths: vec![format!("/tmp/{id}")],
                    unix_ms: timestamp,
                    ..Default::default()
                })
                .await
                .unwrap();
        }

        let reports = store.list_task_reports("session-1").await.unwrap();
        assert_eq!(
            reports
                .iter()
                .map(|report| report.report_id.as_str())
                .collect::<Vec<_>>(),
            vec!["report-1", "report-2"]
        );
        assert_eq!(reports[1].state, "done");
        assert!(store.list_task_reports("other").await.unwrap().is_empty());

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn usage_store_rolls_up_tokens_costs_and_cache_ratio() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;

        let turns = [
            usage_turn(
                "turn-1",
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                "profile-a",
                "m1",
                10,
                5,
                30,
                2,
                0.5,
                1_000,
            ),
            usage_turn(
                "turn-2",
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                "profile-a",
                "m1",
                20,
                10,
                10,
                0,
                0.25,
                2_000,
            ),
            usage_turn(
                "turn-3",
                AgentProvider::AGENT_PROVIDER_CODEX,
                "profile-a",
                "m2",
                100,
                50,
                0,
                0,
                1.0,
                3_000,
            ),
            usage_turn(
                "turn-4",
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                "profile-b",
                "m1",
                7,
                3,
                0,
                0,
                0.0,
                4_000,
            ),
            usage_turn(
                "out-of-range",
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                "profile-a",
                "m1",
                999,
                999,
                999,
                999,
                9.0,
                20_000,
            ),
        ];
        for turn in &turns {
            store.insert_usage_turn(turn).await.unwrap();
        }
        // Idempotent upsert must not duplicate the row.
        store.insert_usage_turn(&turns[0]).await.unwrap();

        let summary = store.summarize_usage(0, 10_000, None).await.unwrap();
        assert_eq!(summary.rows.len(), 3);
        assert_eq!(
            summary.rows.iter().map(|row| row.input_tokens).sum::<u64>(),
            137
        );
        assert!((summary.total_estimated_api_usd - 1.75).abs() < f64::EPSILON);
        assert!((summary.avg_cache_hit_ratio - 40.0 / 177.0).abs() < 1e-12);

        let filtered = store
            .summarize_usage(0, 10_000, Some("profile-a"))
            .await
            .unwrap();
        assert_eq!(filtered.rows.len(), 2);
        assert_eq!(
            filtered
                .rows
                .iter()
                .map(|row| row.input_tokens)
                .sum::<u64>(),
            130
        );
        assert!((filtered.total_estimated_api_usd - 1.75).abs() < f64::EPSILON);
        assert_eq!(filtered.rows[0].profile_id, "profile-a");

        let empty = store.summarize_usage(100_000, 200_000, None).await.unwrap();
        assert!(empty.rows.is_empty());
        assert_eq!(empty.total_estimated_api_usd, 0.0);
        assert_eq!(empty.avg_cache_hit_ratio, 0.0);

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn migrates_v1_database_with_existing_projects_and_sessions() {
        let dir = TempDir::new().unwrap();
        let path = db_path(&dir);
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();

        // Simulate a database created at schema version 0001 before migrations 0002 and 0003.
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let v1_migrations_dir = dir.path().join("v1_migrations");
        tokio::fs::create_dir_all(&v1_migrations_dir).await.unwrap();
        tokio::fs::write(
            v1_migrations_dir.join("0001_initial.sql"),
            include_str!("../migrations/0001_initial.sql"),
        )
        .await
        .unwrap();
        let v1_migrator = sqlx::migrate::Migrator::new(v1_migrations_dir)
            .await
            .unwrap();
        v1_migrator.run(&pool).await.unwrap();

        sqlx::query(
            "INSERT INTO clusters (cluster_id, display_name, os, arch, created_unix_ms, updated_unix_ms)
             VALUES ('local', 'Local box', 'linux', 'x86_64', 100, 100)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO projects (
                project_id, cluster_id, name, repo_root, default_runtime,
                share_rust_build_cache, created_unix_ms, updated_unix_ms
             ) VALUES ('p1', 'local', 'soramux', '/tmp/soramux', 'RUNTIME_KIND_HOST', 0, 500, 600)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO account_profiles (
                profile_id, cluster_id, name, provider, isolated_config_dir,
                extra_env_json, auth_ready, created_unix_ms, updated_unix_ms
             ) VALUES ('prof1', 'local', 'default', 'AGENT_PROVIDER_CLAUDE_CODE', '/tmp/prof1', '{}', 1, 500, 500)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (
                session_id, cluster_id, title, provider, profile_id, runtime_kind,
                container_id, project_id, working_dir, git_branch, is_worktree, status,
                parent_session_id, created_unix_ms, updated_unix_ms, transport,
                acp_session_id, current_mode_id, acp_init_json
             ) VALUES (
                's1', 'local', 'legacy', 'AGENT_PROVIDER_CLAUDE_CODE', 'prof1', 'RUNTIME_KIND_HOST',
                NULL, 'p1', '/tmp/soramux', 'main', 0, 'SESSION_STATUS_IDLE',
                NULL, 1000, 42000, 'AGENT_TRANSPORT_ACP',
                'acp-1', 'default', '{}'
             )",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        // Opening via SqliteStore applies migrations 0002 + 0003 and preserves legacy data.
        let store = SqliteStore::open(&path).await.unwrap();
        let project = store.get_project("p1").await.unwrap().unwrap();
        assert_eq!(project.last_used_unix_ms, 600);
        assert_eq!(project.cluster_display_name, "Local box");

        let session = store.get_session("s1").await.unwrap().unwrap();
        assert!(session.model_id.is_empty());
        assert!(session.reasoning_effort.is_empty());
        assert_eq!(session.provider_id, "claude_code");

        store.close().await.unwrap();
    }

    #[expect(
        clippy::too_many_lines,
        reason = "builds a v9 fixture, applies migration 0010, and asserts every backfilled default"
    )]
    #[tokio::test]
    async fn migration_0010_applies_to_existing_schema_and_backfills_defaults() {
        let dir = TempDir::new().unwrap();
        let path = db_path(&dir);
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();

        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let migrations_dir = dir.path().join("v9_migrations");
        tokio::fs::create_dir_all(&migrations_dir).await.unwrap();
        for (name, sql) in [
            (
                "0001_initial.sql",
                include_str!("../migrations/0001_initial.sql"),
            ),
            (
                "0002_project_last_used.sql",
                include_str!("../migrations/0002_project_last_used.sql"),
            ),
            (
                "0003_session_model_effort.sql",
                include_str!("../migrations/0003_session_model_effort.sql"),
            ),
            (
                "0004_provider_id_and_terminal_sessions.sql",
                include_str!("../migrations/0004_provider_id_and_terminal_sessions.sql"),
            ),
            (
                "0005_attachments.sql",
                include_str!("../migrations/0005_attachments.sql"),
            ),
            (
                "0006_provider_instances_and_account_config.sql",
                include_str!("../migrations/0006_provider_instances_and_account_config.sql"),
            ),
            (
                "0007_orchestration_runtime_mode.sql",
                include_str!("../migrations/0007_orchestration_runtime_mode.sql"),
            ),
            (
                "0008_session_archive.sql",
                include_str!("../migrations/0008_session_archive.sql"),
            ),
            (
                "0009_workspace_layouts.sql",
                include_str!("../migrations/0009_workspace_layouts.sql"),
            ),
        ] {
            tokio::fs::write(migrations_dir.join(name), sql)
                .await
                .unwrap();
        }
        let v9_migrator = sqlx::migrate::Migrator::new(migrations_dir).await.unwrap();
        v9_migrator.run(&pool).await.unwrap();

        sqlx::query(
            "INSERT INTO clusters (cluster_id, display_name, os, arch, created_unix_ms, updated_unix_ms)
             VALUES ('local', 'Local box', 'linux', 'x86_64', 100, 100)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO projects (
                project_id, cluster_id, name, repo_root, default_runtime,
                share_rust_build_cache, created_unix_ms, updated_unix_ms
             ) VALUES ('p1', 'local', 'soramux', '/tmp/soramux', 'RUNTIME_KIND_HOST', 0, 500, 600)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO account_profiles (
                profile_id, cluster_id, name, provider, isolated_config_dir,
                extra_env_json, auth_ready, created_unix_ms, updated_unix_ms
             ) VALUES ('prof1', 'local', 'default', 'AGENT_PROVIDER_CLAUDE_CODE', '/tmp/prof1', '{}', 1, 500, 500)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (
                session_id, cluster_id, title, provider, profile_id, runtime_kind,
                container_id, project_id, working_dir, git_branch, is_worktree, status,
                parent_session_id, created_unix_ms, updated_unix_ms, transport,
                acp_session_id, current_mode_id, acp_init_json
             ) VALUES (
                's1', 'local', 'legacy', 'AGENT_PROVIDER_CLAUDE_CODE', 'prof1', 'RUNTIME_KIND_HOST',
                NULL, 'p1', '/tmp/soramux', 'main', 0, 'SESSION_STATUS_IDLE',
                NULL, 1000, 42000, 'AGENT_TRANSPORT_ACP',
                'acp-1', 'default', '{}'
             )",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let store = SqliteStore::open(&path).await.unwrap();
        let profile = store.get_profile("prof1").await.unwrap().unwrap();
        assert_eq!(
            profile.tool_integration_mode.as_known(),
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED)
        );
        assert_eq!(
            profile.mcp_surface.as_known(),
            Some(McpSurface::MCP_SURFACE_UNSPECIFIED)
        );
        let session = store.get_session("s1").await.unwrap().unwrap();
        assert_eq!(
            session.tool_integration_mode.as_known(),
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED)
        );
        assert_eq!(
            session.effective_tool_integration_mode.as_known(),
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED)
        );
        assert!(session.integration_warnings.is_empty());
        assert!(!store.get_primer_delivered("s1").await.unwrap());

        let version_ten: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = 10")
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(version_ten, 1);

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn migrates_v3_database_with_all_session_foreign_keys_intact() {
        let dir = TempDir::new().unwrap();
        let path = seed_v3_database(&dir, true).await;
        {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(
                    SqliteConnectOptions::new()
                        .filename(&path)
                        .foreign_keys(true),
                )
                .await
                .unwrap();
            seed_v3_rows(&pool, false).await;
            pool.close().await;
        }

        let store = SqliteStore::open(&path).await.unwrap();

        // Every row in all five FK-referencing tables survived the rebuild.
        let sessions = store.list_sessions(true, true).await.unwrap();
        assert_eq!(
            sessions
                .iter()
                .map(|session| session.session_id.as_str())
                .collect::<Vec<_>>(),
            vec!["legacy-custom", "child", "parent"]
        );
        let parent = store.get_session("parent").await.unwrap().unwrap();
        let child = store.get_session("child").await.unwrap().unwrap();
        let legacy_custom = store.get_session("legacy-custom").await.unwrap().unwrap();
        assert_eq!(parent.provider_id, "claude_code");
        assert_eq!(child.provider_id, "codex");
        assert_eq!(legacy_custom.provider_id, "");
        assert_eq!(parent.profile_id, "prof1");
        assert_eq!(child.parent_session_id, "parent");
        assert_eq!(parent.model_id, "opus");
        assert_eq!(parent.reasoning_effort, "high");

        let worktree = store
            .get_worktree_by_path("/tmp/soramux/.worktree/child")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(worktree.bound_session_id.as_deref(), Some("child"));
        assert_eq!(
            store
                .list_transcript_after("parent", 0, 10)
                .await
                .unwrap()
                .updates
                .len(),
            1
        );
        assert!(
            store
                .get_ask("ask1")
                .await
                .unwrap()
                .is_some_and(|ask| ask.session_id == "child")
        );
        assert!(
            store
                .list_task_reports("child")
                .await
                .unwrap()
                .iter()
                .any(|report| report.report_id == "report1")
        );

        // Foreign keys are enforced on the pool and integrity holds for the rebuilt schema.
        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(foreign_keys, 1);
        let violations = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&store.pool)
            .await
            .unwrap();
        assert!(violations.is_empty());
        assert!(
            store
                .get_ask("ask1")
                .await
                .unwrap()
                .is_some_and(|ask| ask.session_id == "child"),
            "rebuild must not rewrite child references"
        );
        // Deleting a referenced session still fails on the pool.
        assert!(
            sqlx::query("DELETE FROM sessions WHERE session_id = 'child'")
                .execute(&store.pool)
                .await
                .is_err(),
            "foreign keys must remain enforced after the rebuild"
        );

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn migration_0004_aborts_on_foreign_key_violation_and_records_no_version() {
        let dir = TempDir::new().unwrap();
        let path = seed_v3_database(&dir, false).await;
        {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(
                    SqliteConnectOptions::new()
                        .filename(&path)
                        .foreign_keys(false),
                )
                .await
                .unwrap();
            seed_v3_rows(&pool, true).await;
            pool.close().await;
        }

        let error = SqliteStore::open(&path).await.expect_err(
            "an orphaned foreign key seeded with enforcement off must abort migration 0004",
        );
        assert!(
            matches!(error, StorageError::Migrate(_)),
            "expected a migration error, got {error:?}"
        );

        let mut conn = raw_connect(&path).await;
        let version_four: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE version = 4")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(version_four, 0);
        let applied: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(applied, 3);
        let rollback_journal: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE name = '_fk_guard_0004'")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert_eq!(
            rollback_journal, 0,
            "the failed rebuild must be rolled back"
        );
        let sessions_sql: String =
            sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name = 'sessions'")
                .fetch_one(&mut conn)
                .await
                .unwrap();
        assert!(
            !sessions_sql.contains("provider_id"),
            "a failed migration must leave the v3 sessions table untouched"
        );
        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(foreign_keys, 1);
        conn.close().await.unwrap();

        // A store can never be opened on top of a database with migration 0004 failed, so no
        // pooled connection with `foreign_keys = 0` can ever be handed out.
        assert!(
            SqliteStore::open(&path).await.is_err(),
            "reopening must fail while the FK violation persists"
        );
    }

    #[tokio::test]
    async fn session_round_trips_provider_id_and_null_profile_id() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        seed_project_and_profile(&store).await;

        let mut session = sample_session();
        session.provider_id = "claude_code".to_owned();
        store.upsert_session(&session, None, None).await.unwrap();
        let stored = store.get_session("session-1").await.unwrap().unwrap();
        assert_eq!(stored.provider_id, "claude_code");
        assert_eq!(stored.profile_id, "profile-1");
        let raw_profile_id: Option<String> =
            sqlx::query_scalar("SELECT profile_id FROM sessions WHERE session_id = 'session-1'")
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(raw_profile_id.as_deref(), Some("profile-1"));

        // A standalone Terminal session has no profile and no provider row.
        let terminal = Session {
            session_id: "terminal-1".to_owned(),
            provider_id: "terminal".to_owned(),
            profile_id: String::new(),
            transport: AgentTransport::AGENT_TRANSPORT_TERMINAL.into(),
            ..sample_session()
        };
        store.upsert_session(&terminal, None, None).await.unwrap();
        let stored = store.get_session("terminal-1").await.unwrap().unwrap();
        assert_eq!(stored.profile_id, "");
        assert_eq!(stored.provider_id, "terminal");
        assert_eq!(stored.transport, AgentTransport::AGENT_TRANSPORT_TERMINAL);
        let raw_profile_id: Option<String> =
            sqlx::query_scalar("SELECT profile_id FROM sessions WHERE session_id = 'terminal-1'")
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(
            raw_profile_id, None,
            "empty profile_id must persist as NULL"
        );

        // Switching a session between profiles and NULL round-trips both ways.
        let mut reopened = terminal.clone();
        reopened.profile_id = "profile-1".to_owned();
        store.upsert_session(&reopened, None, None).await.unwrap();
        assert_eq!(
            store
                .get_session("terminal-1")
                .await
                .unwrap()
                .unwrap()
                .profile_id,
            "profile-1"
        );
        store.upsert_session(&terminal, None, None).await.unwrap();
        assert_eq!(
            store
                .get_session("terminal-1")
                .await
                .unwrap()
                .unwrap()
                .profile_id,
            ""
        );

        store.close().await.unwrap();
    }

    fn sample_custom_agent(slug: &str) -> CustomAgentConfig {
        let mut env = std::collections::BTreeMap::new();
        env.insert("AGENT_MODE".to_owned(), "acp".to_owned());
        CustomAgentConfig {
            slug: slug.to_owned(),
            display_name: "Internal ACP Agent".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_ACP,
            command: vec!["/usr/local/bin/my-agent".to_owned(), "--acp".to_owned()],
            env,
            config_dir_env: Some("MY_AGENT_HOME".to_owned()),
            from_config_file: false,
            tool_integration_mode: None,
            mcp_surface: None,
            skill_dir: None,
        }
    }

    fn sample_installed_adapter() -> InstalledAdapterRecord {
        InstalledAdapterRecord {
            agent_id: "claude_code".to_owned(),
            provider_id: "claude_code".to_owned(),
            display_name: "Claude Code".to_owned(),
            version: "0.114.0".to_owned(),
            distribution_kind: AdapterDistributionKind::Npx,
            target: "npm".to_owned(),
            entry_rel_path: "claude_code/0.114.0/npm/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js".to_owned(),
            args: vec!["--experimental-v2".to_owned()],
            env: std::collections::BTreeMap::from([(
                "NO_BROWSER".to_owned(),
                "1".to_owned(),
            )]),
            sha256: Some("0".repeat(64)),
            installed_unix_ms: 1_700_000_000_000,
        }
    }

    #[tokio::test]
    async fn custom_agent_store_crud_round_trip() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;

        assert!(store.list_custom_agents().await.unwrap().is_empty());

        let agent = sample_custom_agent("internal");
        store.upsert_custom_agent(&agent, 1_000).await.unwrap();
        assert_eq!(
            store.list_custom_agents().await.unwrap(),
            vec![agent.clone()]
        );
        let created_unix_ms: i64 =
            sqlx::query_scalar("SELECT created_unix_ms FROM custom_agents WHERE slug = 'internal'")
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(created_unix_ms, 1_000);

        // Upsert updates mutable fields but preserves `created_unix_ms`.
        let mut updated = agent.clone();
        updated.display_name = "Renamed agent".to_owned();
        updated.transport = AgentTransport::AGENT_TRANSPORT_TERMINAL;
        updated.command = vec!["/bin/bash".to_owned()];
        updated.config_dir_env = None;
        updated.env.clear();
        store.upsert_custom_agent(&updated, 2_000).await.unwrap();
        assert_eq!(
            store.list_custom_agents().await.unwrap(),
            vec![updated.clone()]
        );
        let (created_unix_ms, updated_unix_ms): (i64, i64) = sqlx::query_as(
            "SELECT created_unix_ms, updated_unix_ms FROM custom_agents WHERE slug = 'internal'",
        )
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert_eq!(created_unix_ms, 1_000);
        assert_eq!(updated_unix_ms, 2_000);
        let config_dir_env: Option<String> =
            sqlx::query_scalar("SELECT config_dir_env FROM custom_agents WHERE slug = 'internal'")
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(config_dir_env, None);

        let second = sample_custom_agent("another");
        store.upsert_custom_agent(&second, 3_000).await.unwrap();
        assert_eq!(
            store
                .list_custom_agents()
                .await
                .unwrap()
                .iter()
                .map(|agent| agent.slug.as_str())
                .collect::<Vec<_>>(),
            vec!["another", "internal"]
        );

        assert!(store.remove_custom_agent("internal").await.unwrap());
        assert!(!store.remove_custom_agent("internal").await.unwrap());
        assert_eq!(store.list_custom_agents().await.unwrap(), vec![second]);

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn installed_adapter_store_crud_round_trip() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;

        assert!(store.list_installed_adapters().await.unwrap().is_empty());

        let adapter = sample_installed_adapter();
        store.upsert_installed_adapter(&adapter).await.unwrap();
        assert_eq!(
            store.list_installed_adapters().await.unwrap(),
            vec![adapter.clone()]
        );

        let mut upgraded = adapter.clone();
        upgraded.version = "0.115.0".to_owned();
        upgraded.entry_rel_path =
            "claude_code/0.115.0/npm/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"
                .to_owned();
        upgraded.installed_unix_ms = 1_700_000_100_000;
        store.upsert_installed_adapter(&upgraded).await.unwrap();
        let stored = store.list_installed_adapters().await.unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!(
            stored
                .iter()
                .map(|a| a.version.as_str())
                .collect::<Vec<_>>(),
            vec!["0.114.0", "0.115.0"]
        );

        // Same `(agent_id, version, target)` key replaces instead of duplicating.
        let mut replaced = adapter.clone();
        replaced.sha256 = None;
        replaced.installed_unix_ms = 1_700_000_200_000;
        store.upsert_installed_adapter(&replaced).await.unwrap();
        let stored = store.list_installed_adapters().await.unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].sha256, None);
        assert_eq!(stored[0].installed_unix_ms, 1_700_000_200_000);

        assert!(
            store
                .remove_installed_adapter("claude_code", "0.114.0", "npm")
                .await
                .unwrap()
        );
        assert!(
            !store
                .remove_installed_adapter("claude_code", "0.114.0", "npm")
                .await
                .unwrap()
        );
        assert_eq!(
            store.list_installed_adapters().await.unwrap(),
            vec![upgraded]
        );

        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn agent_config_store_rejects_invalid_identifiers_and_paths() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;

        for bad_slug in [
            "",
            ".",
            "..",
            "Upper",
            "has space",
            "has/slash",
            "has:colon",
            &"a".repeat(MAX_IDENTIFIER_SEGMENT_LEN + 1),
        ] {
            let mut agent = sample_custom_agent(bad_slug);
            agent.slug = bad_slug.to_owned();
            assert!(
                matches!(
                    store.upsert_custom_agent(&agent, 1).await,
                    Err(StorageError::Core(
                        soramux_core::CoreError::InvalidId { .. }
                    ))
                ),
                "slug `{bad_slug}` must be rejected"
            );
            assert!(matches!(
                store.remove_custom_agent(bad_slug).await,
                Err(StorageError::Core(
                    soramux_core::CoreError::InvalidId { .. }
                ))
            ));
        }
        assert!(store.list_custom_agents().await.unwrap().is_empty());

        // Empty display names, commands, and UNSPECIFIED transports are rejected too.
        let mut agent = sample_custom_agent("valid");
        agent.display_name = "  ".to_owned();
        assert!(store.upsert_custom_agent(&agent, 1).await.is_err());
        let mut agent = sample_custom_agent("valid");
        agent.command.clear();
        assert!(store.upsert_custom_agent(&agent, 1).await.is_err());
        let mut agent = sample_custom_agent("valid");
        agent.transport = AgentTransport::AGENT_TRANSPORT_UNSPECIFIED;
        assert!(store.upsert_custom_agent(&agent, 1).await.is_err());
        assert!(store.list_custom_agents().await.unwrap().is_empty());

        for (agent_id, version, target) in [
            ("../escape", "1.0.0", "npm"),
            ("claude_code", "../1.0.0", "npm"),
            ("claude_code", "1.0.0", "x86_64/../.."),
            ("CLAUDE", "1.0.0", "npm"),
        ] {
            let mut adapter = sample_installed_adapter();
            adapter.agent_id = agent_id.to_owned();
            adapter.version = version.to_owned();
            adapter.target = target.to_owned();
            assert!(
                store.upsert_installed_adapter(&adapter).await.is_err(),
                "adapter key ({agent_id}, {version}, {target}) must be rejected"
            );
        }
        let mut adapter = sample_installed_adapter();
        adapter.entry_rel_path = "/etc/passwd".to_owned();
        assert!(store.upsert_installed_adapter(&adapter).await.is_err());
        let mut adapter = sample_installed_adapter();
        adapter.entry_rel_path = "claude_code/../../escape".to_owned();
        assert!(store.upsert_installed_adapter(&adapter).await.is_err());
        let mut adapter = sample_installed_adapter();
        adapter.provider_id = "custom:internal".to_owned();
        assert!(store.upsert_installed_adapter(&adapter).await.is_err());
        let mut adapter = sample_installed_adapter();
        adapter.provider_id = "not-a-provider".to_owned();
        assert!(store.upsert_installed_adapter(&adapter).await.is_err());
        assert!(store.list_installed_adapters().await.unwrap().is_empty());

        // A registry adapter with an empty target (uv/npx installs) is accepted.
        let mut adapter = sample_installed_adapter();
        adapter.agent_id = "goose".to_owned();
        adapter.provider_id = "registry:goose".to_owned();
        adapter.target = String::new();
        store.upsert_installed_adapter(&adapter).await.unwrap();
        assert_eq!(
            store.list_installed_adapters().await.unwrap(),
            vec![adapter]
        );

        store.close().await.unwrap();
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "usage fixture mirrors the SQL columns"
    )]
    fn usage_turn(
        usage_turn_id: &str,
        provider: AgentProvider,
        profile_id: &str,
        model: &str,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        estimated_api_usd: f64,
        timestamp_unix_ms: i64,
    ) -> UsageTurnRecord {
        UsageTurnRecord {
            usage_turn_id: usage_turn_id.to_owned(),
            provider,
            profile_id: profile_id.to_owned(),
            model: model.to_owned(),
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            estimated_api_usd,
            timestamp_unix_ms,
            source_path: None,
        }
    }

    fn sample_task(task_id: &str, client_request_id: &str, state: TaskWorkState) -> DelegatedTask {
        DelegatedTask {
            task_id: task_id.to_owned(),
            cluster_id: "local".to_owned(),
            parent_session_id: "session-1".to_owned(),
            child_session_id: format!("child-{task_id}"),
            client_request_id: client_request_id.to_owned(),
            role: "review".to_owned(),
            title: format!("task {task_id}"),
            isolation: TaskIsolation::TASK_ISOLATION_WORKTREE.into(),
            work_state: state.into(),
            summary: String::new(),
            artifact_paths: vec!["docs/a.md".to_owned()],
            delivered: false,
            created_unix_ms: 1_000,
            updated_unix_ms: 1_000,
            completed_unix_ms: 0,
            provider_id: "codex".to_owned(),
            model_id: "gpt-6".to_owned(),
            reasoning_effort: "high".to_owned(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn runtime_mode_and_short_badge_round_trip() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;
        let session = seed_session(&store).await;
        let loaded = store
            .get_session(&session.session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            loaded.runtime_mode.as_known(),
            Some(RuntimeMode::RUNTIME_MODE_AUTO)
        );
        let profile = store.get_profile("profile-1").await.unwrap().unwrap();
        assert_eq!(profile.short_badge, "CW");

        let mut cleared = profile.clone();
        cleared.short_badge = String::new();
        store.upsert_profile(&cleared, 3_000).await.unwrap();
        let profile = store.get_profile("profile-1").await.unwrap().unwrap();
        assert_eq!(profile.short_badge, "");
    }

    #[tokio::test]
    async fn delegated_tasks_round_trip_and_filter() {
        let dir = TempDir::new().unwrap();
        let store = open_store(&dir).await;

        let working = sample_task("t1", "req-1", TaskWorkState::TASK_WORK_STATE_WORKING);
        let mut done = sample_task("t2", "", TaskWorkState::TASK_WORK_STATE_RESULT_AVAILABLE);
        done.created_unix_ms = 2_000;
        done.summary = "all green".to_owned();
        done.completed_unix_ms = 2_500;
        store.upsert_delegated_task(&working).await.unwrap();
        store.upsert_delegated_task(&done).await.unwrap();

        assert_eq!(
            store.get_delegated_task("t1").await.unwrap().as_ref(),
            Some(&working)
        );
        assert_eq!(
            store
                .get_delegated_task_by_client_request("session-1", "req-1")
                .await
                .unwrap()
                .map(|t| t.task_id),
            Some("t1".to_owned())
        );
        assert!(
            store
                .get_delegated_task_by_client_request("session-1", "")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .get_delegated_task_by_child("child-t2")
                .await
                .unwrap()
                .map(|t| t.summary),
            Some("all green".to_owned())
        );

        let active = store
            .list_delegated_tasks("session-1", false)
            .await
            .unwrap();
        assert_eq!(
            active
                .iter()
                .map(|t| t.task_id.as_str())
                .collect::<Vec<_>>(),
            ["t1"]
        );
        let all = store.list_delegated_tasks("session-1", true).await.unwrap();
        assert_eq!(
            all.iter().map(|t| t.task_id.as_str()).collect::<Vec<_>>(),
            ["t1", "t2"]
        );

        assert!(
            store
                .mark_delegated_task_delivered("t2", 3_000)
                .await
                .unwrap()
        );
        assert!(
            !store
                .mark_delegated_task_delivered("t2", 4_000)
                .await
                .unwrap()
        );
        let delivered = store.get_delegated_task("t2").await.unwrap().unwrap();
        assert!(delivered.delivered);
        assert_eq!(delivered.updated_unix_ms, 3_000);

        // client_request_id is unique per parent.
        let duplicate = sample_task("t3", "req-1", TaskWorkState::TASK_WORK_STATE_WORKING);
        assert!(store.upsert_delegated_task(&duplicate).await.is_err());
        // ...but not across parents.
        let mut other_parent = duplicate.clone();
        other_parent.parent_session_id = "session-2".to_owned();
        store.upsert_delegated_task(&other_parent).await.unwrap();
    }
}
