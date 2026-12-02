-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Persist effective model id and reasoning effort on sessions.

ALTER TABLE sessions ADD COLUMN model_id TEXT;
ALTER TABLE sessions ADD COLUMN reasoning_effort TEXT;
