-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Daemon-persisted named workspace layout presets shared across Web/native clients
-- (docs/architecture/flexible-multi-window-dock.md §2.3).

CREATE TABLE workspace_layouts (
  preset_id       TEXT PRIMARY KEY,
  name            TEXT NOT NULL,
  scope           TEXT NOT NULL,
  client_kind     TEXT NOT NULL,
  schema_version  INTEGER NOT NULL,
  layout_json     TEXT NOT NULL,
  is_default      INTEGER NOT NULL DEFAULT 0,
  updated_unix_ms  INTEGER NOT NULL
);

CREATE INDEX idx_workspace_layouts_scope_client
  ON workspace_layouts (scope, client_kind, updated_unix_ms DESC);
