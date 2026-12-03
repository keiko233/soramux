-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Immutable prompt-attachment metadata. Payload bytes live under
-- <data_dir>/attachments/<storage_rel_path>; this table never stores file contents.

CREATE TABLE attachments (
    attachment_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    storage_rel_path TEXT NOT NULL UNIQUE,
    is_image INTEGER NOT NULL DEFAULT 0,
    created_unix_ms INTEGER NOT NULL
);

CREATE INDEX idx_attachments_created_unix_ms ON attachments (created_unix_ms);
