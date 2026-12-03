-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Session records management: archived sessions are hidden from the default session list.

ALTER TABLE sessions ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_sessions_archived ON sessions (archived, updated_unix_ms);
