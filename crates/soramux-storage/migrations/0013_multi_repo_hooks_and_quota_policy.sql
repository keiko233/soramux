-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Multi-repository workspace members, TOFU soramux.toml approvals, and account quota failover policies (ADR 0019).

CREATE TABLE project_repositories (
    project_id TEXT NOT NULL,
    alias TEXT NOT NULL,
    repo_root TEXT NOT NULL,
    default_branch TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (project_id, alias),
    FOREIGN KEY (project_id) REFERENCES projects (project_id) ON DELETE CASCADE
);

CREATE INDEX idx_project_repositories_project
    ON project_repositories (project_id);

CREATE TABLE project_config_approvals (
    project_id TEXT PRIMARY KEY,
    approved_sha256 TEXT NOT NULL,
    approved_unix_ms INTEGER NOT NULL,
    FOREIGN KEY (project_id) REFERENCES projects (project_id) ON DELETE CASCADE
);

CREATE TABLE account_failover_policies (
    provider_id TEXT PRIMARY KEY,
    auto_switch_on_rate_limit INTEGER NOT NULL DEFAULT 0,
    fallback_profile_ids_json TEXT NOT NULL DEFAULT '[]',
    proactive_threshold_percent REAL NOT NULL DEFAULT 0.0,
    auto_resume_on_reset INTEGER NOT NULL DEFAULT 0,
    updated_unix_ms INTEGER NOT NULL
);
