-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ADR 0015: Explicit multi-mode agent tool integration preferences and resolved session state.

ALTER TABLE account_profiles ADD COLUMN tool_integration_mode INTEGER NOT NULL DEFAULT 0;
ALTER TABLE account_profiles ADD COLUMN mcp_surface INTEGER NOT NULL DEFAULT 0;

ALTER TABLE sessions ADD COLUMN tool_integration_mode INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN effective_tool_integration_mode INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sessions ADD COLUMN integration_warnings_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE sessions ADD COLUMN primer_delivered INTEGER NOT NULL DEFAULT 0;
