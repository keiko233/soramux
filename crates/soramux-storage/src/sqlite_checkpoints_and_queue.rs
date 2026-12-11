//! SQLite turn checkpoints, persistent FIFO prompt queue, and session goal/fork metadata (ADR 0017).

use soramux_core::proto::{PromptQueueState, QueuedPromptItem, Session, SessionCheckpoint};
use sqlx::Row as _;

use crate::{SqliteStore, StorageError};

/// Default bounded iteration limit when `/goal` is set without an explicit `max_iterations`.
pub const DEFAULT_GOAL_MAX_ITERATIONS: u32 = 5;
/// Hard ceiling on bounded `/goal` verification loops (ADR 0017 §3.1).
pub const MAX_GOAL_ITERATIONS_CAP: u32 = 20;

/// Stored goal-loop and session-fork metadata keyed by `session_id` (`session_goals`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionGoalMeta {
    /// Owning session identifier.
    pub session_id: String,
    /// Active bounded goal definition-of-done (`""` when inactive).
    pub goal: String,
    /// Completed verification iterations for the active goal.
    pub goal_iteration: u32,
    /// Maximum verification iterations (`0` when inactive, else `1..=20`).
    pub goal_max_iterations: u32,
    /// Whether the goal verification loop is paused.
    pub goal_paused: bool,
    /// True for read-only ephemeral `/side` child chats.
    pub is_side_chat: bool,
    /// Source session identifier when created via `ForkSession`.
    pub forked_from_session_id: String,
    /// Last metadata update timestamp in Unix milliseconds.
    pub updated_unix_ms: i64,
}

impl SessionGoalMeta {
    /// Projects stored turn/goal/fork metadata onto a wire [`Session`] message.
    pub fn apply_to_session(&self, session: &mut Session) {
        session.goal.clone_from(&self.goal);
        session.goal_iteration = self.goal_iteration;
        session.goal_max_iterations = self.goal_max_iterations;
        session.goal_paused = self.goal_paused;
        session.is_side_chat = self.is_side_chat;
        session
            .forked_from_session_id
            .clone_from(&self.forked_from_session_id);
    }
}

type SqliteRow = sqlx::sqlite::SqliteRow;

fn col_text(row: &SqliteRow, column: &str) -> Result<String, StorageError> {
    Ok(row.try_get::<String, _>(column)?)
}

fn col_i64(row: &SqliteRow, column: &str) -> Result<i64, StorageError> {
    Ok(row.try_get::<i64, _>(column)?)
}

fn col_bool(row: &SqliteRow, column: &str) -> Result<bool, StorageError> {
    Ok(col_i64(row, column)? != 0)
}

fn i64_from_u64(value: u64, field: &str) -> Result<i64, StorageError> {
    i64::try_from(value).map_err(|_| {
        StorageError::InvalidData(format!(
            "{field} value {value} does not fit into SQLite INTEGER"
        ))
    })
}

fn u64_from_i64(value: i64, field: &str) -> Result<u64, StorageError> {
    u64::try_from(value)
        .map_err(|_| StorageError::InvalidData(format!("{field} stored value {value} is negative")))
}

fn u32_from_i64(value: i64, field: &str) -> Result<u32, StorageError> {
    u32::try_from(value).map_err(|_| {
        StorageError::InvalidData(format!(
            "{field} stored value {value} does not fit into u32"
        ))
    })
}

fn checkpoint_from_row(row: &SqliteRow) -> Result<SessionCheckpoint, StorageError> {
    Ok(SessionCheckpoint {
        checkpoint_id: col_text(row, "checkpoint_id")?,
        session_id: col_text(row, "session_id")?,
        turn_number: u32_from_i64(
            col_i64(row, "turn_number")?,
            "session_checkpoints.turn_number",
        )?,
        phase: col_text(row, "phase")?,
        tree_oid: col_text(row, "tree_oid")?,
        commit_oid: col_text(row, "commit_oid")?,
        transcript_index: u64_from_i64(
            col_i64(row, "transcript_index")?,
            "session_checkpoints.transcript_index",
        )?,
        prompt_excerpt: col_text(row, "prompt_excerpt")?,
        files_changed: u32_from_i64(
            col_i64(row, "files_changed")?,
            "session_checkpoints.files_changed",
        )?,
        insertions: u32_from_i64(
            col_i64(row, "insertions")?,
            "session_checkpoints.insertions",
        )?,
        deletions: u32_from_i64(col_i64(row, "deletions")?, "session_checkpoints.deletions")?,
        created_unix_ms: col_i64(row, "created_unix_ms")?,
        ..Default::default()
    })
}

fn queued_prompt_from_row(row: &SqliteRow) -> Result<QueuedPromptItem, StorageError> {
    let attachment_ids: Vec<String> = serde_json::from_str(&col_text(row, "attachment_ids_json")?)?;
    let resource_paths: Vec<String> = serde_json::from_str(&col_text(row, "resource_paths_json")?)?;
    Ok(QueuedPromptItem {
        queue_id: col_text(row, "queue_id")?,
        session_id: col_text(row, "session_id")?,
        position: u32_from_i64(col_i64(row, "position")?, "session_prompt_queue.position")?,
        text: col_text(row, "text")?,
        attachment_ids,
        resource_paths,
        created_unix_ms: col_i64(row, "created_unix_ms")?,
        ..Default::default()
    })
}

fn goal_meta_from_row(row: &SqliteRow) -> Result<SessionGoalMeta, StorageError> {
    Ok(SessionGoalMeta {
        session_id: col_text(row, "session_id")?,
        goal: col_text(row, "goal")?,
        goal_iteration: u32_from_i64(
            col_i64(row, "goal_iteration")?,
            "session_goals.goal_iteration",
        )?,
        goal_max_iterations: u32_from_i64(
            col_i64(row, "goal_max_iterations")?,
            "session_goals.goal_max_iterations",
        )?,
        goal_paused: col_bool(row, "goal_paused")?,
        is_side_chat: col_bool(row, "is_side_chat")?,
        forked_from_session_id: col_text(row, "forked_from_session_id")?,
        updated_unix_ms: col_i64(row, "updated_unix_ms")?,
    })
}

async fn load_queue_in_tx(
    tx: &mut sqlx::SqliteConnection,
    session_id: &str,
) -> Result<Vec<QueuedPromptItem>, StorageError> {
    let rows = sqlx::query(
        "SELECT * FROM session_prompt_queue
         WHERE session_id = ?
         ORDER BY position ASC, created_unix_ms ASC, queue_id ASC",
    )
    .bind(session_id)
    .fetch_all(&mut *tx)
    .await?;
    rows.iter().map(queued_prompt_from_row).collect()
}

async fn renormalize_queue_in_tx(
    tx: &mut sqlx::SqliteConnection,
    session_id: &str,
    mut items: Vec<QueuedPromptItem>,
) -> Result<PromptQueueState, StorageError> {
    for (index, item) in items.iter_mut().enumerate() {
        let pos = u32::try_from(index)
            .map_err(|_| StorageError::InvalidData("prompt queue length exceeds u32".to_owned()))?;
        if item.position != pos {
            sqlx::query(
                "UPDATE session_prompt_queue
                 SET position = ?
                 WHERE session_id = ? AND queue_id = ?",
            )
            .bind(i64::from(pos))
            .bind(session_id)
            .bind(&item.queue_id)
            .execute(&mut *tx)
            .await?;
            item.position = pos;
        }
    }
    Ok(PromptQueueState {
        session_id: session_id.to_owned(),
        items,
        ..Default::default()
    })
}

/// Normalizes a requested `/goal` `max_iterations` count: `0` defaults to `5`, capped at `20`.
#[must_use]
pub const fn clamp_goal_max_iterations(requested: u32) -> u32 {
    if requested == 0 {
        DEFAULT_GOAL_MAX_ITERATIONS
    } else if requested > MAX_GOAL_ITERATIONS_CAP {
        MAX_GOAL_ITERATIONS_CAP
    } else {
        requested
    }
}

impl SqliteStore {
    /// Persists or updates a turn checkpoint record (`pre_turn`, `post_turn`, or `pre_rewind`).
    ///
    /// # Errors
    /// Returns [`StorageError`] if the row cannot be written or foreign-key constraints fail.
    pub async fn insert_checkpoint(
        &self,
        checkpoint: &SessionCheckpoint,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO session_checkpoints (
                checkpoint_id, session_id, turn_number, phase, tree_oid, commit_oid,
                transcript_index, prompt_excerpt, files_changed, insertions, deletions,
                created_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (checkpoint_id) DO UPDATE SET
                turn_number = excluded.turn_number,
                phase = excluded.phase,
                tree_oid = excluded.tree_oid,
                commit_oid = excluded.commit_oid,
                transcript_index = excluded.transcript_index,
                prompt_excerpt = excluded.prompt_excerpt,
                files_changed = excluded.files_changed,
                insertions = excluded.insertions,
                deletions = excluded.deletions,
                created_unix_ms = excluded.created_unix_ms",
        )
        .bind(&checkpoint.checkpoint_id)
        .bind(&checkpoint.session_id)
        .bind(i64::from(checkpoint.turn_number))
        .bind(&checkpoint.phase)
        .bind(&checkpoint.tree_oid)
        .bind(&checkpoint.commit_oid)
        .bind(i64_from_u64(
            checkpoint.transcript_index,
            "session_checkpoints.transcript_index",
        )?)
        .bind(&checkpoint.prompt_excerpt)
        .bind(i64::from(checkpoint.files_changed))
        .bind(i64::from(checkpoint.insertions))
        .bind(i64::from(checkpoint.deletions))
        .bind(checkpoint.created_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Fetches a single checkpoint scoped to `session_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure or corrupt integer fields.
    pub async fn get_checkpoint(
        &self,
        session_id: &str,
        checkpoint_id: &str,
    ) -> Result<Option<SessionCheckpoint>, StorageError> {
        let row = sqlx::query(
            "SELECT * FROM session_checkpoints
             WHERE session_id = ? AND checkpoint_id = ?",
        )
        .bind(session_id)
        .bind(checkpoint_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(checkpoint_from_row).transpose()
    }

    /// Lists all checkpoints recorded for `session_id` in chronological order.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure or corrupt integer fields.
    pub async fn list_checkpoints(
        &self,
        session_id: &str,
    ) -> Result<Vec<SessionCheckpoint>, StorageError> {
        let rows = sqlx::query(
            "SELECT * FROM session_checkpoints
             WHERE session_id = ?
             ORDER BY created_unix_ms ASC, turn_number ASC, checkpoint_id ASC",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(checkpoint_from_row).collect()
    }

    /// Computes the next 1-indexed prompt `turn_number` for `session_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure.
    pub async fn next_checkpoint_turn_number(&self, session_id: &str) -> Result<u32, StorageError> {
        let max_turn: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(turn_number), 0)
             FROM session_checkpoints
             WHERE session_id = ? AND phase IN ('pre_turn', 'post_turn')",
        )
        .bind(session_id)
        .fetch_one(&self.pool)
        .await?;
        let current = u32_from_i64(max_turn, "session_checkpoints.turn_number")?;
        Ok(current.saturating_add(1))
    }

    /// Returns the highest persisted `transcript_items.idx` for `session_id` (`0` when empty).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure.
    pub async fn latest_transcript_index(&self, session_id: &str) -> Result<u64, StorageError> {
        let max_idx: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(idx), 0)
             FROM transcript_items
             WHERE session_id = ?",
        )
        .bind(session_id)
        .fetch_one(&self.pool)
        .await?;
        u64_from_i64(max_idx, "transcript_items.idx")
    }

    /// Truncates `transcript_items` with `idx > target_transcript_index` and removes superseded
    /// `pre_turn`/`post_turn` checkpoints after the rewind target while preserving all
    /// `pre_rewind` safety backups.
    ///
    /// Returns the number of truncated transcript items.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the SQLite transaction fails.
    pub async fn truncate_session_after_checkpoint(
        &self,
        session_id: &str,
        target_transcript_index: u64,
        target_phase: &str,
        target_turn_number: u32,
    ) -> Result<u64, StorageError> {
        let idx = i64_from_u64(target_transcript_index, "transcript_items.idx")?;
        let mut tx = self.pool.begin().await?;

        let deleted_transcript = sqlx::query(
            "DELETE FROM transcript_items
             WHERE session_id = ? AND idx > ?",
        )
        .bind(session_id)
        .bind(idx)
        .execute(&mut *tx)
        .await?
        .rows_affected();

        if target_phase == "pre_turn" {
            // Rewinding to pre_turn N undoes turn N itself and all subsequent turns.
            sqlx::query(
                "DELETE FROM session_checkpoints
                 WHERE session_id = ?
                   AND phase != 'pre_rewind'
                   AND (transcript_index > ? OR turn_number >= ?)",
            )
            .bind(session_id)
            .bind(idx)
            .bind(i64::from(target_turn_number))
            .execute(&mut *tx)
            .await?;
        } else if target_phase == "post_turn" {
            // Rewinding to post_turn N keeps turn N's pre_turn + post_turn and drops later turns.
            sqlx::query(
                "DELETE FROM session_checkpoints
                 WHERE session_id = ?
                   AND phase != 'pre_rewind'
                   AND (transcript_index > ? OR turn_number > ?)",
            )
            .bind(session_id)
            .bind(idx)
            .bind(i64::from(target_turn_number))
            .execute(&mut *tx)
            .await?;
        } else {
            // Rewinding to a pre_rewind backup drops only checkpoints strictly ahead of its index.
            sqlx::query(
                "DELETE FROM session_checkpoints
                 WHERE session_id = ?
                   AND phase != 'pre_rewind'
                   AND transcript_index > ?",
            )
            .bind(session_id)
            .bind(idx)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(deleted_transcript)
    }

    /// Reads the ordered FIFO prompt queue for `session_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or JSON deserialization failure.
    pub async fn get_prompt_queue(
        &self,
        session_id: &str,
    ) -> Result<PromptQueueState, StorageError> {
        let rows = sqlx::query(
            "SELECT * FROM session_prompt_queue
             WHERE session_id = ?
             ORDER BY position ASC, created_unix_ms ASC, queue_id ASC",
        )
        .bind(session_id)
        .fetch_all(&self.pool)
        .await?;
        let items = rows
            .iter()
            .map(queued_prompt_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(PromptQueueState {
            session_id: session_id.to_owned(),
            items,
            ..Default::default()
        })
    }

    /// Appends a prompt item to the tail of `session_id`'s FIFO prompt queue and returns the
    /// updated [`PromptQueueState`].
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or JSON serialization failure.
    pub async fn enqueue_prompt_item(
        &self,
        session_id: &str,
        queue_id: &str,
        text: &str,
        attachment_ids: &[String],
        resource_paths: &[String],
        created_unix_ms: i64,
    ) -> Result<PromptQueueState, StorageError> {
        let attachment_ids_json = serde_json::to_string(attachment_ids)?;
        let resource_paths_json = serde_json::to_string(resource_paths)?;
        let mut tx = self.pool.begin().await?;
        let next_pos: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(position) + 1, 0)
             FROM session_prompt_queue
             WHERE session_id = ?",
        )
        .bind(session_id)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO session_prompt_queue (
                queue_id, session_id, position, text, attachment_ids_json,
                resource_paths_json, created_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(queue_id)
        .bind(session_id)
        .bind(next_pos)
        .bind(text)
        .bind(attachment_ids_json)
        .bind(resource_paths_json)
        .bind(created_unix_ms)
        .execute(&mut *tx)
        .await?;

        let items = load_queue_in_tx(&mut tx, session_id).await?;
        let state = renormalize_queue_in_tx(&mut tx, session_id, items).await?;
        tx.commit().await?;
        Ok(state)
    }

    /// Edits the text and/or reorders a queued prompt item in `session_id`'s queue, returning the
    /// updated item and normalized [`PromptQueueState`], or `Ok(None)` if `queue_id` does not
    /// belong to `session_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure.
    pub async fn update_queued_prompt_item(
        &self,
        session_id: &str,
        queue_id: &str,
        new_text: Option<&str>,
        new_position: Option<u32>,
    ) -> Result<Option<(QueuedPromptItem, PromptQueueState)>, StorageError> {
        let mut tx = self.pool.begin().await?;
        let mut items = load_queue_in_tx(&mut tx, session_id).await?;
        let Some(current_idx) = items.iter().position(|item| item.queue_id == queue_id) else {
            return Ok(None);
        };

        if let Some(text) = new_text {
            sqlx::query(
                "UPDATE session_prompt_queue
                 SET text = ?
                 WHERE session_id = ? AND queue_id = ?",
            )
            .bind(text)
            .bind(session_id)
            .bind(queue_id)
            .execute(&mut *tx)
            .await?;
            if let Some(slot) = items.get_mut(current_idx) {
                text.clone_into(&mut slot.text);
            }
        }

        if let Some(target_pos) = new_position
            && !items.is_empty()
        {
            let removed = items.remove(current_idx);
            let clamped = usize::try_from(target_pos)
                .unwrap_or(items.len())
                .min(items.len());
            items.insert(clamped, removed);
        }

        let state = renormalize_queue_in_tx(&mut tx, session_id, items).await?;
        tx.commit().await?;
        let updated = state
            .items
            .iter()
            .find(|item| item.queue_id == queue_id)
            .cloned();
        Ok(updated.map(|item| (item, state)))
    }

    /// Removes `queue_id` from `session_id`'s prompt queue and renormalizes remaining positions.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure.
    pub async fn delete_queued_prompt_item(
        &self,
        session_id: &str,
        queue_id: &str,
    ) -> Result<Option<(QueuedPromptItem, PromptQueueState)>, StorageError> {
        let mut tx = self.pool.begin().await?;
        let mut items = load_queue_in_tx(&mut tx, session_id).await?;
        let Some(idx) = items.iter().position(|item| item.queue_id == queue_id) else {
            return Ok(None);
        };
        let removed = items.remove(idx);
        sqlx::query("DELETE FROM session_prompt_queue WHERE session_id = ? AND queue_id = ?")
            .bind(session_id)
            .bind(queue_id)
            .execute(&mut *tx)
            .await?;
        let state = renormalize_queue_in_tx(&mut tx, session_id, items).await?;
        tx.commit().await?;
        Ok(Some((removed, state)))
    }

    /// Atomically pops the oldest/head prompt (`position = 0`) from `session_id`'s queue and
    /// renormalizes remaining items.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure.
    pub async fn pop_next_queued_prompt(
        &self,
        session_id: &str,
    ) -> Result<Option<(QueuedPromptItem, PromptQueueState)>, StorageError> {
        let mut tx = self.pool.begin().await?;
        let mut items = load_queue_in_tx(&mut tx, session_id).await?;
        if items.is_empty() {
            return Ok(None);
        }
        let head = items.remove(0);
        sqlx::query("DELETE FROM session_prompt_queue WHERE session_id = ? AND queue_id = ?")
            .bind(session_id)
            .bind(&head.queue_id)
            .execute(&mut *tx)
            .await?;
        let state = renormalize_queue_in_tx(&mut tx, session_id, items).await?;
        tx.commit().await?;
        Ok(Some((head, state)))
    }

    /// Reads stored `/goal` and fork/side-chat metadata for `session_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure.
    pub async fn get_session_goal_meta(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionGoalMeta>, StorageError> {
        let row = sqlx::query("SELECT * FROM session_goals WHERE session_id = ?")
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(goal_meta_from_row).transpose()
    }

    /// Upserts `/goal` and fork/side-chat metadata for `session_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure.
    pub async fn upsert_session_goal_meta(
        &self,
        meta: &SessionGoalMeta,
    ) -> Result<(), StorageError> {
        sqlx::query(
            "INSERT INTO session_goals (
                session_id, goal, goal_iteration, goal_max_iterations, goal_paused,
                is_side_chat, forked_from_session_id, updated_unix_ms
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (session_id) DO UPDATE SET
                goal = excluded.goal,
                goal_iteration = excluded.goal_iteration,
                goal_max_iterations = excluded.goal_max_iterations,
                goal_paused = excluded.goal_paused,
                is_side_chat = excluded.is_side_chat,
                forked_from_session_id = excluded.forked_from_session_id,
                updated_unix_ms = excluded.updated_unix_ms",
        )
        .bind(&meta.session_id)
        .bind(&meta.goal)
        .bind(i64::from(meta.goal_iteration))
        .bind(i64::from(meta.goal_max_iterations))
        .bind(meta.goal_paused)
        .bind(meta.is_side_chat)
        .bind(&meta.forked_from_session_id)
        .bind(meta.updated_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Updates the bounded `/goal` state for `session_id` while preserving any fork/side-chat
    /// flags recorded on the session.
    ///
    /// An empty trimmed `goal` clears the goal loop. Non-empty `goal` defaults `max_iterations`
    /// (`0 -> 5`) and caps it at `20`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure.
    pub async fn set_session_goal(
        &self,
        session_id: &str,
        goal: &str,
        max_iterations: u32,
        paused: bool,
        now_unix_ms: i64,
    ) -> Result<SessionGoalMeta, StorageError> {
        let existing = self.get_session_goal_meta(session_id).await?;
        let trimmed = goal.trim();
        let next = if trimmed.is_empty() {
            SessionGoalMeta {
                session_id: session_id.to_owned(),
                goal: String::new(),
                goal_iteration: 0,
                goal_max_iterations: 0,
                goal_paused: false,
                is_side_chat: existing.as_ref().is_some_and(|m| m.is_side_chat),
                forked_from_session_id: existing.map_or_default(|m| m.forked_from_session_id),
                updated_unix_ms: now_unix_ms,
            }
        } else {
            let max_iters = clamp_goal_max_iterations(max_iterations);
            let keep_iteration = existing
                .as_ref()
                .filter(|m| m.goal == trimmed)
                .map_or(0, |m| m.goal_iteration.min(max_iters));
            SessionGoalMeta {
                session_id: session_id.to_owned(),
                goal: trimmed.to_owned(),
                goal_iteration: keep_iteration,
                goal_max_iterations: max_iters,
                goal_paused: paused,
                is_side_chat: existing.as_ref().is_some_and(|m| m.is_side_chat),
                forked_from_session_id: existing.map_or_default(|m| m.forked_from_session_id),
                updated_unix_ms: now_unix_ms,
            }
        };
        self.upsert_session_goal_meta(&next).await?;
        Ok(next)
    }

    /// Increments `goal_iteration` (when `increment == true`) and/or marks `goal_paused` for an
    /// active `/goal` loop.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure.
    pub async fn advance_session_goal_iteration(
        &self,
        session_id: &str,
        increment: bool,
        pause: bool,
        now_unix_ms: i64,
    ) -> Result<Option<SessionGoalMeta>, StorageError> {
        let Some(mut meta) = self.get_session_goal_meta(session_id).await? else {
            return Ok(None);
        };
        if meta.goal.is_empty() {
            return Ok(Some(meta));
        }
        if increment {
            meta.goal_iteration = meta.goal_iteration.saturating_add(1);
        }
        if pause {
            meta.goal_paused = true;
        }
        meta.updated_unix_ms = now_unix_ms;
        self.upsert_session_goal_meta(&meta).await?;
        Ok(Some(meta))
    }

    /// Records `is_side_chat` and `forked_from_session_id` for a forked or `/side` session while
    /// preserving any existing goal configuration.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure.
    pub async fn set_session_fork_meta(
        &self,
        session_id: &str,
        is_side_chat: bool,
        forked_from_session_id: &str,
        now_unix_ms: i64,
    ) -> Result<SessionGoalMeta, StorageError> {
        let existing = self.get_session_goal_meta(session_id).await?;
        let next = SessionGoalMeta {
            session_id: session_id.to_owned(),
            goal: existing.as_ref().map_or_default(|m| m.goal.clone()),
            goal_iteration: existing.as_ref().map_or(0, |m| m.goal_iteration),
            goal_max_iterations: existing.as_ref().map_or(0, |m| m.goal_max_iterations),
            goal_paused: existing.as_ref().is_some_and(|m| m.goal_paused),
            is_side_chat,
            forked_from_session_id: forked_from_session_id.to_owned(),
            updated_unix_ms: now_unix_ms,
        };
        self.upsert_session_goal_meta(&next).await?;
        Ok(next)
    }

    /// Hydrates `Session` fields `28..=33` (`goal`, `goal_iteration`, `goal_max_iterations`,
    /// `goal_paused`, `is_side_chat`, `forked_from_session_id`) from `session_goals`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failure.
    pub async fn hydrate_session_turn_meta(
        &self,
        session: &mut Session,
    ) -> Result<(), StorageError> {
        if let Some(meta) = self.get_session_goal_meta(&session.session_id).await? {
            meta.apply_to_session(session);
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "unit tests assert directly on temporary SQLite fixtures"
)]
mod tests {
    use soramux_core::proto::{
        AcpUpdate, AgentProvider, AgentTransport, ClusterRef, RuntimeKind, RuntimeMode, Session,
        SessionCheckpoint, SessionStatus,
    };
    use soramux_core::storage::{
        ClusterRecord, ClusterStore as _, SessionStore as _, TranscriptStore as _,
    };

    use super::*;

    async fn fixture_store() -> (tempfile::TempDir, SqliteStore) {
        let dir = tempfile::tempdir().unwrap();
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
                created_unix_ms: 1,
                updated_unix_ms: 1,
            })
            .await
            .unwrap();
        let session = Session {
            session_id: "sess-1".to_owned(),
            cluster_id: "local".to_owned(),
            title: "Test Session".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
            provider_id: "terminal".to_owned(),
            runtime_kind: RuntimeKind::RUNTIME_KIND_HOST.into(),
            working_dir: "/tmp".to_owned(),
            status: SessionStatus::SESSION_STATUS_IDLE.into(),
            transport: AgentTransport::AGENT_TRANSPORT_TERMINAL.into(),
            runtime_mode: RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED.into(),
            created_unix_ms: 10,
            updated_unix_ms: 10,
            ..Default::default()
        };
        store.upsert_session(&session, None, None).await.unwrap();
        (dir, store)
    }

    fn sample_checkpoint(
        id: &str,
        turn: u32,
        phase: &str,
        transcript_index: u64,
        created_unix_ms: i64,
    ) -> SessionCheckpoint {
        SessionCheckpoint {
            checkpoint_id: id.to_owned(),
            session_id: "sess-1".to_owned(),
            turn_number: turn,
            phase: phase.to_owned(),
            tree_oid: format!("tree-{id}"),
            commit_oid: format!("commit-{id}"),
            transcript_index,
            prompt_excerpt: format!("turn {turn}"),
            created_unix_ms,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn checkpoints_insert_list_turn_number_and_rewind_truncation() {
        let (_dir, store) = fixture_store().await;
        assert_eq!(
            store.next_checkpoint_turn_number("sess-1").await.unwrap(),
            1
        );

        for idx in 1..=6_u64 {
            store
                .append_transcript(&AcpUpdate {
                    session_id: "sess-1".to_owned(),
                    index: idx,
                    kind: "agent_message_chunk".to_owned(),
                    update_json: format!(r#"{{"idx":{idx}}}"#),
                    acp_protocol_version: 1,
                    unix_ms: i64::try_from(idx).unwrap() * 10,
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        assert_eq!(store.latest_transcript_index("sess-1").await.unwrap(), 6);

        let ckpts = [
            sample_checkpoint("ckpt-1-pre", 1, "pre_turn", 0, 100),
            sample_checkpoint("ckpt-1-post", 1, "post_turn", 3, 200),
            sample_checkpoint("ckpt-2-pre", 2, "pre_turn", 3, 300),
            sample_checkpoint("ckpt-2-post", 2, "post_turn", 6, 400),
            sample_checkpoint("ckpt-backup-1", 2, "pre_rewind", 6, 500),
        ];
        for ckpt in &ckpts {
            store.insert_checkpoint(ckpt).await.unwrap();
        }
        assert_eq!(
            store.next_checkpoint_turn_number("sess-1").await.unwrap(),
            3
        );

        // Rewinding to Turn 2 `pre_turn` (transcript_index = 3) removes Turn 2 transcript rows
        // (4..=6) and Turn 2 checkpoints while keeping Turn 1 and `pre_rewind`.
        let deleted = store
            .truncate_session_after_checkpoint("sess-1", 3, "pre_turn", 2)
            .await
            .unwrap();
        assert_eq!(deleted, 3);
        assert_eq!(store.latest_transcript_index("sess-1").await.unwrap(), 3);

        let remaining = store.list_checkpoints("sess-1").await.unwrap();
        let ids: Vec<&str> = remaining.iter().map(|c| c.checkpoint_id.as_str()).collect();
        assert_eq!(ids, vec!["ckpt-1-pre", "ckpt-1-post", "ckpt-backup-1"]);
        assert_eq!(
            store.next_checkpoint_turn_number("sess-1").await.unwrap(),
            2
        );
    }

    #[tokio::test]
    async fn prompt_queue_fifo_edit_reorder_pop_and_delete() {
        let (_dir, store) = fixture_store().await;

        store
            .enqueue_prompt_item(
                "sess-1",
                "q-1",
                "First follow-up",
                &["att-1".to_owned()],
                &["src/lib.rs".to_owned()],
                100,
            )
            .await
            .unwrap();
        store
            .enqueue_prompt_item("sess-1", "q-2", "Second follow-up", &[], &[], 200)
            .await
            .unwrap();
        let state = store
            .enqueue_prompt_item("sess-1", "q-3", "Third follow-up", &[], &[], 300)
            .await
            .unwrap();
        assert_eq!(state.items.len(), 3);
        assert_eq!(state.items[0].queue_id, "q-1");
        assert_eq!(state.items[0].position, 0);
        assert_eq!(state.items[0].attachment_ids, vec!["att-1"]);
        assert_eq!(state.items[0].resource_paths, vec!["src/lib.rs"]);
        assert_eq!(state.items[2].position, 2);

        // Edit text and promote q-3 to position 0.
        let (updated, reordered) = store
            .update_queued_prompt_item("sess-1", "q-3", Some("Promoted third"), Some(0))
            .await
            .unwrap()
            .expect("q-3 exists");
        assert_eq!(updated.text, "Promoted third");
        assert_eq!(updated.position, 0);
        let order: Vec<(&str, u32)> = reordered
            .items
            .iter()
            .map(|i| (i.queue_id.as_str(), i.position))
            .collect();
        assert_eq!(order, vec![("q-3", 0), ("q-1", 1), ("q-2", 2)]);

        // Pop head returns q-3 and renormalizes remaining items to 0..2.
        let (head, after_pop) = store
            .pop_next_queued_prompt("sess-1")
            .await
            .unwrap()
            .expect("head exists");
        assert_eq!(head.queue_id, "q-3");
        assert_eq!(after_pop.items.len(), 2);
        assert_eq!(after_pop.items[0].queue_id, "q-1");
        assert_eq!(after_pop.items[0].position, 0);
        assert_eq!(after_pop.items[1].queue_id, "q-2");
        assert_eq!(after_pop.items[1].position, 1);

        // Delete q-1 leaves q-2 at position 0.
        let (removed, after_del) = store
            .delete_queued_prompt_item("sess-1", "q-1")
            .await
            .unwrap()
            .expect("q-1 exists");
        assert_eq!(removed.queue_id, "q-1");
        assert_eq!(after_del.items.len(), 1);
        assert_eq!(after_del.items[0].queue_id, "q-2");
        assert_eq!(after_del.items[0].position, 0);
    }

    #[tokio::test]
    async fn session_goal_clamping_fork_meta_and_cascade_cleanup() {
        let (_dir, store) = fixture_store().await;

        // Default max_iterations = 5 when 0 is passed.
        let meta = store
            .set_session_goal("sess-1", "  cargo test --workspace passes  ", 0, false, 100)
            .await
            .unwrap();
        assert_eq!(meta.goal, "cargo test --workspace passes");
        assert_eq!(meta.goal_max_iterations, 5);
        assert_eq!(meta.goal_iteration, 0);
        assert!(!meta.goal_paused);

        // Advance iteration and then cap max_iterations at 20 while preserving fork metadata.
        store
            .set_session_fork_meta("sess-1", true, "parent-0", 120)
            .await
            .unwrap();
        store
            .advance_session_goal_iteration("sess-1", true, false, 130)
            .await
            .unwrap();
        let capped = store
            .set_session_goal("sess-1", "cargo test --workspace passes", 99, true, 140)
            .await
            .unwrap();
        assert_eq!(capped.goal_max_iterations, 20);
        assert_eq!(capped.goal_iteration, 1);
        assert!(capped.goal_paused);
        assert!(capped.is_side_chat);
        assert_eq!(capped.forked_from_session_id, "parent-0");

        let mut session = store.get_session("sess-1").await.unwrap().unwrap();
        store.hydrate_session_turn_meta(&mut session).await.unwrap();
        assert_eq!(session.goal, "cargo test --workspace passes");
        assert_eq!(session.goal_iteration, 1);
        assert_eq!(session.goal_max_iterations, 20);
        assert!(session.goal_paused);
        assert!(session.is_side_chat);
        assert_eq!(session.forked_from_session_id, "parent-0");

        // Enqueue an item and checkpoint, then delete_session -> ON DELETE CASCADE cleans all 3 tables.
        store
            .enqueue_prompt_item("sess-1", "q-cascade", "queued", &[], &[], 150)
            .await
            .unwrap();
        store
            .insert_checkpoint(&sample_checkpoint("ckpt-cascade", 1, "pre_turn", 0, 150))
            .await
            .unwrap();

        store.delete_session("sess-1").await.unwrap();
        assert_eq!(store.list_checkpoints("sess-1").await.unwrap().len(), 0);
        assert_eq!(
            store.get_prompt_queue("sess-1").await.unwrap().items.len(),
            0
        );
        assert!(
            store
                .get_session_goal_meta("sess-1")
                .await
                .unwrap()
                .is_none()
        );
    }
}
