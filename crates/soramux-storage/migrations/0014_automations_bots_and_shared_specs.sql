-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ADR 0020: Autonomous bots, automation runs, PR CI watches, webhook replay deduplication,
-- shared TaskSpec artifacts, and parallel RaceGroup runs.

CREATE TABLE automation_bots (
    bot_id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    project_id TEXT NOT NULL DEFAULT '',
    provider_id TEXT NOT NULL DEFAULT '',
    profile_id TEXT NOT NULL DEFAULT '',
    model_id TEXT NOT NULL DEFAULT '',
    reasoning_effort TEXT NOT NULL DEFAULT '',
    runtime_kind INTEGER NOT NULL DEFAULT 0,
    runtime_mode INTEGER NOT NULL DEFAULT 0,
    trigger_kind INTEGER NOT NULL DEFAULT 0,
    cron_expr TEXT NOT NULL DEFAULT '',
    timezone TEXT NOT NULL DEFAULT 'UTC',
    prompt_template TEXT NOT NULL DEFAULT '',
    create_worktree INTEGER NOT NULL DEFAULT 1,
    enabled INTEGER NOT NULL DEFAULT 1,
    next_run_unix_ms INTEGER NOT NULL DEFAULT 0,
    last_run_unix_ms INTEGER NOT NULL DEFAULT 0,
    concurrency_policy TEXT NOT NULL DEFAULT 'skip_if_running',
    webhook_secret TEXT NOT NULL DEFAULT '',
    webhook_secret_sha256 TEXT NOT NULL DEFAULT '',
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL
);

CREATE INDEX idx_automation_bots_project
    ON automation_bots (project_id);
CREATE INDEX idx_automation_bots_enabled_next_run
    ON automation_bots (enabled, trigger_kind, next_run_unix_ms);

CREATE TABLE automation_runs (
    run_id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL REFERENCES automation_bots (bot_id) ON DELETE CASCADE,
    session_id TEXT NOT NULL DEFAULT '',
    trigger_kind INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    started_unix_ms INTEGER NOT NULL,
    completed_unix_ms INTEGER NOT NULL DEFAULT 0,
    summary TEXT NOT NULL DEFAULT ''
);

CREATE INDEX idx_automation_runs_bot_started
    ON automation_runs (bot_id, started_unix_ms DESC);
CREATE INDEX idx_automation_runs_started
    ON automation_runs (started_unix_ms DESC);

CREATE TABLE session_pr_watches (
    session_id TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 0,
    poll_interval_seconds INTEGER NOT NULL DEFAULT 0,
    last_ci_status TEXT NOT NULL DEFAULT '',
    last_checked_unix_ms INTEGER NOT NULL DEFAULT 0,
    wakeups_triggered INTEGER NOT NULL DEFAULT 0,
    updated_unix_ms INTEGER NOT NULL
);

CREATE TABLE webhook_deliveries (
    bot_id TEXT NOT NULL,
    delivery_id TEXT NOT NULL,
    received_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (bot_id, delivery_id)
);

CREATE INDEX idx_webhook_deliveries_received
    ON webhook_deliveries (received_unix_ms);

CREATE TABLE task_specs (
    spec_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    spec_markdown TEXT NOT NULL DEFAULT '',
    version INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'draft',
    tickets_json TEXT NOT NULL DEFAULT '[]',
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL
);

CREATE INDEX idx_task_specs_project_updated
    ON task_specs (project_id, updated_unix_ms DESC);

CREATE TABLE race_groups (
    race_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL DEFAULT '',
    prompt TEXT NOT NULL,
    base_branch TEXT NOT NULL DEFAULT '',
    verification_action_id TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'running',
    winner_session_id TEXT NOT NULL DEFAULT '',
    contenders_json TEXT NOT NULL DEFAULT '[]',
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL
);

CREATE INDEX idx_race_groups_project_created
    ON race_groups (project_id, created_unix_ms DESC);
