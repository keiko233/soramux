-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ADR 0011: session RuntimeMode and persisted delegated subagent tasks.

-- RuntimeMode enum value (0 = UNSPECIFIED, resolved by the daemon at creation).
ALTER TABLE sessions ADD COLUMN runtime_mode INTEGER NOT NULL DEFAULT 0;

CREATE TABLE delegated_tasks (
    task_id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL,
    -- Parent may live on a remote peer (cross-cluster delegation), so no FK.
    parent_session_id TEXT NOT NULL,
    child_session_id TEXT NOT NULL DEFAULT '',
    -- NULL when the caller supplied no idempotency key.
    client_request_id TEXT,
    role TEXT NOT NULL DEFAULT 'general',
    title TEXT NOT NULL DEFAULT '',
    isolation TEXT NOT NULL,
    work_state TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    artifact_paths_json TEXT NOT NULL DEFAULT '[]',
    delivered INTEGER NOT NULL DEFAULT 0,
    provider_id TEXT NOT NULL DEFAULT '',
    model_id TEXT NOT NULL DEFAULT '',
    reasoning_effort TEXT NOT NULL DEFAULT '',
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL,
    completed_unix_ms INTEGER NOT NULL DEFAULT 0
);

CREATE UNIQUE INDEX idx_delegated_tasks_parent_request
    ON delegated_tasks (parent_session_id, client_request_id)
    WHERE client_request_id IS NOT NULL;
CREATE INDEX idx_delegated_tasks_parent_created
    ON delegated_tasks (parent_session_id, created_unix_ms);
CREATE INDEX idx_delegated_tasks_child ON delegated_tasks (child_session_id);
