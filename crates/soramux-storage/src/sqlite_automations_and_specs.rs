//! SQLite autonomous bots, automation runs, PR watches, webhook replay deduplication,
//! shared `TaskSpec` records, and parallel `RaceGroup` runs (ADR 0020).

use buffa::Enumeration as _;
use serde::{Deserialize, Serialize};
use soramux_core::proto::{
    AutomationBot, AutomationRun, PrWatchStatus, RaceContenderStatus, RaceGroup, RuntimeKind,
    RuntimeMode, SessionStatus, TaskSpec, TaskTicket, TaskTicketState, TriggerKind,
};
use sqlx::Row as _;
use sqlx::sqlite::SqliteRow;

use crate::{SqliteStore, StorageError};

/// Default page limit when `list_automation_runs` receives `limit == 0`.
const DEFAULT_RUNS_LIMIT: u32 = 50;
/// Maximum page limit for `list_automation_runs`.
const MAX_RUNS_LIMIT: u32 = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredTaskTicket {
    ticket_id: String,
    title: String,
    description: String,
    depends_on_ticket_ids: Vec<String>,
    assigned_provider_id: String,
    assigned_model_id: String,
    reviewer_provider_id: String,
    reviewer_model_id: String,
    worker_session_id: String,
    review_session_id: String,
    state: i32,
    review_rounds: u32,
    review_verdict_summary: String,
}

impl From<&TaskTicket> for StoredTaskTicket {
    fn from(ticket: &TaskTicket) -> Self {
        Self {
            ticket_id: ticket.ticket_id.clone(),
            title: ticket.title.clone(),
            description: ticket.description.clone(),
            depends_on_ticket_ids: ticket.depends_on_ticket_ids.clone(),
            assigned_provider_id: ticket.assigned_provider_id.clone(),
            assigned_model_id: ticket.assigned_model_id.clone(),
            reviewer_provider_id: ticket.reviewer_provider_id.clone(),
            reviewer_model_id: ticket.reviewer_model_id.clone(),
            worker_session_id: ticket.worker_session_id.clone(),
            review_session_id: ticket.review_session_id.clone(),
            state: ticket.state.to_i32(),
            review_rounds: ticket.review_rounds,
            review_verdict_summary: ticket.review_verdict_summary.clone(),
        }
    }
}

impl From<StoredTaskTicket> for TaskTicket {
    fn from(stored: StoredTaskTicket) -> Self {
        let state = TaskTicketState::from_i32(stored.state)
            .unwrap_or(TaskTicketState::TASK_TICKET_STATE_UNSPECIFIED);
        Self {
            ticket_id: stored.ticket_id,
            title: stored.title,
            description: stored.description,
            depends_on_ticket_ids: stored.depends_on_ticket_ids,
            assigned_provider_id: stored.assigned_provider_id,
            assigned_model_id: stored.assigned_model_id,
            reviewer_provider_id: stored.reviewer_provider_id,
            reviewer_model_id: stored.reviewer_model_id,
            worker_session_id: stored.worker_session_id,
            review_session_id: stored.review_session_id,
            state: state.into(),
            review_rounds: stored.review_rounds,
            review_verdict_summary: stored.review_verdict_summary,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredRaceContender {
    session_id: String,
    provider_id: String,
    profile_id: String,
    model_id: String,
    reasoning_effort: String,
    worktree_path: String,
    branch_name: String,
    status: i32,
    duration_ms: i64,
    files_changed: u32,
    insertions: u32,
    deletions: u32,
    verification_exit_code: Option<i32>,
    estimated_api_usd: f64,
}

impl From<&RaceContenderStatus> for StoredRaceContender {
    fn from(contender: &RaceContenderStatus) -> Self {
        Self {
            session_id: contender.session_id.clone(),
            provider_id: contender.provider_id.clone(),
            profile_id: contender.profile_id.clone(),
            model_id: contender.model_id.clone(),
            reasoning_effort: contender.reasoning_effort.clone(),
            worktree_path: contender.worktree_path.clone(),
            branch_name: contender.branch_name.clone(),
            status: contender.status.to_i32(),
            duration_ms: contender.duration_ms,
            files_changed: contender.files_changed,
            insertions: contender.insertions,
            deletions: contender.deletions,
            verification_exit_code: contender.verification_exit_code,
            estimated_api_usd: contender.estimated_api_usd,
        }
    }
}

impl From<StoredRaceContender> for RaceContenderStatus {
    fn from(stored: StoredRaceContender) -> Self {
        let status = SessionStatus::from_i32(stored.status)
            .unwrap_or(SessionStatus::SESSION_STATUS_UNSPECIFIED);
        Self {
            session_id: stored.session_id,
            provider_id: stored.provider_id,
            profile_id: stored.profile_id,
            model_id: stored.model_id,
            reasoning_effort: stored.reasoning_effort,
            worktree_path: stored.worktree_path,
            branch_name: stored.branch_name,
            status: status.into(),
            duration_ms: stored.duration_ms,
            files_changed: stored.files_changed,
            insertions: stored.insertions,
            deletions: stored.deletions,
            verification_exit_code: stored.verification_exit_code,
            estimated_api_usd: stored.estimated_api_usd,
            ..Default::default()
        }
    }
}

fn enum_from_i64<E: buffa::Enumeration>(raw: i64, name: &'static str) -> Result<E, StorageError> {
    i32::try_from(raw)
        .ok()
        .and_then(E::from_i32)
        .ok_or_else(|| StorageError::InvalidData(format!("invalid {name} enum value `{raw}`")))
}

fn decode_bot_row(row: &SqliteRow) -> Result<AutomationBot, StorageError> {
    let runtime_kind: RuntimeKind = enum_from_i64(row.try_get("runtime_kind")?, "RuntimeKind")?;
    let runtime_mode: RuntimeMode = enum_from_i64(row.try_get("runtime_mode")?, "RuntimeMode")?;
    let trigger_kind: TriggerKind = enum_from_i64(row.try_get("trigger_kind")?, "TriggerKind")?;
    let create_worktree: i64 = row.try_get("create_worktree")?;
    let enabled: i64 = row.try_get("enabled")?;

    Ok(AutomationBot {
        bot_id: row.try_get("bot_id")?,
        slug: row.try_get("slug")?,
        name: row.try_get("name")?,
        project_id: row.try_get("project_id")?,
        provider_id: row.try_get("provider_id")?,
        profile_id: row.try_get("profile_id")?,
        model_id: row.try_get("model_id")?,
        reasoning_effort: row.try_get("reasoning_effort")?,
        runtime_kind: runtime_kind.into(),
        runtime_mode: runtime_mode.into(),
        trigger_kind: trigger_kind.into(),
        cron_expr: row.try_get("cron_expr")?,
        timezone: row.try_get("timezone")?,
        prompt_template: row.try_get("prompt_template")?,
        create_worktree: create_worktree != 0,
        enabled: enabled != 0,
        next_run_unix_ms: row.try_get("next_run_unix_ms")?,
        last_run_unix_ms: row.try_get("last_run_unix_ms")?,
        concurrency_policy: row.try_get("concurrency_policy")?,
        ..Default::default()
    })
}

fn decode_run_row(row: &SqliteRow) -> Result<AutomationRun, StorageError> {
    let trigger_kind: TriggerKind = enum_from_i64(row.try_get("trigger_kind")?, "TriggerKind")?;
    Ok(AutomationRun {
        run_id: row.try_get("run_id")?,
        bot_id: row.try_get("bot_id")?,
        session_id: row.try_get("session_id")?,
        trigger_kind: trigger_kind.into(),
        status: row.try_get("status")?,
        started_unix_ms: row.try_get("started_unix_ms")?,
        completed_unix_ms: row.try_get("completed_unix_ms")?,
        summary: row.try_get("summary")?,
        ..Default::default()
    })
}

fn decode_pr_watch_row(row: &SqliteRow) -> Result<(PrWatchStatus, u32), StorageError> {
    let enabled: i64 = row.try_get("enabled")?;
    let poll_raw: i64 = row.try_get("poll_interval_seconds")?;
    let wakeups_raw: i64 = row.try_get("wakeups_triggered")?;
    let poll_interval = u32::try_from(poll_raw).map_err(|_| {
        StorageError::InvalidData(format!("invalid poll_interval_seconds `{poll_raw}`"))
    })?;
    let wakeups = u32::try_from(wakeups_raw).map_err(|_| {
        StorageError::InvalidData(format!("invalid wakeups_triggered `{wakeups_raw}`"))
    })?;
    Ok((
        PrWatchStatus {
            session_id: row.try_get("session_id")?,
            enabled: enabled != 0,
            last_ci_status: row.try_get("last_ci_status")?,
            last_checked_unix_ms: row.try_get("last_checked_unix_ms")?,
            wakeups_triggered: wakeups,
            ..Default::default()
        },
        poll_interval,
    ))
}

fn decode_task_spec_row(row: &SqliteRow) -> Result<TaskSpec, StorageError> {
    let version_raw: i64 = row.try_get("version")?;
    let version = u32::try_from(version_raw).map_err(|_| {
        StorageError::InvalidData(format!("invalid task_spec version `{version_raw}`"))
    })?;
    let tickets_json: String = row.try_get("tickets_json")?;
    let stored: Vec<StoredTaskTicket> = serde_json::from_str(&tickets_json)?;
    Ok(TaskSpec {
        spec_id: row.try_get("spec_id")?,
        project_id: row.try_get("project_id")?,
        title: row.try_get("title")?,
        spec_markdown: row.try_get("spec_markdown")?,
        version,
        status: row.try_get("status")?,
        tickets: stored.into_iter().map(Into::into).collect(),
        created_unix_ms: row.try_get("created_unix_ms")?,
        updated_unix_ms: row.try_get("updated_unix_ms")?,
        ..Default::default()
    })
}

fn decode_race_group_row(row: &SqliteRow) -> Result<RaceGroup, StorageError> {
    let contenders_json: String = row.try_get("contenders_json")?;
    let stored: Vec<StoredRaceContender> = serde_json::from_str(&contenders_json)?;
    Ok(RaceGroup {
        race_id: row.try_get("race_id")?,
        project_id: row.try_get("project_id")?,
        prompt: row.try_get("prompt")?,
        base_branch: row.try_get("base_branch")?,
        verification_action_id: row.try_get("verification_action_id")?,
        status: row.try_get("status")?,
        winner_session_id: row.try_get("winner_session_id")?,
        contenders: stored.into_iter().map(Into::into).collect(),
        created_unix_ms: row.try_get("created_unix_ms")?,
        updated_unix_ms: row.try_get("updated_unix_ms")?,
        ..Default::default()
    })
}

impl SqliteStore {
    /// Inserts or updates an [`AutomationBot`].
    ///
    /// When `webhook_secret` is `Some(secret)`, updates the stored secret and its SHA-256 digest;
    /// when `None`, preserves any previously stored webhook secret on update (or defaults to empty
    /// on insert).
    ///
    /// # Errors
    /// Returns [`StorageError`] if the database query fails (including slug uniqueness conflicts).
    pub async fn upsert_automation_bot(
        &self,
        bot: &AutomationBot,
        webhook_secret: Option<&str>,
        webhook_secret_sha256: Option<&str>,
        now_unix_ms: i64,
    ) -> Result<(), StorageError> {
        let insert_secret = webhook_secret.unwrap_or("");
        let insert_hash = webhook_secret_sha256.unwrap_or("");

        sqlx::query(
            r"
            INSERT INTO automation_bots (
                bot_id, slug, name, project_id, provider_id, profile_id, model_id,
                reasoning_effort, runtime_kind, runtime_mode, trigger_kind, cron_expr,
                timezone, prompt_template, create_worktree, enabled, next_run_unix_ms,
                last_run_unix_ms, concurrency_policy, webhook_secret, webhook_secret_sha256,
                created_unix_ms, updated_unix_ms
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16, ?17,
                ?18, ?19, ?20, ?21,
                ?22, ?23
            )
            ON CONFLICT(bot_id) DO UPDATE SET
                slug = excluded.slug,
                name = excluded.name,
                project_id = excluded.project_id,
                provider_id = excluded.provider_id,
                profile_id = excluded.profile_id,
                model_id = excluded.model_id,
                reasoning_effort = excluded.reasoning_effort,
                runtime_kind = excluded.runtime_kind,
                runtime_mode = excluded.runtime_mode,
                trigger_kind = excluded.trigger_kind,
                cron_expr = excluded.cron_expr,
                timezone = excluded.timezone,
                prompt_template = excluded.prompt_template,
                create_worktree = excluded.create_worktree,
                enabled = excluded.enabled,
                next_run_unix_ms = excluded.next_run_unix_ms,
                last_run_unix_ms = excluded.last_run_unix_ms,
                concurrency_policy = excluded.concurrency_policy,
                webhook_secret = COALESCE(?24, automation_bots.webhook_secret),
                webhook_secret_sha256 = COALESCE(?25, automation_bots.webhook_secret_sha256),
                updated_unix_ms = excluded.updated_unix_ms
            ",
        )
        .bind(&bot.bot_id)
        .bind(&bot.slug)
        .bind(&bot.name)
        .bind(&bot.project_id)
        .bind(&bot.provider_id)
        .bind(&bot.profile_id)
        .bind(&bot.model_id)
        .bind(&bot.reasoning_effort)
        .bind(i64::from(bot.runtime_kind.to_i32()))
        .bind(i64::from(bot.runtime_mode.to_i32()))
        .bind(i64::from(bot.trigger_kind.to_i32()))
        .bind(&bot.cron_expr)
        .bind(&bot.timezone)
        .bind(&bot.prompt_template)
        .bind(i64::from(bot.create_worktree))
        .bind(i64::from(bot.enabled))
        .bind(bot.next_run_unix_ms)
        .bind(bot.last_run_unix_ms)
        .bind(&bot.concurrency_policy)
        .bind(insert_secret)
        .bind(insert_hash)
        .bind(now_unix_ms)
        .bind(now_unix_ms)
        .bind(webhook_secret)
        .bind(webhook_secret_sha256)
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Fetches a single [`AutomationBot`] by `bot_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if decoding or querying fails.
    pub async fn get_automation_bot(
        &self,
        bot_id: &str,
    ) -> Result<Option<AutomationBot>, StorageError> {
        let row = sqlx::query("SELECT * FROM automation_bots WHERE bot_id = ?1")
            .bind(bot_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(decode_bot_row).transpose()
    }

    /// Fetches a single [`AutomationBot`] by `slug`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if decoding or querying fails.
    pub async fn get_automation_bot_by_slug(
        &self,
        slug: &str,
    ) -> Result<Option<AutomationBot>, StorageError> {
        let row = sqlx::query("SELECT * FROM automation_bots WHERE slug = ?1")
            .bind(slug)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(decode_bot_row).transpose()
    }

    /// Retrieves the sealed `(webhook_secret, webhook_secret_sha256)` pair for `bot_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the database query fails.
    pub async fn get_automation_bot_webhook_secret(
        &self,
        bot_id: &str,
    ) -> Result<Option<(String, String)>, StorageError> {
        let row = sqlx::query(
            "SELECT webhook_secret, webhook_secret_sha256 FROM automation_bots WHERE bot_id = ?1",
        )
        .bind(bot_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| -> Result<(String, String), StorageError> {
            Ok((
                r.try_get("webhook_secret")?,
                r.try_get("webhook_secret_sha256")?,
            ))
        })
        .transpose()
    }

    /// Lists [`AutomationBot`] records, optionally filtered by `project_id` (empty lists all).
    ///
    /// # Errors
    /// Returns [`StorageError`] if decoding or querying fails.
    pub async fn list_automation_bots(
        &self,
        project_id: &str,
    ) -> Result<Vec<AutomationBot>, StorageError> {
        let rows = if project_id.is_empty() {
            sqlx::query("SELECT * FROM automation_bots ORDER BY created_unix_ms ASC, bot_id ASC")
                .fetch_all(&self.pool)
                .await?
        } else {
            sqlx::query(
                "SELECT * FROM automation_bots WHERE project_id = ?1 ORDER BY created_unix_ms ASC, bot_id ASC",
            )
            .bind(project_id)
            .fetch_all(&self.pool)
            .await?
        };
        rows.iter().map(decode_bot_row).collect()
    }

    /// Deletes an [`AutomationBot`] (and cascades its runs + webhook delivery replay records).
    ///
    /// # Errors
    /// Returns [`StorageError`] if the delete query fails.
    pub async fn delete_automation_bot(&self, bot_id: &str) -> Result<bool, StorageError> {
        sqlx::query("DELETE FROM webhook_deliveries WHERE bot_id = ?1")
            .bind(bot_id)
            .execute(&self.pool)
            .await?;
        let res = sqlx::query("DELETE FROM automation_bots WHERE bot_id = ?1")
            .bind(bot_id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Inserts or updates an [`AutomationRun`].
    ///
    /// # Errors
    /// Returns [`StorageError`] if the database query fails.
    pub async fn upsert_automation_run(&self, run: &AutomationRun) -> Result<(), StorageError> {
        sqlx::query(
            r"
            INSERT INTO automation_runs (
                run_id, bot_id, session_id, trigger_kind, status,
                started_unix_ms, completed_unix_ms, summary
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            ON CONFLICT(run_id) DO UPDATE SET
                session_id = excluded.session_id,
                trigger_kind = excluded.trigger_kind,
                status = excluded.status,
                started_unix_ms = excluded.started_unix_ms,
                completed_unix_ms = excluded.completed_unix_ms,
                summary = excluded.summary
            ",
        )
        .bind(&run.run_id)
        .bind(&run.bot_id)
        .bind(&run.session_id)
        .bind(i64::from(run.trigger_kind.to_i32()))
        .bind(&run.status)
        .bind(run.started_unix_ms)
        .bind(run.completed_unix_ms)
        .bind(&run.summary)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Fetches a single [`AutomationRun`] by `run_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if decoding or querying fails.
    pub async fn get_automation_run(
        &self,
        run_id: &str,
    ) -> Result<Option<AutomationRun>, StorageError> {
        let row = sqlx::query("SELECT * FROM automation_runs WHERE run_id = ?1")
            .bind(run_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(decode_run_row).transpose()
    }

    /// Lists [`AutomationRun`] history (newest first), optionally scoped to `bot_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if decoding or querying fails.
    pub async fn list_automation_runs(
        &self,
        bot_id: &str,
        limit: u32,
    ) -> Result<Vec<AutomationRun>, StorageError> {
        let effective_limit = match limit {
            0 => DEFAULT_RUNS_LIMIT,
            n => n.min(MAX_RUNS_LIMIT),
        };
        let rows = if bot_id.is_empty() {
            sqlx::query(
                "SELECT * FROM automation_runs ORDER BY started_unix_ms DESC, run_id DESC LIMIT ?1",
            )
            .bind(i64::from(effective_limit))
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT * FROM automation_runs WHERE bot_id = ?1 ORDER BY started_unix_ms DESC, run_id DESC LIMIT ?2",
            )
            .bind(bot_id)
            .bind(i64::from(effective_limit))
            .fetch_all(&self.pool)
            .await?
        };
        rows.iter().map(decode_run_row).collect()
    }

    /// Inserts or updates a session's [`PrWatchStatus`] and poll interval.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the database query fails.
    pub async fn upsert_session_pr_watch(
        &self,
        status: &PrWatchStatus,
        poll_interval_seconds: u32,
        now_unix_ms: i64,
    ) -> Result<(), StorageError> {
        sqlx::query(
            r"
            INSERT INTO session_pr_watches (
                session_id, enabled, poll_interval_seconds, last_ci_status,
                last_checked_unix_ms, wakeups_triggered, updated_unix_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(session_id) DO UPDATE SET
                enabled = excluded.enabled,
                poll_interval_seconds = excluded.poll_interval_seconds,
                last_ci_status = excluded.last_ci_status,
                last_checked_unix_ms = excluded.last_checked_unix_ms,
                wakeups_triggered = excluded.wakeups_triggered,
                updated_unix_ms = excluded.updated_unix_ms
            ",
        )
        .bind(&status.session_id)
        .bind(i64::from(status.enabled))
        .bind(i64::from(poll_interval_seconds))
        .bind(&status.last_ci_status)
        .bind(status.last_checked_unix_ms)
        .bind(i64::from(status.wakeups_triggered))
        .bind(now_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Retrieves a session's [`PrWatchStatus`] and configured `poll_interval_seconds`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if decoding or querying fails.
    pub async fn get_session_pr_watch(
        &self,
        session_id: &str,
    ) -> Result<Option<(PrWatchStatus, u32)>, StorageError> {
        let row = sqlx::query("SELECT * FROM session_pr_watches WHERE session_id = ?1")
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(decode_pr_watch_row).transpose()
    }

    /// Records a webhook `(bot_id, delivery_id)` for replay protection after pruning entries older
    /// than `retention_ms`. Returns `true` if the delivery is new, or `false` if it was already
    /// seen within the retention window.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the database query fails.
    pub async fn record_webhook_delivery(
        &self,
        bot_id: &str,
        delivery_id: &str,
        received_unix_ms: i64,
        retention_ms: i64,
    ) -> Result<bool, StorageError> {
        if retention_ms > 0 {
            let cutoff = received_unix_ms.saturating_sub(retention_ms);
            sqlx::query("DELETE FROM webhook_deliveries WHERE received_unix_ms < ?1")
                .bind(cutoff)
                .execute(&self.pool)
                .await?;
        }

        let res = sqlx::query(
            r"
            INSERT OR IGNORE INTO webhook_deliveries (bot_id, delivery_id, received_unix_ms)
            VALUES (?1, ?2, ?3)
            ",
        )
        .bind(bot_id)
        .bind(delivery_id)
        .bind(received_unix_ms)
        .execute(&self.pool)
        .await?;

        Ok(res.rows_affected() == 1)
    }

    /// Inserts or updates a shared [`TaskSpec`].
    ///
    /// # Errors
    /// Returns [`StorageError`] if JSON serialization or the database query fails.
    pub async fn upsert_task_spec(&self, spec: &TaskSpec) -> Result<(), StorageError> {
        let stored_tickets: Vec<StoredTaskTicket> =
            spec.tickets.iter().map(StoredTaskTicket::from).collect();
        let tickets_json = serde_json::to_string(&stored_tickets)?;

        sqlx::query(
            r"
            INSERT INTO task_specs (
                spec_id, project_id, title, spec_markdown, version, status,
                tickets_json, created_unix_ms, updated_unix_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(spec_id) DO UPDATE SET
                project_id = excluded.project_id,
                title = excluded.title,
                spec_markdown = excluded.spec_markdown,
                version = excluded.version,
                status = excluded.status,
                tickets_json = excluded.tickets_json,
                updated_unix_ms = excluded.updated_unix_ms
            ",
        )
        .bind(&spec.spec_id)
        .bind(&spec.project_id)
        .bind(&spec.title)
        .bind(&spec.spec_markdown)
        .bind(i64::from(spec.version))
        .bind(&spec.status)
        .bind(&tickets_json)
        .bind(spec.created_unix_ms)
        .bind(spec.updated_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Fetches a single [`TaskSpec`] by `spec_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if decoding or querying fails.
    pub async fn get_task_spec(&self, spec_id: &str) -> Result<Option<TaskSpec>, StorageError> {
        let row = sqlx::query("SELECT * FROM task_specs WHERE spec_id = ?1")
            .bind(spec_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(decode_task_spec_row).transpose()
    }

    /// Lists [`TaskSpec`] records (most recently updated first), optionally scoped to `project_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if decoding or querying fails.
    pub async fn list_task_specs(&self, project_id: &str) -> Result<Vec<TaskSpec>, StorageError> {
        let rows = if project_id.is_empty() {
            sqlx::query("SELECT * FROM task_specs ORDER BY updated_unix_ms DESC, spec_id DESC")
                .fetch_all(&self.pool)
                .await?
        } else {
            sqlx::query(
                "SELECT * FROM task_specs WHERE project_id = ?1 ORDER BY updated_unix_ms DESC, spec_id DESC",
            )
            .bind(project_id)
            .fetch_all(&self.pool)
            .await?
        };
        rows.iter().map(decode_task_spec_row).collect()
    }

    /// Inserts or updates a parallel [`RaceGroup`].
    ///
    /// # Errors
    /// Returns [`StorageError`] if JSON serialization or the database query fails.
    pub async fn upsert_race_group(&self, race: &RaceGroup) -> Result<(), StorageError> {
        let stored_contenders: Vec<StoredRaceContender> = race
            .contenders
            .iter()
            .map(StoredRaceContender::from)
            .collect();
        let contenders_json = serde_json::to_string(&stored_contenders)?;

        sqlx::query(
            r"
            INSERT INTO race_groups (
                race_id, project_id, prompt, base_branch, verification_action_id,
                status, winner_session_id, contenders_json, created_unix_ms, updated_unix_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(race_id) DO UPDATE SET
                project_id = excluded.project_id,
                prompt = excluded.prompt,
                base_branch = excluded.base_branch,
                verification_action_id = excluded.verification_action_id,
                status = excluded.status,
                winner_session_id = excluded.winner_session_id,
                contenders_json = excluded.contenders_json,
                updated_unix_ms = excluded.updated_unix_ms
            ",
        )
        .bind(&race.race_id)
        .bind(&race.project_id)
        .bind(&race.prompt)
        .bind(&race.base_branch)
        .bind(&race.verification_action_id)
        .bind(&race.status)
        .bind(&race.winner_session_id)
        .bind(&contenders_json)
        .bind(race.created_unix_ms)
        .bind(race.updated_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Fetches a single [`RaceGroup`] by `race_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if decoding or querying fails.
    pub async fn get_race_group(&self, race_id: &str) -> Result<Option<RaceGroup>, StorageError> {
        let row = sqlx::query("SELECT * FROM race_groups WHERE race_id = ?1")
            .bind(race_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(decode_race_group_row).transpose()
    }

    /// Lists [`RaceGroup`] records (newest first), optionally scoped to `project_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if decoding or querying fails.
    pub async fn list_race_groups(&self, project_id: &str) -> Result<Vec<RaceGroup>, StorageError> {
        let rows = if project_id.is_empty() {
            sqlx::query("SELECT * FROM race_groups ORDER BY created_unix_ms DESC, race_id DESC")
                .fetch_all(&self.pool)
                .await?
        } else {
            sqlx::query(
                "SELECT * FROM race_groups WHERE project_id = ?1 ORDER BY created_unix_ms DESC, race_id DESC",
            )
            .bind(project_id)
            .fetch_all(&self.pool)
            .await?
        };
        rows.iter().map(decode_race_group_row).collect()
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    async fn open_temp_store() -> (TempDir, SqliteStore) {
        let dir = TempDir::new().unwrap();
        let store = SqliteStore::open(&dir.path().join("soramux.db"))
            .await
            .unwrap();
        (dir, store)
    }

    fn sample_bot() -> AutomationBot {
        AutomationBot {
            bot_id: "bot-1".to_owned(),
            slug: "nightly-triage".to_owned(),
            name: "Nightly Triage".to_owned(),
            project_id: "proj-1".to_owned(),
            provider_id: "claude_code".to_owned(),
            profile_id: "prof-1".to_owned(),
            model_id: "claude-sonnet-4-6".to_owned(),
            reasoning_effort: "high".to_owned(),
            runtime_kind: RuntimeKind::RUNTIME_KIND_PODMAN.into(),
            runtime_mode: RuntimeMode::RUNTIME_MODE_AUTO.into(),
            trigger_kind: TriggerKind::TRIGGER_KIND_WEBHOOK.into(),
            cron_expr: "0 9 * * 1-5".to_owned(),
            timezone: "America/Los_Angeles".to_owned(),
            prompt_template: "Review failing checks".to_owned(),
            create_worktree: true,
            enabled: true,
            next_run_unix_ms: 10_000,
            last_run_unix_ms: 5_000,
            concurrency_policy: "skip_if_running".to_owned(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn bots_secrets_and_runs_round_trip() {
        let (_dir, store) = open_temp_store().await;
        let bot = sample_bot();

        store
            .upsert_automation_bot(&bot, Some("s3cr3t"), Some("sha256-abc"), 1_000)
            .await
            .unwrap();

        let loaded = store.get_automation_bot("bot-1").await.unwrap().unwrap();
        assert_eq!(loaded, bot);
        assert_eq!(
            store
                .get_automation_bot_by_slug("nightly-triage")
                .await
                .unwrap(),
            Some(bot.clone())
        );
        assert_eq!(
            store
                .get_automation_bot_webhook_secret("bot-1")
                .await
                .unwrap(),
            Some(("s3cr3t".to_owned(), "sha256-abc".to_owned()))
        );

        let mut updated_bot = bot.clone();
        updated_bot.name = "Nightly Triage v2".to_owned();
        store
            .upsert_automation_bot(&updated_bot, None, None, 2_000)
            .await
            .unwrap();
        assert_eq!(
            store
                .get_automation_bot_webhook_secret("bot-1")
                .await
                .unwrap(),
            Some(("s3cr3t".to_owned(), "sha256-abc".to_owned()))
        );
        assert_eq!(store.list_automation_bots("proj-1").await.unwrap().len(), 1);
        assert_eq!(store.list_automation_bots("other").await.unwrap().len(), 0);

        let first_run = AutomationRun {
            run_id: "run-1".to_owned(),
            bot_id: "bot-1".to_owned(),
            session_id: "sess-1".to_owned(),
            trigger_kind: TriggerKind::TRIGGER_KIND_MANUAL.into(),
            status: "completed".to_owned(),
            started_unix_ms: 1_500,
            completed_unix_ms: 1_900,
            summary: "Fixed lint".to_owned(),
            ..Default::default()
        };
        let second_run = AutomationRun {
            run_id: "run-2".to_owned(),
            bot_id: "bot-1".to_owned(),
            session_id: "sess-2".to_owned(),
            trigger_kind: TriggerKind::TRIGGER_KIND_WEBHOOK.into(),
            status: "running".to_owned(),
            started_unix_ms: 2_500,
            completed_unix_ms: 0,
            summary: String::new(),
            ..Default::default()
        };
        store.upsert_automation_run(&first_run).await.unwrap();
        store.upsert_automation_run(&second_run).await.unwrap();
        let history = store.list_automation_runs("bot-1", 10).await.unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].run_id, "run-2");
        assert_eq!(history[1].run_id, "run-1");

        assert!(store.delete_automation_bot("bot-1").await.unwrap());
        assert!(store.get_automation_bot("bot-1").await.unwrap().is_none());
        assert_eq!(
            store.list_automation_runs("bot-1", 10).await.unwrap().len(),
            0
        );
    }

    #[tokio::test]
    async fn pr_watches_and_webhook_dedup_round_trip() {
        let (_dir, store) = open_temp_store().await;

        assert!(
            store
                .record_webhook_delivery("bot-1", "deliv-1", 10_000, 86_400_000)
                .await
                .unwrap()
        );
        assert!(
            !store
                .record_webhook_delivery("bot-1", "deliv-1", 10_050, 86_400_000)
                .await
                .unwrap()
        );
        assert!(
            store
                .record_webhook_delivery("bot-1", "deliv-1", 100_000_000, 86_400_000)
                .await
                .unwrap()
        );

        let watch = PrWatchStatus {
            session_id: "sess-1".to_owned(),
            enabled: true,
            last_ci_status: "FAILURE".to_owned(),
            last_checked_unix_ms: 5_000,
            wakeups_triggered: 2,
            ..Default::default()
        };
        store
            .upsert_session_pr_watch(&watch, 120, 5_000)
            .await
            .unwrap();
        assert_eq!(
            store.get_session_pr_watch("sess-1").await.unwrap(),
            Some((watch, 120))
        );
    }

    #[tokio::test]
    async fn task_specs_and_race_groups_round_trip() {
        let (_dir, store) = open_temp_store().await;

        let spec = TaskSpec {
            spec_id: "spec-1".to_owned(),
            project_id: "proj-1".to_owned(),
            title: "Spec 05 Implementation".to_owned(),
            spec_markdown: "## Goal\nShip automations & race mode.".to_owned(),
            version: 2,
            status: "executing".to_owned(),
            tickets: vec![TaskTicket {
                ticket_id: "t-1".to_owned(),
                title: "Cron parser".to_owned(),
                description: "Implement jiff cron".to_owned(),
                depends_on_ticket_ids: vec![],
                assigned_provider_id: "claude_code".to_owned(),
                assigned_model_id: "claude-opus-4-6".to_owned(),
                reviewer_provider_id: "codex".to_owned(),
                reviewer_model_id: "gpt-5.3-codex".to_owned(),
                worker_session_id: "sess-w1".to_owned(),
                review_session_id: "sess-r1".to_owned(),
                state: TaskTicketState::TASK_TICKET_STATE_APPROVED.into(),
                review_rounds: 1,
                review_verdict_summary: "PASS".to_owned(),
                ..Default::default()
            }],
            created_unix_ms: 1_000,
            updated_unix_ms: 2_000,
            ..Default::default()
        };
        store.upsert_task_spec(&spec).await.unwrap();
        assert_eq!(
            store.get_task_spec("spec-1").await.unwrap(),
            Some(spec.clone())
        );
        assert_eq!(store.list_task_specs("proj-1").await.unwrap(), vec![spec]);

        let race = RaceGroup {
            race_id: "race-1".to_owned(),
            project_id: "proj-1".to_owned(),
            prompt: "Optimize SQLite query latency".to_owned(),
            base_branch: "main".to_owned(),
            verification_action_id: "test".to_owned(),
            status: "ready_to_pick".to_owned(),
            winner_session_id: String::new(),
            contenders: vec![
                RaceContenderStatus {
                    session_id: "sess-c1".to_owned(),
                    provider_id: "claude_code".to_owned(),
                    profile_id: "p1".to_owned(),
                    model_id: "claude-sonnet-4-6".to_owned(),
                    reasoning_effort: "high".to_owned(),
                    worktree_path: "/repo/.worktree/race-1-1".to_owned(),
                    branch_name: "race/1-1".to_owned(),
                    status: SessionStatus::SESSION_STATUS_IDLE.into(),
                    duration_ms: 14_200,
                    files_changed: 3,
                    insertions: 48,
                    deletions: 12,
                    verification_exit_code: Some(0),
                    estimated_api_usd: 0.18,
                    ..Default::default()
                },
                RaceContenderStatus {
                    session_id: "sess-c2".to_owned(),
                    provider_id: "codex".to_owned(),
                    profile_id: "p2".to_owned(),
                    model_id: "gpt-5.3-codex".to_owned(),
                    reasoning_effort: "high".to_owned(),
                    worktree_path: "/repo/.worktree/race-1-2".to_owned(),
                    branch_name: "race/1-2".to_owned(),
                    status: SessionStatus::SESSION_STATUS_IDLE.into(),
                    duration_ms: 19_500,
                    files_changed: 4,
                    insertions: 65,
                    deletions: 20,
                    verification_exit_code: Some(1),
                    estimated_api_usd: 0.14,
                    ..Default::default()
                },
            ],
            created_unix_ms: 3_000,
            updated_unix_ms: 4_000,
            ..Default::default()
        };
        store.upsert_race_group(&race).await.unwrap();
        assert_eq!(
            store.get_race_group("race-1").await.unwrap(),
            Some(race.clone())
        );
        assert_eq!(store.list_race_groups("proj-1").await.unwrap(), vec![race]);
    }
}
