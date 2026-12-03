-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ADR 0012: Unified provider instances, dual-tier home isolation, and per-instance runtime config.
--
-- Migration 0005 is reserved for ADR 0011 (feat/t3code-ux-orchestration).
-- Note: `short_badge` is shared with ADR 0011's 0005 migration; when merging 0005 and 0006,
-- remove the duplicate `ALTER TABLE account_profiles ADD COLUMN short_badge` statement below.

ALTER TABLE account_profiles ADD COLUMN short_badge TEXT NOT NULL DEFAULT '';
ALTER TABLE account_profiles ADD COLUMN provider_id TEXT NOT NULL DEFAULT '';
ALTER TABLE account_profiles ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1;
ALTER TABLE account_profiles ADD COLUMN usage_access_enabled INTEGER NOT NULL DEFAULT 1;
ALTER TABLE account_profiles ADD COLUMN executable_path TEXT NOT NULL DEFAULT '';
ALTER TABLE account_profiles ADD COLUMN provider_home_dir TEXT NOT NULL DEFAULT '';
ALTER TABLE account_profiles ADD COLUMN launch_args_json TEXT NOT NULL DEFAULT '[]';

-- Backfill canonical provider_id for existing built-in rows.
UPDATE account_profiles SET provider_id = 'claude_code'
WHERE provider_id = '' AND provider = 'AGENT_PROVIDER_CLAUDE_CODE';

UPDATE account_profiles SET provider_id = 'codex'
WHERE provider_id = '' AND provider = 'AGENT_PROVIDER_CODEX';

UPDATE account_profiles SET provider_id = 'antigravity'
WHERE provider_id = '' AND provider = 'AGENT_PROVIDER_ANTIGRAVITY';

UPDATE account_profiles SET provider_id = 'opencode'
WHERE provider_id = '' AND provider = 'AGENT_PROVIDER_OPENCODE';

UPDATE account_profiles SET provider_id = 'cursor'
WHERE provider_id = '' AND provider = 'AGENT_PROVIDER_CURSOR';
