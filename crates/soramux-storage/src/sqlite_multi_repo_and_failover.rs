// SPDX-License-Identifier: AGPL-3.0-or-later
//! SQLite multi-repo workspace members, TOFU config approvals, and quota failover policies (ADR 0019).

use soramux_core::proto::{AccountFailoverPolicy, ProjectRepository};
use sqlx::Row as _;

use crate::{SqliteStore, StorageError};

/// Stored Trust-On-First-Use (TOFU) approval record for `<project_root>/soramux.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectConfigApprovalRecord {
    /// Owning project identifier.
    pub project_id: String,
    /// Lowercase hex SHA-256 digest approved by an operator.
    pub approved_sha256: String,
    /// Approval timestamp in Unix milliseconds.
    pub approved_unix_ms: i64,
}

fn validate_non_empty<'a>(field: &'static str, raw: &'a str) -> Result<&'a str, StorageError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StorageError::InvalidData(format!(
            "{field} must not be empty"
        )));
    }
    Ok(trimmed)
}

fn validate_sha256_hex(raw: &str) -> Result<String, StorageError> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.len() != 64 || !normalized.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(StorageError::InvalidData(format!(
            "approved_sha256 `{raw}` must be a 64-character hex SHA-256 digest"
        )));
    }
    Ok(normalized)
}

fn normalize_fallback_profile_ids(ids: &[String]) -> Vec<String> {
    let mut seen = Vec::with_capacity(ids.len());
    for raw in ids {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !seen.iter().any(|existing| existing == trimmed) {
            seen.push(trimmed.to_owned());
        }
    }
    seen
}

impl SqliteStore {
    /// Inserts or updates a member Git repository attached to `project_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if any required identifier is empty, `project_id` violates the
    /// foreign-key constraint on `projects`, or the SQLite query fails.
    pub async fn upsert_project_repository(
        &self,
        project_id: &str,
        repository: &ProjectRepository,
    ) -> Result<ProjectRepository, StorageError> {
        let project_id = validate_non_empty("project_id", project_id)?;
        let alias = validate_non_empty("alias", &repository.alias)?;
        let repo_root = validate_non_empty("repo_root", &repository.repo_root)?;
        let default_branch = repository.default_branch.trim();

        sqlx::query(
            "INSERT INTO project_repositories (project_id, alias, repo_root, default_branch)
             VALUES (?, ?, ?, ?)
             ON CONFLICT (project_id, alias) DO UPDATE SET
                 repo_root = excluded.repo_root,
                 default_branch = excluded.default_branch",
        )
        .bind(project_id)
        .bind(alias)
        .bind(repo_root)
        .bind(default_branch)
        .execute(&self.pool)
        .await?;

        Ok(ProjectRepository {
            alias: alias.to_owned(),
            repo_root: repo_root.to_owned(),
            default_branch: default_branch.to_owned(),
            ..Default::default()
        })
    }

    /// Lists explicitly registered member repositories for `project_id`, ordered by `alias`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the SQLite query or row decoding fails.
    pub async fn list_project_repositories(
        &self,
        project_id: &str,
    ) -> Result<Vec<ProjectRepository>, StorageError> {
        let rows = sqlx::query(
            "SELECT alias, repo_root, default_branch
             FROM project_repositories
             WHERE project_id = ?
             ORDER BY alias ASC",
        )
        .bind(project_id.trim())
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(ProjectRepository {
                alias: row.try_get::<String, _>("alias")?,
                repo_root: row.try_get::<String, _>("repo_root")?,
                default_branch: row.try_get::<String, _>("default_branch")?,
                ..Default::default()
            });
        }
        Ok(out)
    }

    /// Removes the member repository `alias` from `project_id`, returning `true` if a row existed.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the SQLite delete query fails.
    pub async fn remove_project_repository(
        &self,
        project_id: &str,
        alias: &str,
    ) -> Result<bool, StorageError> {
        let done = sqlx::query(
            "DELETE FROM project_repositories
             WHERE project_id = ? AND alias = ?",
        )
        .bind(project_id.trim())
        .bind(alias.trim())
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Records operator TOFU approval for `project_id`'s `soramux.toml` SHA-256 digest.
    ///
    /// # Errors
    /// Returns [`StorageError`] if `project_id` is empty, `approved_sha256` is not a valid 64-hex
    /// SHA-256 string, `project_id` does not exist, or the SQLite upsert fails.
    pub async fn set_project_config_approval(
        &self,
        project_id: &str,
        approved_sha256: &str,
        approved_unix_ms: i64,
    ) -> Result<ProjectConfigApprovalRecord, StorageError> {
        let project_id = validate_non_empty("project_id", project_id)?;
        let normalized_sha = validate_sha256_hex(approved_sha256)?;

        sqlx::query(
            "INSERT INTO project_config_approvals (project_id, approved_sha256, approved_unix_ms)
             VALUES (?, ?, ?)
             ON CONFLICT (project_id) DO UPDATE SET
                 approved_sha256 = excluded.approved_sha256,
                 approved_unix_ms = excluded.approved_unix_ms",
        )
        .bind(project_id)
        .bind(&normalized_sha)
        .bind(approved_unix_ms)
        .execute(&self.pool)
        .await?;

        Ok(ProjectConfigApprovalRecord {
            project_id: project_id.to_owned(),
            approved_sha256: normalized_sha,
            approved_unix_ms,
        })
    }

    /// Looks up the stored TOFU `soramux.toml` approval digest for `project_id`, if any.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the SQLite query fails.
    pub async fn get_project_config_approval(
        &self,
        project_id: &str,
    ) -> Result<Option<ProjectConfigApprovalRecord>, StorageError> {
        let row = sqlx::query(
            "SELECT project_id, approved_sha256, approved_unix_ms
             FROM project_config_approvals
             WHERE project_id = ?",
        )
        .bind(project_id.trim())
        .fetch_optional(&self.pool)
        .await?;

        match row {
            Some(row) => Ok(Some(ProjectConfigApprovalRecord {
                project_id: row.try_get::<String, _>("project_id")?,
                approved_sha256: row.try_get::<String, _>("approved_sha256")?,
                approved_unix_ms: row.try_get::<i64, _>("approved_unix_ms")?,
            })),
            None => Ok(None),
        }
    }

    /// Revokes any stored TOFU `soramux.toml` approval for `project_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the SQLite delete query fails.
    pub async fn revoke_project_config_approval(
        &self,
        project_id: &str,
    ) -> Result<bool, StorageError> {
        let done = sqlx::query("DELETE FROM project_config_approvals WHERE project_id = ?")
            .bind(project_id.trim())
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Inserts or updates an [`AccountFailoverPolicy`] keyed by `provider_id` (`"*"` for global
    /// default or a canonical provider identifier).
    ///
    /// # Errors
    /// Returns [`StorageError`] if `provider_id` is empty, `proactive_threshold_percent` is NaN or
    /// outside `0.0..=100.0`, or SQLite / JSON serialization fails.
    pub async fn upsert_account_failover_policy(
        &self,
        policy: &AccountFailoverPolicy,
        updated_unix_ms: i64,
    ) -> Result<AccountFailoverPolicy, StorageError> {
        let provider_id = validate_non_empty("provider_id", &policy.provider_id)?;
        let threshold = policy.proactive_threshold_percent;
        if !threshold.is_finite() || !(0.0..=100.0).contains(&threshold) {
            return Err(StorageError::InvalidData(format!(
                "proactive_threshold_percent ({threshold}) must be finite and within 0.0..=100.0"
            )));
        }

        let fallback_ids = normalize_fallback_profile_ids(&policy.fallback_profile_ids);
        let fallback_json = serde_json::to_string(&fallback_ids)?;

        sqlx::query(
            "INSERT INTO account_failover_policies (
                 provider_id,
                 auto_switch_on_rate_limit,
                 fallback_profile_ids_json,
                 proactive_threshold_percent,
                 auto_resume_on_reset,
                 updated_unix_ms
             ) VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT (provider_id) DO UPDATE SET
                 auto_switch_on_rate_limit = excluded.auto_switch_on_rate_limit,
                 fallback_profile_ids_json = excluded.fallback_profile_ids_json,
                 proactive_threshold_percent = excluded.proactive_threshold_percent,
                 auto_resume_on_reset = excluded.auto_resume_on_reset,
                 updated_unix_ms = excluded.updated_unix_ms",
        )
        .bind(provider_id)
        .bind(i64::from(policy.auto_switch_on_rate_limit))
        .bind(&fallback_json)
        .bind(threshold)
        .bind(i64::from(policy.auto_resume_on_reset))
        .bind(updated_unix_ms)
        .execute(&self.pool)
        .await?;

        Ok(AccountFailoverPolicy {
            provider_id: provider_id.to_owned(),
            auto_switch_on_rate_limit: policy.auto_switch_on_rate_limit,
            fallback_profile_ids: fallback_ids,
            proactive_threshold_percent: threshold,
            auto_resume_on_reset: policy.auto_resume_on_reset,
            ..Default::default()
        })
    }

    /// Looks up a persisted [`AccountFailoverPolicy`] by exact `provider_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the SQLite query or stored JSON decoding fails.
    pub async fn get_account_failover_policy(
        &self,
        provider_id: &str,
    ) -> Result<Option<AccountFailoverPolicy>, StorageError> {
        let row = sqlx::query(
            "SELECT
                 provider_id,
                 auto_switch_on_rate_limit,
                 fallback_profile_ids_json,
                 proactive_threshold_percent,
                 auto_resume_on_reset
             FROM account_failover_policies
             WHERE provider_id = ?",
        )
        .bind(provider_id.trim())
        .fetch_optional(&self.pool)
        .await?;

        row.as_ref().map(decode_failover_policy_row).transpose()
    }

    /// Lists all persisted [`AccountFailoverPolicy`] records ordered by `provider_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the SQLite query or stored JSON decoding fails.
    pub async fn list_account_failover_policies(
        &self,
    ) -> Result<Vec<AccountFailoverPolicy>, StorageError> {
        let rows = sqlx::query(
            "SELECT
                 provider_id,
                 auto_switch_on_rate_limit,
                 fallback_profile_ids_json,
                 proactive_threshold_percent,
                 auto_resume_on_reset
             FROM account_failover_policies
             ORDER BY provider_id ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(decode_failover_policy_row(row)?);
        }
        Ok(out)
    }

    /// Deletes a persisted [`AccountFailoverPolicy`] by `provider_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the SQLite delete query fails.
    pub async fn delete_account_failover_policy(
        &self,
        provider_id: &str,
    ) -> Result<bool, StorageError> {
        let done = sqlx::query("DELETE FROM account_failover_policies WHERE provider_id = ?")
            .bind(provider_id.trim())
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Atomically updates a session's `working_dir`, `is_worktree`, `git_branch`, and
    /// `updated_unix_ms` during `HandoffToWorktree` without clobbering internal session columns.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] if `session_id` does not exist, or [`StorageError`] if
    /// validation or SQLite execution fails.
    pub async fn update_session_worktree_location(
        &self,
        session_id: &str,
        working_dir: &str,
        is_worktree: bool,
        git_branch: &str,
        updated_unix_ms: i64,
    ) -> Result<(), StorageError> {
        let session_id = validate_non_empty("session_id", session_id)?;
        let working_dir = validate_non_empty("working_dir", working_dir)?;
        let branch = git_branch.trim();
        let branch_opt = (!branch.is_empty()).then_some(branch);

        let done = sqlx::query(
            "UPDATE sessions
             SET working_dir = ?,
                 is_worktree = ?,
                 git_branch = ?,
                 updated_unix_ms = ?
             WHERE session_id = ?",
        )
        .bind(working_dir)
        .bind(i64::from(is_worktree))
        .bind(branch_opt)
        .bind(updated_unix_ms)
        .bind(session_id)
        .execute(&self.pool)
        .await?;

        if done.rows_affected() == 0 {
            return Err(StorageError::NotFound {
                entity: "session",
                id: session_id.to_owned(),
            });
        }
        Ok(())
    }
}

fn decode_failover_policy_row(
    row: &sqlx::sqlite::SqliteRow,
) -> Result<AccountFailoverPolicy, StorageError> {
    let provider_id: String = row.try_get("provider_id")?;
    let auto_switch: i64 = row.try_get("auto_switch_on_rate_limit")?;
    let fallback_json: String = row.try_get("fallback_profile_ids_json")?;
    let threshold: f64 = row.try_get("proactive_threshold_percent")?;
    let auto_resume: i64 = row.try_get("auto_resume_on_reset")?;
    let fallback_profile_ids: Vec<String> = serde_json::from_str(&fallback_json)?;

    Ok(AccountFailoverPolicy {
        provider_id,
        auto_switch_on_rate_limit: auto_switch != 0,
        fallback_profile_ids,
        proactive_threshold_percent: threshold,
        auto_resume_on_reset: auto_resume != 0,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use soramux_core::proto::{
        AccountFailoverPolicy, AccountProfile, AgentProvider, AgentTransport, ClusterRef, Project,
        ProjectRepository, RuntimeKind, Session, SessionStatus,
    };
    use soramux_core::storage::{
        AccountStore as _, ClusterRecord, ClusterStore as _, ProjectStore as _, SessionStore as _,
    };

    use crate::{SqliteStore, StorageError};

    async fn setup_store() -> (tempfile::TempDir, SqliteStore) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = SqliteStore::open(&dir.path().join("soramux.db"))
            .await
            .expect("open sqlite store");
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
            .expect("upsert cluster");
        (dir, store)
    }

    async fn seed_project(store: &SqliteStore, project_id: &str, repo_root: &str) {
        store
            .upsert_project(
                &Project {
                    project_id: project_id.to_owned(),
                    cluster_id: "local".to_owned(),
                    name: format!("Project {project_id}"),
                    repo_root: repo_root.to_owned(),
                    default_runtime: RuntimeKind::RUNTIME_KIND_HOST.into(),
                    ..Default::default()
                },
                None,
                1_000,
            )
            .await
            .expect("seed project");
    }

    #[tokio::test]
    async fn project_repositories_crud_and_cascade_delete() {
        let (_dir, store) = setup_store().await;
        seed_project(&store, "proj-1", "/tmp/workspace-1").await;

        let web = store
            .upsert_project_repository(
                "proj-1",
                &ProjectRepository {
                    alias: " web ".to_owned(),
                    repo_root: " /tmp/workspace-1/web ".to_owned(),
                    default_branch: "main".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .expect("insert web repo");
        assert_eq!(web.alias, "web");
        assert_eq!(web.repo_root, "/tmp/workspace-1/web");

        store
            .upsert_project_repository(
                "proj-1",
                &ProjectRepository {
                    alias: "api".to_owned(),
                    repo_root: "/tmp/workspace-1/api".to_owned(),
                    default_branch: "develop".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .expect("insert api repo");

        // Sorted deterministically by alias ("api", "web").
        let listed = store
            .list_project_repositories("proj-1")
            .await
            .expect("list repos");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].alias, "api");
        assert_eq!(listed[0].default_branch, "develop");
        assert_eq!(listed[1].alias, "web");

        // Upsert updates existing alias in place.
        store
            .upsert_project_repository(
                "proj-1",
                &ProjectRepository {
                    alias: "api".to_owned(),
                    repo_root: "/tmp/workspace-1/services/api".to_owned(),
                    default_branch: "main".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .expect("update api repo");
        let updated = store
            .list_project_repositories("proj-1")
            .await
            .expect("list updated repos");
        assert_eq!(updated[0].repo_root, "/tmp/workspace-1/services/api");
        assert_eq!(updated[0].default_branch, "main");

        // Remove returns true once, then false.
        assert!(
            store
                .remove_project_repository("proj-1", "web")
                .await
                .expect("remove web")
        );
        assert!(
            !store
                .remove_project_repository("proj-1", "web")
                .await
                .expect("remove web again")
        );

        // Deleting parent project cascades to project_repositories.
        sqlx::query("DELETE FROM projects WHERE project_id = 'proj-1'")
            .execute(&store.pool)
            .await
            .expect("delete parent project");
        assert_eq!(
            store
                .list_project_repositories("proj-1")
                .await
                .expect("list after cascade"),
            Vec::new()
        );
    }

    #[tokio::test]
    async fn project_config_approvals_validate_sha256_and_cascade() {
        let (_dir, store) = setup_store().await;
        seed_project(&store, "proj-tofu", "/tmp/proj-tofu").await;

        // Invalid SHA-256 must be rejected.
        let invalid = store
            .set_project_config_approval("proj-tofu", "not-a-sha256", 2_000)
            .await;
        assert!(matches!(invalid, Err(StorageError::InvalidData(_))));

        let sha_v1 = "A".repeat(64);
        let saved = store
            .set_project_config_approval("proj-tofu", &sha_v1, 2_500)
            .await
            .expect("approve v1");
        assert_eq!(saved.approved_sha256, "a".repeat(64));
        assert_eq!(saved.approved_unix_ms, 2_500);

        let fetched = store
            .get_project_config_approval("proj-tofu")
            .await
            .expect("get approval")
            .expect("approval exists");
        assert_eq!(fetched, saved);

        // Overwrite with new hash when operator re-approves edited soramux.toml.
        let sha_v2 = "b".repeat(64);
        store
            .set_project_config_approval("proj-tofu", &sha_v2, 3_500)
            .await
            .expect("approve v2");
        let fetched_v2 = store
            .get_project_config_approval("proj-tofu")
            .await
            .expect("get v2")
            .expect("v2 exists");
        assert_eq!(fetched_v2.approved_sha256, sha_v2);
        assert_eq!(fetched_v2.approved_unix_ms, 3_500);

        assert!(
            store
                .revoke_project_config_approval("proj-tofu")
                .await
                .expect("revoke")
        );
        assert!(
            store
                .get_project_config_approval("proj-tofu")
                .await
                .expect("get after revoke")
                .is_none()
        );
    }

    #[tokio::test]
    async fn account_failover_policies_roundtrip_and_validation() {
        let (_dir, store) = setup_store().await;

        let bad_threshold = store
            .upsert_account_failover_policy(
                &AccountFailoverPolicy {
                    provider_id: "claude_code".to_owned(),
                    proactive_threshold_percent: 120.0,
                    ..Default::default()
                },
                5_000,
            )
            .await;
        assert!(matches!(bad_threshold, Err(StorageError::InvalidData(_))));

        let saved = store
            .upsert_account_failover_policy(
                &AccountFailoverPolicy {
                    provider_id: " claude_code ".to_owned(),
                    auto_switch_on_rate_limit: true,
                    fallback_profile_ids: vec![
                        "prof-work".to_owned(),
                        " prof-backup ".to_owned(),
                        "prof-work".to_owned(),
                        String::new(),
                    ],
                    proactive_threshold_percent: 95.5,
                    auto_resume_on_reset: true,
                    ..Default::default()
                },
                5_000,
            )
            .await
            .expect("upsert claude policy");
        assert_eq!(saved.provider_id, "claude_code");
        assert_eq!(saved.fallback_profile_ids, vec!["prof-work", "prof-backup"]);
        assert!(saved.auto_switch_on_rate_limit);
        assert!(saved.auto_resume_on_reset);
        assert!((saved.proactive_threshold_percent - 95.5).abs() < f64::EPSILON);

        store
            .upsert_account_failover_policy(
                &AccountFailoverPolicy {
                    provider_id: "*".to_owned(),
                    auto_switch_on_rate_limit: true,
                    fallback_profile_ids: Vec::new(),
                    proactive_threshold_percent: 0.0,
                    auto_resume_on_reset: false,
                    ..Default::default()
                },
                6_000,
            )
            .await
            .expect("upsert wildcard policy");

        let all = store
            .list_account_failover_policies()
            .await
            .expect("list failover policies");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].provider_id, "*");
        assert_eq!(all[1].provider_id, "claude_code");

        assert!(
            store
                .delete_account_failover_policy("*")
                .await
                .expect("delete wildcard")
        );
        assert!(
            store
                .get_account_failover_policy("*")
                .await
                .expect("get deleted")
                .is_none()
        );
    }

    #[tokio::test]
    async fn update_session_worktree_location_updates_columns_atomically() {
        let (_dir, store) = setup_store().await;
        seed_project(&store, "proj-wt", "/tmp/proj-wt").await;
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
                    created_unix_ms: 1_000,
                    ..Default::default()
                },
                1_000,
            )
            .await
            .expect("seed account");
        store
            .upsert_session(
                &Session {
                    session_id: "sess-1".to_owned(),
                    cluster_id: "local".to_owned(),
                    title: "Refactor".to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                    provider_id: "claude_code".to_owned(),
                    profile_id: "prof-1".to_owned(),
                    runtime_kind: RuntimeKind::RUNTIME_KIND_HOST.into(),
                    project_id: "proj-wt".to_owned(),
                    working_dir: "/tmp/proj-wt".to_owned(),
                    git_branch: "main".to_owned(),
                    is_worktree: false,
                    status: SessionStatus::SESSION_STATUS_IDLE.into(),
                    transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                    created_unix_ms: 1_000,
                    updated_unix_ms: 1_000,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .expect("seed session");

        store
            .update_session_worktree_location(
                "sess-1",
                "/tmp/proj-wt/.worktree/feat-hooks",
                true,
                "smux/feat-hooks",
                2_500,
            )
            .await
            .expect("handoff to worktree");

        let updated = store
            .get_session("sess-1")
            .await
            .expect("get session")
            .expect("session exists");
        assert_eq!(updated.working_dir, "/tmp/proj-wt/.worktree/feat-hooks");
        assert!(updated.is_worktree);
        assert_eq!(updated.git_branch, "smux/feat-hooks");
        assert_eq!(updated.updated_unix_ms, 2_500);
    }
}
