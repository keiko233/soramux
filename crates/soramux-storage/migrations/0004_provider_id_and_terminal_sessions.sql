-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ADR 0010: add sessions.provider_id, make sessions.profile_id nullable for
-- standalone Terminal sessions, and persist custom agents / installed adapters.
--
-- sqlx runs migrations inside a transaction unless the first line is
-- `-- no-transaction`; PRAGMA foreign_keys is a no-op inside a transaction, and
-- dropping `sessions` fails while five foreign keys still reference it. This
-- migration therefore performs SQLite's documented FK-safe table rebuild:
-- disable enforcement, rebuild, verify with `pragma_foreign_key_check` before
-- COMMIT, and re-enable enforcement afterwards.

PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;

CREATE TABLE sessions_new (
    session_id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL REFERENCES clusters (cluster_id),
    title TEXT NOT NULL,
    provider TEXT NOT NULL,
    provider_id TEXT NOT NULL DEFAULT '',
    -- Nullable for standalone Terminal sessions without an account profile.
    profile_id TEXT REFERENCES account_profiles (profile_id),
    runtime_kind TEXT NOT NULL,
    container_id TEXT,
    project_id TEXT REFERENCES projects (project_id),
    working_dir TEXT NOT NULL,
    git_branch TEXT,
    is_worktree INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    -- Self-referential FK keeps naming `sessions` so it still resolves after the rename.
    parent_session_id TEXT REFERENCES sessions (session_id),
    failure_reason TEXT,
    transport TEXT NOT NULL,
    acp_session_id TEXT,
    current_mode_id TEXT,
    acp_init_json TEXT,
    model_id TEXT,
    reasoning_effort TEXT,
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL,
    stopped_unix_ms INTEGER
);

INSERT INTO sessions_new (
    session_id, cluster_id, title, provider, provider_id, profile_id, runtime_kind,
    container_id, project_id, working_dir, git_branch, is_worktree, status,
    parent_session_id, failure_reason, transport, acp_session_id, current_mode_id,
    acp_init_json, model_id, reasoning_effort, created_unix_ms, updated_unix_ms,
    stopped_unix_ms
)
SELECT
    session_id, cluster_id, title, provider,
    CASE provider
        WHEN 'AGENT_PROVIDER_CLAUDE_CODE' THEN 'claude_code'
        WHEN 'AGENT_PROVIDER_CODEX' THEN 'codex'
        WHEN 'AGENT_PROVIDER_ANTIGRAVITY' THEN 'antigravity'
        WHEN 'AGENT_PROVIDER_OPENCODE' THEN 'opencode'
        WHEN 'AGENT_PROVIDER_CURSOR' THEN 'cursor'
        ELSE ''
    END,
    profile_id, runtime_kind, container_id, project_id, working_dir, git_branch,
    is_worktree, status, parent_session_id, failure_reason, transport,
    acp_session_id, current_mode_id, acp_init_json, model_id, reasoning_effort,
    created_unix_ms, updated_unix_ms, stopped_unix_ms
FROM sessions;

DROP TABLE sessions;
ALTER TABLE sessions_new RENAME TO sessions;

CREATE INDEX idx_sessions_cluster_status_updated
    ON sessions (cluster_id, status, updated_unix_ms);
CREATE INDEX idx_sessions_project_status ON sessions (project_id, status);

CREATE TABLE custom_agents (
    slug TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    transport TEXT NOT NULL,
    command_json TEXT NOT NULL,
    env_json TEXT NOT NULL DEFAULT '{}',
    config_dir_env TEXT,
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL
);

-- Paths are relative to `<data_dir>/tools/`.
CREATE TABLE installed_adapters (
    agent_id TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    display_name TEXT NOT NULL,
    version TEXT NOT NULL,
    target TEXT NOT NULL,
    distribution_kind TEXT NOT NULL,
    entry_rel_path TEXT NOT NULL,
    args_json TEXT NOT NULL DEFAULT '[]',
    env_json TEXT NOT NULL DEFAULT '{}',
    sha256 TEXT,
    installed_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (agent_id, version, target)
);

-- SQLite's 12-step rebuild requires the FK check before COMMIT. sqlx executes
-- the script without inspecting result rows, so abort from a temporary trigger
-- when `PRAGMA foreign_key_check` reports any violation.
CREATE TEMP TABLE _fk_guard_0004 (x INTEGER);
CREATE TEMP TRIGGER _fk_guard_0004_t BEFORE INSERT ON _fk_guard_0004
WHEN EXISTS (SELECT 1 FROM pragma_foreign_key_check)
BEGIN SELECT RAISE(ABORT, 'migration 0004: foreign key violation'); END;
INSERT INTO _fk_guard_0004 VALUES (1);
DROP TRIGGER _fk_guard_0004_t;
DROP TABLE _fk_guard_0004;

COMMIT;
PRAGMA foreign_keys = ON;
