//! SQLite viewed-file tracking for multi-scope diff review (ADR 0016).

use soramux_core::proto::ViewedFileRecord;
use sqlx::Row as _;

use crate::{SqliteStore, StorageError};

impl SqliteStore {
    /// Marks `path` as viewed at `content_hash` for `session_id` (upserting any previous record).
    ///
    /// # Errors
    /// - [`StorageError::InvalidData`] if `session_id`, `path`, or `content_hash` is empty or
    ///   contains NUL bytes.
    /// - [`StorageError::NotFound`] if `session_id` does not exist in `sessions`.
    /// - [`StorageError::Sqlx`] on database failures.
    pub async fn set_file_viewed(
        &self,
        session_id: &str,
        path: &str,
        content_hash: &str,
        viewed_unix_ms: i64,
    ) -> Result<ViewedFileRecord, StorageError> {
        let session_id = session_id.trim();
        let path = path.trim();
        let content_hash = content_hash.trim();
        if session_id.is_empty() {
            return Err(StorageError::InvalidData(
                "session_id is required".to_owned(),
            ));
        }
        if path.is_empty() || path.contains('\0') {
            return Err(StorageError::InvalidData(
                "path must be non-empty and must not contain NUL bytes".to_owned(),
            ));
        }
        if content_hash.is_empty() || content_hash.contains('\0') {
            return Err(StorageError::InvalidData(
                "content_hash must be non-empty and must not contain NUL bytes".to_owned(),
            ));
        }

        let result = sqlx::query(
            "INSERT INTO session_viewed_files (session_id, path, content_hash, viewed_unix_ms)
             VALUES (?, ?, ?, ?)
             ON CONFLICT (session_id, path) DO UPDATE SET
                 content_hash = excluded.content_hash,
                 viewed_unix_ms = excluded.viewed_unix_ms",
        )
        .bind(session_id)
        .bind(path)
        .bind(content_hash)
        .bind(viewed_unix_ms)
        .execute(&self.pool)
        .await;

        if let Err(err) = result {
            if let sqlx::Error::Database(ref db_err) = err
                && db_err.is_foreign_key_violation()
            {
                return Err(StorageError::NotFound {
                    entity: "session",
                    id: session_id.to_owned(),
                });
            }
            return Err(StorageError::Sqlx(err));
        }

        Ok(ViewedFileRecord {
            path: path.to_owned(),
            content_hash: content_hash.to_owned(),
            viewed_unix_ms,
            ..Default::default()
        })
    }

    /// Removes the viewed-file record for `(session_id, path)`.
    ///
    /// Returns `true` when an existing row was deleted, or `false` if none was present.
    ///
    /// # Errors
    /// - [`StorageError::InvalidData`] if `session_id` or `path` is empty.
    /// - [`StorageError::Sqlx`] on database failures.
    pub async fn remove_file_viewed(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<bool, StorageError> {
        let session_id = session_id.trim();
        let path = path.trim();
        if session_id.is_empty() {
            return Err(StorageError::InvalidData(
                "session_id is required".to_owned(),
            ));
        }
        if path.is_empty() || path.contains('\0') {
            return Err(StorageError::InvalidData(
                "path must be non-empty and must not contain NUL bytes".to_owned(),
            ));
        }

        let result = sqlx::query(
            "DELETE FROM session_viewed_files
             WHERE session_id = ? AND path = ?",
        )
        .bind(session_id)
        .bind(path)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected() > 0)
    }

    /// Lists all viewed-file records for `session_id`, ordered by `path`.
    ///
    /// # Errors
    /// - [`StorageError::InvalidData`] if `session_id` is empty.
    /// - [`StorageError::Sqlx`] on database failures.
    pub async fn list_viewed_files(
        &self,
        session_id: &str,
    ) -> Result<Vec<ViewedFileRecord>, StorageError> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Err(StorageError::InvalidData(
                "session_id is required".to_owned(),
            ));
        }

        let rows = sqlx::query(
            "SELECT path, content_hash, viewed_unix_ms
             FROM session_viewed_files
             WHERE session_id = ?
             ORDER BY path ASC",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;

        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            records.push(ViewedFileRecord {
                path: row.try_get::<String, _>("path")?,
                content_hash: row.try_get::<String, _>("content_hash")?,
                viewed_unix_ms: row.try_get::<i64, _>("viewed_unix_ms")?,
                ..Default::default()
            });
        }
        Ok(records)
    }
}

#[cfg(test)]
mod tests {
    use soramux_core::proto::{
        AccountProfile, AgentProvider, AgentTransport, ClusterRef, McpSurface, Project,
        RuntimeKind, RuntimeMode, Session, SessionStatus, ToolIntegrationMode,
    };
    use soramux_core::storage::{
        AccountStore as _, ClusterRecord, ClusterStore as _, ProjectStore as _, SessionStore as _,
    };
    use tempfile::TempDir;

    use crate::{SqliteStore, StorageError};

    async fn seed_store_with_session(dir: &TempDir, session_id: &str) -> SqliteStore {
        let store = SqliteStore::open(&dir.path().join("soramux.db"))
            .await
            .unwrap();
        store
            .upsert_cluster(&ClusterRecord {
                cluster_ref: ClusterRef {
                    cluster_id: "local".to_owned(),
                    display_name: "Local".to_owned(),
                    os: "linux".to_owned(),
                    arch: "x86_64".to_owned(),
                    ..Default::default()
                },
                daemon_version: Some("0.2.0".to_owned()),
                created_unix_ms: 1_000,
                updated_unix_ms: 1_000,
            })
            .await
            .unwrap();
        store
            .upsert_project(
                &Project {
                    project_id: "proj-1".to_owned(),
                    cluster_id: "local".to_owned(),
                    name: "soramux".to_owned(),
                    repo_root: "/tmp/soramux".to_owned(),
                    default_runtime: RuntimeKind::RUNTIME_KIND_HOST.into(),
                    ..Default::default()
                },
                None,
                1_000,
            )
            .await
            .unwrap();
        store
            .upsert_profile(
                &AccountProfile {
                    profile_id: "prof-1".to_owned(),
                    cluster_id: "local".to_owned(),
                    name: "default".to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                    provider_id: "claude_code".to_owned(),
                    isolated_config_dir: "/tmp/prof-1".to_owned(),
                    enabled: true,
                    tool_integration_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID.into(),
                    mcp_surface: McpSurface::MCP_SURFACE_CORE.into(),
                    ..Default::default()
                },
                1_000,
            )
            .await
            .unwrap();
        store
            .upsert_session(
                &Session {
                    session_id: session_id.to_owned(),
                    cluster_id: "local".to_owned(),
                    title: "Review PR".to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                    provider_id: "claude_code".to_owned(),
                    profile_id: "prof-1".to_owned(),
                    runtime_kind: RuntimeKind::RUNTIME_KIND_HOST.into(),
                    project_id: "proj-1".to_owned(),
                    working_dir: "/tmp/soramux/.worktree/review".to_owned(),
                    git_branch: "feat/review".to_owned(),
                    is_worktree: true,
                    status: SessionStatus::SESSION_STATUS_RUNNING.into(),
                    transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                    runtime_mode: RuntimeMode::RUNTIME_MODE_AUTO.into(),
                    tool_integration_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID.into(),
                    effective_tool_integration_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP
                        .into(),
                    created_unix_ms: 10_000,
                    updated_unix_ms: 10_000,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        store
    }

    #[tokio::test]
    async fn upserts_lists_removes_and_cascades_viewed_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = seed_store_with_session(&dir, "sess-viewed-1").await;

        assert_eq!(
            store.list_viewed_files("sess-viewed-1").await.unwrap(),
            Vec::new()
        );

        let r1 = store
            .set_file_viewed("sess-viewed-1", "src/z.rs", "sha-v1", 100)
            .await
            .unwrap();
        assert_eq!(r1.path, "src/z.rs");
        assert_eq!(r1.content_hash, "sha-v1");
        assert_eq!(r1.viewed_unix_ms, 100);

        store
            .set_file_viewed("sess-viewed-1", "src/a.rs", "sha-a1", 200)
            .await
            .unwrap();

        let listed = store.list_viewed_files("sess-viewed-1").await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].path, "src/a.rs");
        assert_eq!(listed[1].path, "src/z.rs");

        // Upserting the same path updates its content_hash and timestamp in place.
        let updated = store
            .set_file_viewed("sess-viewed-1", "src/z.rs", "sha-v2", 350)
            .await
            .unwrap();
        assert_eq!(updated.content_hash, "sha-v2");
        assert_eq!(updated.viewed_unix_ms, 350);
        let listed = store.list_viewed_files("sess-viewed-1").await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1].content_hash, "sha-v2");

        // Removing returns true once and false afterwards.
        assert!(
            store
                .remove_file_viewed("sess-viewed-1", "src/a.rs")
                .await
                .unwrap()
        );
        assert!(
            !store
                .remove_file_viewed("sess-viewed-1", "src/a.rs")
                .await
                .unwrap()
        );
        let remaining = store.list_viewed_files("sess-viewed-1").await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].path, "src/z.rs");

        // Deleting the session cascades to session_viewed_files.
        store.delete_session("sess-viewed-1").await.unwrap();
        assert_eq!(
            store.list_viewed_files("sess-viewed-1").await.unwrap(),
            Vec::new()
        );
    }

    #[tokio::test]
    async fn rejects_missing_session_and_invalid_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let store = seed_store_with_session(&dir, "sess-viewed-2").await;

        assert!(matches!(
            store
                .set_file_viewed("missing-session", "src/lib.rs", "abc123", 100)
                .await,
            Err(StorageError::NotFound {
                entity: "session",
                ..
            })
        ));
        assert!(matches!(
            store.set_file_viewed("", "src/lib.rs", "abc123", 100).await,
            Err(StorageError::InvalidData(_))
        ));
        assert!(matches!(
            store
                .set_file_viewed("sess-viewed-2", "", "abc123", 100)
                .await,
            Err(StorageError::InvalidData(_))
        ));
        assert!(matches!(
            store
                .set_file_viewed("sess-viewed-2", "src/lib.rs", "", 100)
                .await,
            Err(StorageError::InvalidData(_))
        ));
    }
}
