-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Track when each project was last used (opened/registered or had a session started).

ALTER TABLE projects ADD COLUMN last_used_unix_ms INTEGER NOT NULL DEFAULT 0;

UPDATE projects
SET last_used_unix_ms = updated_unix_ms
WHERE last_used_unix_ms = 0;

CREATE INDEX idx_projects_cluster_last_used
    ON projects (cluster_id, last_used_unix_ms DESC, name);
