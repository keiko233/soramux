-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Initial hybrid-storage schema (docs/architecture/storage-hybrid.md).
--
-- All ids are UUIDv7 strings unless noted; all timestamps are Unix milliseconds.

CREATE TABLE clusters (
    cluster_id TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    os TEXT NOT NULL,
    arch TEXT NOT NULL,
    daemon_version TEXT,
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL
);

CREATE TABLE peers (
    cluster_id TEXT PRIMARY KEY,
    endpoint_url TEXT NOT NULL,
    ed25519_pubkey TEXT NOT NULL,
    alias TEXT,
    online INTEGER NOT NULL DEFAULT 0,
    last_seen_unix_ms INTEGER,
    rtt_ms INTEGER,
    auth_token TEXT,
    created_unix_ms INTEGER NOT NULL
);

CREATE TABLE projects (
    project_id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL REFERENCES clusters (cluster_id),
    name TEXT NOT NULL,
    repo_root TEXT NOT NULL,
    default_runtime TEXT NOT NULL,
    share_rust_build_cache INTEGER NOT NULL DEFAULT 0,
    build_cache_mode TEXT,
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL,
    UNIQUE (cluster_id, repo_root)
);

CREATE TABLE account_profiles (
    profile_id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL REFERENCES clusters (cluster_id),
    name TEXT NOT NULL,
    provider TEXT NOT NULL,
    isolated_config_dir TEXT NOT NULL,
    extra_env_json TEXT NOT NULL DEFAULT '{}',
    auth_ready INTEGER NOT NULL DEFAULT 0,
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL,
    UNIQUE (cluster_id, provider, name)
);

CREATE TABLE sessions (
    session_id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL REFERENCES clusters (cluster_id),
    title TEXT NOT NULL,
    provider TEXT NOT NULL,
    profile_id TEXT NOT NULL REFERENCES account_profiles (profile_id),
    runtime_kind TEXT NOT NULL,
    container_id TEXT,
    project_id TEXT REFERENCES projects (project_id),
    working_dir TEXT NOT NULL,
    git_branch TEXT,
    is_worktree INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    parent_session_id TEXT REFERENCES sessions (session_id),
    failure_reason TEXT,
    transport TEXT NOT NULL,
    acp_session_id TEXT,
    current_mode_id TEXT,
    acp_init_json TEXT,
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL,
    stopped_unix_ms INTEGER
);

CREATE INDEX idx_sessions_cluster_status_updated
    ON sessions (cluster_id, status, updated_unix_ms);
CREATE INDEX idx_sessions_project_status ON sessions (project_id, status);

CREATE TABLE worktrees (
    worktree_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects (project_id),
    path TEXT NOT NULL,
    branch TEXT NOT NULL,
    bound_session_id TEXT REFERENCES sessions (session_id),
    locked INTEGER NOT NULL DEFAULT 0,
    lock_owner TEXT,
    created_unix_ms INTEGER NOT NULL,
    last_analyzed_unix_ms INTEGER,
    disk_bytes INTEGER,
    is_dirty INTEGER,
    unmerged_commits INTEGER,
    UNIQUE (path)
);

CREATE INDEX idx_worktrees_project ON worktrees (project_id);

CREATE TABLE transcript_items (
    session_id TEXT NOT NULL REFERENCES sessions (session_id),
    idx INTEGER NOT NULL,
    kind TEXT NOT NULL,
    update_json TEXT NOT NULL,
    acp_protocol_version INTEGER NOT NULL DEFAULT 0,
    unix_ms INTEGER NOT NULL,
    PRIMARY KEY (session_id, idx)
);

CREATE TABLE asks (
    ask_id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL REFERENCES clusters (cluster_id),
    session_id TEXT NOT NULL REFERENCES sessions (session_id),
    question TEXT NOT NULL,
    suggested_options_json TEXT NOT NULL DEFAULT '[]',
    blocking INTEGER NOT NULL DEFAULT 0,
    kind TEXT NOT NULL DEFAULT 'ASK_KIND_QUESTION',
    options_json TEXT NOT NULL DEFAULT '[]',
    selected_option_id TEXT,
    acp_tool_call_json TEXT,
    acp_schema_json TEXT,
    cancelled INTEGER NOT NULL DEFAULT 0,
    resolved INTEGER NOT NULL DEFAULT 0,
    answer TEXT,
    resolved_by_client TEXT,
    created_unix_ms INTEGER NOT NULL,
    resolved_unix_ms INTEGER
);

CREATE INDEX idx_asks_session_resolved_created
    ON asks (session_id, resolved, created_unix_ms);

CREATE TABLE messages (
    message_id TEXT PRIMARY KEY,
    from_cluster_id TEXT NOT NULL,
    from_session_id TEXT NOT NULL,
    to_cluster_id TEXT NOT NULL,
    to_session_id TEXT NOT NULL,
    body TEXT NOT NULL,
    artifact_paths_json TEXT NOT NULL DEFAULT '[]',
    created_unix_ms INTEGER NOT NULL
);

CREATE INDEX idx_messages_to_session_created
    ON messages (to_session_id, created_unix_ms);
CREATE INDEX idx_messages_from_session_created
    ON messages (from_session_id, created_unix_ms);

CREATE TABLE task_reports (
    report_id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions (session_id),
    state TEXT NOT NULL,
    summary TEXT NOT NULL,
    artifact_paths_json TEXT NOT NULL DEFAULT '[]',
    created_unix_ms INTEGER NOT NULL
);

CREATE INDEX idx_task_reports_session_created
    ON task_reports (session_id, created_unix_ms);

CREATE TABLE usage_turns (
    usage_turn_id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    profile_id TEXT NOT NULL,
    model TEXT NOT NULL,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens INTEGER NOT NULL DEFAULT 0,
    estimated_api_usd REAL,
    timestamp_unix_ms INTEGER NOT NULL,
    source_path TEXT
);

CREATE INDEX idx_usage_turns_rollup
    ON usage_turns (provider, profile_id, model, timestamp_unix_ms);
