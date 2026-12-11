-- SPDX-License-Identifier: AGPL-3.0-or-later
-- ADR 0021: Paired mobile devices, one-time QR pairing invites, VAPID keypair, and RFC 8291 Web Push subscriptions.

CREATE TABLE IF NOT EXISTS vapid_keypair (
    singleton_id INTEGER PRIMARY KEY CHECK (singleton_id = 1),
    pkcs8_der BLOB NOT NULL,
    public_key_base64url TEXT NOT NULL,
    created_unix_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS paired_devices (
    device_id TEXT PRIMARY KEY,
    device_label TEXT NOT NULL,
    token_sha256 BLOB NOT NULL UNIQUE,
    paired_unix_ms INTEGER NOT NULL,
    last_seen_unix_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS mobile_pairing_invites (
    invite_id TEXT PRIMARY KEY,
    device_label TEXT NOT NULL,
    secret_sha256 BLOB NOT NULL UNIQUE,
    created_unix_ms INTEGER NOT NULL,
    expires_unix_ms INTEGER NOT NULL,
    redeemed_unix_ms INTEGER,
    redeemed_device_id TEXT REFERENCES paired_devices(device_id) ON DELETE SET NULL
);

CREATE INDEX IF NOT EXISTS idx_mobile_pairing_invites_expires
    ON mobile_pairing_invites(expires_unix_ms);

CREATE TABLE IF NOT EXISTS web_push_subscriptions (
    endpoint TEXT PRIMARY KEY,
    device_id TEXT NOT NULL REFERENCES paired_devices(device_id) ON DELETE CASCADE,
    p256dh_base64url TEXT NOT NULL,
    auth_base64url TEXT NOT NULL,
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_web_push_subscriptions_device_id
    ON web_push_subscriptions(device_id);
