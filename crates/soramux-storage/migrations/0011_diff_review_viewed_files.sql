-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Persistent viewed-file tracking for multi-scope diff review (ADR 0016).

CREATE TABLE IF NOT EXISTS session_viewed_files (
    session_id      TEXT NOT NULL,
    path            TEXT NOT NULL,
    content_hash    TEXT NOT NULL,
    viewed_unix_ms  INTEGER NOT NULL,
    PRIMARY KEY (session_id, path),
    FOREIGN KEY (session_id) REFERENCES sessions (session_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_session_viewed_files_session_viewed
    ON session_viewed_files (session_id, viewed_unix_ms DESC);
