-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Turn checkpoints, server-side FIFO prompt queue, and session goal/fork metadata (ADR 0017).

CREATE TABLE session_checkpoints (
    checkpoint_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions (session_id) ON DELETE CASCADE,
    turn_number INTEGER NOT NULL,
    phase TEXT NOT NULL,
    tree_oid TEXT NOT NULL DEFAULT '',
    commit_oid TEXT NOT NULL DEFAULT '',
    transcript_index INTEGER NOT NULL DEFAULT 0,
    prompt_excerpt TEXT NOT NULL DEFAULT '',
    files_changed INTEGER NOT NULL DEFAULT 0,
    insertions INTEGER NOT NULL DEFAULT 0,
    deletions INTEGER NOT NULL DEFAULT 0,
    created_unix_ms INTEGER NOT NULL
);

CREATE INDEX idx_session_checkpoints_session_turn
    ON session_checkpoints (session_id, created_unix_ms ASC, turn_number ASC);

CREATE TABLE session_prompt_queue (
    queue_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions (session_id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    text TEXT NOT NULL DEFAULT '',
    attachment_ids_json TEXT NOT NULL DEFAULT '[]',
    resource_paths_json TEXT NOT NULL DEFAULT '[]',
    created_unix_ms INTEGER NOT NULL
);

CREATE INDEX idx_session_prompt_queue_session_pos
    ON session_prompt_queue (session_id, position ASC, created_unix_ms ASC);

CREATE TABLE session_goals (
    session_id TEXT PRIMARY KEY REFERENCES sessions (session_id) ON DELETE CASCADE,
    goal TEXT NOT NULL DEFAULT '',
    goal_iteration INTEGER NOT NULL DEFAULT 0,
    goal_max_iterations INTEGER NOT NULL DEFAULT 0,
    goal_paused INTEGER NOT NULL DEFAULT 0,
    is_side_chat INTEGER NOT NULL DEFAULT 0,
    forked_from_session_id TEXT NOT NULL DEFAULT '',
    updated_unix_ms INTEGER NOT NULL
);
