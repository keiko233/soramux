//! SQLite paired mobile devices and VAPID Web Push subscriptions (ADR 0021).

use sqlx::Row as _;

use crate::{SqliteStore, StorageError};

/// Persisted daemon ECDSA P-256 VAPID keypair (`vapid_keypair` singleton row).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredVapidKeypair {
    /// PKCS#8 v1 DER-encoded ECDSA P-256 private key.
    pub pkcs8_der: Vec<u8>,
    /// Uncompressed 65-byte P-256 public point encoded as unpadded `base64url`.
    pub public_key_base64url: String,
    /// Creation timestamp in Unix milliseconds.
    pub created_unix_ms: i64,
}

/// Stored metadata for a one-time mobile QR pairing invite (`mobile_pairing_invites`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MobilePairingInviteRecord {
    /// Unique invite identifier.
    pub invite_id: String,
    /// Operator-supplied device label.
    pub device_label: String,
    /// Creation timestamp in Unix milliseconds.
    pub created_unix_ms: i64,
    /// Expiry timestamp in Unix milliseconds.
    pub expires_unix_ms: i64,
}

/// Paired mobile/browser companion record (`paired_devices`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDeviceRecord {
    /// Stable device identifier.
    pub device_id: String,
    /// Human-readable device label.
    pub device_label: String,
    /// Pairing timestamp in Unix milliseconds.
    pub paired_unix_ms: i64,
    /// Most recent activity timestamp in Unix milliseconds.
    pub last_seen_unix_ms: i64,
    /// Whether at least one active Web Push subscription is registered for this device.
    pub push_enabled: bool,
}

/// RFC 8030 / RFC 8291 Web Push subscription record (`web_push_subscriptions`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPushSubscriptionRecord {
    /// Push service delivery endpoint URL.
    pub endpoint: String,
    /// Associated paired device identifier.
    pub device_id: String,
    /// Subscriber P-256 ECDH public key (`base64url` without padding).
    pub p256dh_base64url: String,
    /// Subscriber 16-byte authentication secret (`base64url` without padding).
    pub auth_base64url: String,
    /// Initial registration timestamp in Unix milliseconds.
    pub created_unix_ms: i64,
    /// Latest refresh timestamp in Unix milliseconds.
    pub updated_unix_ms: i64,
}

impl SqliteStore {
    /// Reads the persisted singleton VAPID keypair, if initialized.
    ///
    /// # Errors
    /// Returns [`StorageError`] if querying SQLite fails or stored columns are malformed.
    pub async fn get_vapid_keypair(&self) -> Result<Option<StoredVapidKeypair>, StorageError> {
        let row = sqlx::query(
            "SELECT pkcs8_der, public_key_base64url, created_unix_ms
             FROM vapid_keypair
             WHERE singleton_id = 1",
        )
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };

        let pkcs8_der: Vec<u8> = row.try_get("pkcs8_der")?;
        let public_key_base64url: String = row.try_get("public_key_base64url")?;
        let created_unix_ms: i64 = row.try_get("created_unix_ms")?;
        if pkcs8_der.is_empty() || public_key_base64url.trim().is_empty() {
            return Err(StorageError::InvalidData(
                "stored VAPID keypair row contains empty key material".to_owned(),
            ));
        }

        Ok(Some(StoredVapidKeypair {
            pkcs8_der,
            public_key_base64url,
            created_unix_ms,
        }))
    }

    /// Atomically persists the candidate VAPID keypair if none exists yet and returns the
    /// authoritative persisted keypair (preserving any existing singleton row across races).
    ///
    /// # Errors
    /// Returns [`StorageError`] if candidate inputs are empty or the SQLite query fails.
    pub async fn get_or_insert_vapid_keypair(
        &self,
        candidate_pkcs8_der: &[u8],
        candidate_public_key_base64url: &str,
        now_unix_ms: i64,
    ) -> Result<StoredVapidKeypair, StorageError> {
        if candidate_pkcs8_der.is_empty() || candidate_public_key_base64url.trim().is_empty() {
            return Err(StorageError::InvalidData(
                "candidate VAPID keypair material must be non-empty".to_owned(),
            ));
        }

        sqlx::query(
            "INSERT OR IGNORE INTO vapid_keypair (
                 singleton_id, pkcs8_der, public_key_base64url, created_unix_ms
             ) VALUES (1, ?, ?, ?)",
        )
        .bind(candidate_pkcs8_der)
        .bind(candidate_public_key_base64url)
        .bind(now_unix_ms)
        .execute(&self.pool)
        .await?;

        self.get_vapid_keypair().await?.ok_or_else(|| {
            StorageError::InvalidData("vapid_keypair singleton missing after insert".to_owned())
        })
    }

    /// Creates a one-time mobile QR pairing invite with explicit TTL expiry and prunes stale
    /// unredeemed invites that have already expired before `now_unix_ms`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on invalid arguments or SQLite failure.
    pub async fn create_mobile_pairing_invite(
        &self,
        invite_id: &str,
        device_label: &str,
        secret_sha256: &[u8],
        now_unix_ms: i64,
        expires_unix_ms: i64,
    ) -> Result<MobilePairingInviteRecord, StorageError> {
        let invite_id = invite_id.trim();
        let device_label = device_label.trim();
        if invite_id.is_empty() {
            return Err(StorageError::InvalidData(
                "mobile pairing invite_id must not be empty".to_owned(),
            ));
        }
        if device_label.is_empty() {
            return Err(StorageError::InvalidData(
                "mobile pairing device_label must not be empty".to_owned(),
            ));
        }
        if secret_sha256.len() != 32 {
            return Err(StorageError::InvalidData(
                "mobile pairing secret_sha256 must be 32 bytes".to_owned(),
            ));
        }
        if expires_unix_ms <= now_unix_ms {
            return Err(StorageError::InvalidData(
                "mobile pairing invite expires_unix_ms must exceed now_unix_ms".to_owned(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "DELETE FROM mobile_pairing_invites
             WHERE redeemed_unix_ms IS NULL AND expires_unix_ms <= ?",
        )
        .bind(now_unix_ms)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO mobile_pairing_invites (
                 invite_id, device_label, secret_sha256, created_unix_ms, expires_unix_ms
             ) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(invite_id)
        .bind(device_label)
        .bind(secret_sha256)
        .bind(now_unix_ms)
        .bind(expires_unix_ms)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        Ok(MobilePairingInviteRecord {
            invite_id: invite_id.to_owned(),
            device_label: device_label.to_owned(),
            created_unix_ms: now_unix_ms,
            expires_unix_ms,
        })
    }

    /// Atomically redeems an unexpired, single-use mobile pairing invite and registers a new
    /// [`PairedDeviceRecord`]. A second redemption attempt or expired invite fails closed.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] when the invite is unknown, already redeemed, expired,
    /// or its SHA-256 secret digest does not match.
    pub async fn redeem_mobile_pairing_invite(
        &self,
        invite_id: &str,
        secret_sha256: &[u8],
        device_id: &str,
        device_token_sha256: &[u8],
        now_unix_ms: i64,
    ) -> Result<PairedDeviceRecord, StorageError> {
        let invite_id = invite_id.trim();
        let device_id = device_id.trim();
        if invite_id.is_empty() || device_id.is_empty() {
            return Err(StorageError::InvalidData(
                "invite_id and device_id must be non-empty".to_owned(),
            ));
        }
        if secret_sha256.len() != 32 || device_token_sha256.len() != 32 {
            return Err(StorageError::InvalidData(
                "SHA-256 digests must be 32 bytes".to_owned(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        let claim = sqlx::query(
            "UPDATE mobile_pairing_invites
             SET redeemed_unix_ms = ?
             WHERE invite_id = ?
               AND secret_sha256 = ?
               AND redeemed_unix_ms IS NULL
               AND expires_unix_ms > ?",
        )
        .bind(now_unix_ms)
        .bind(invite_id)
        .bind(secret_sha256)
        .bind(now_unix_ms)
        .execute(&mut *tx)
        .await?;

        if claim.rows_affected() != 1 {
            return Err(StorageError::NotFound {
                entity: "mobile_pairing_invite",
                id: invite_id.to_owned(),
            });
        }

        let device_label: String = sqlx::query_scalar(
            "SELECT device_label FROM mobile_pairing_invites WHERE invite_id = ?",
        )
        .bind(invite_id)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO paired_devices (
                 device_id, device_label, token_sha256, paired_unix_ms, last_seen_unix_ms
             ) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(device_id)
        .bind(&device_label)
        .bind(device_token_sha256)
        .bind(now_unix_ms)
        .bind(now_unix_ms)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE mobile_pairing_invites
             SET redeemed_device_id = ?
             WHERE invite_id = ?",
        )
        .bind(device_id)
        .bind(invite_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(PairedDeviceRecord {
            device_id: device_id.to_owned(),
            device_label,
            paired_unix_ms: now_unix_ms,
            last_seen_unix_ms: now_unix_ms,
            push_enabled: false,
        })
    }

    /// Lists all paired mobile/browser devices ordered by `paired_unix_ms DESC, device_id ASC`,
    /// annotating each device with `push_enabled`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if querying SQLite fails.
    pub async fn list_paired_devices(&self) -> Result<Vec<PairedDeviceRecord>, StorageError> {
        let rows = sqlx::query(
            "SELECT
                 d.device_id,
                 d.device_label,
                 d.paired_unix_ms,
                 d.last_seen_unix_ms,
                 EXISTS (
                     SELECT 1 FROM web_push_subscriptions s WHERE s.device_id = d.device_id
                 ) AS push_enabled
             FROM paired_devices d
             ORDER BY d.paired_unix_ms DESC, d.device_id ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut devices = Vec::with_capacity(rows.len());
        for row in rows {
            let push_flag: i64 = row.try_get("push_enabled")?;
            devices.push(PairedDeviceRecord {
                device_id: row.try_get("device_id")?,
                device_label: row.try_get("device_label")?,
                paired_unix_ms: row.try_get("paired_unix_ms")?,
                last_seen_unix_ms: row.try_get("last_seen_unix_ms")?,
                push_enabled: push_flag != 0,
            });
        }
        Ok(devices)
    }

    /// Revokes a paired device and cascades deletion to any associated Web Push subscriptions.
    /// Returns `true` if a device row was deleted.
    ///
    /// # Errors
    /// Returns [`StorageError`] if executing the DELETE fails.
    pub async fn revoke_paired_device(&self, device_id: &str) -> Result<bool, StorageError> {
        let result = sqlx::query("DELETE FROM paired_devices WHERE device_id = ?")
            .bind(device_id.trim())
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Registers or refreshes a Web Push subscription for `device_id`. If `device_id` does not
    /// yet exist in `paired_devices` (e.g. an operator enabling Web Push directly in a desktop or
    /// Tailscale PWA browser session), a paired-device entry is created atomically with
    /// `fallback_device_label` and `fallback_token_sha256`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on empty fields, malformed digest length, or SQLite failure.
    #[allow(
        clippy::too_many_arguments,
        reason = "atomic device-ensure + subscription upsert binds all columns in one transaction"
    )]
    pub async fn upsert_web_push_subscription(
        &self,
        device_id: &str,
        fallback_device_label: &str,
        fallback_token_sha256: &[u8],
        endpoint: &str,
        p256dh_base64url: &str,
        auth_base64url: &str,
        now_unix_ms: i64,
    ) -> Result<(), StorageError> {
        let device_id = device_id.trim();
        let endpoint = endpoint.trim();
        let p256dh_base64url = p256dh_base64url.trim();
        let auth_base64url = auth_base64url.trim();
        let label = {
            let trimmed = fallback_device_label.trim();
            if trimmed.is_empty() {
                "Web Push Browser"
            } else {
                trimmed
            }
        };

        if device_id.is_empty()
            || endpoint.is_empty()
            || p256dh_base64url.is_empty()
            || auth_base64url.is_empty()
        {
            return Err(StorageError::InvalidData(
                "Web Push subscription fields must be non-empty".to_owned(),
            ));
        }
        if fallback_token_sha256.len() != 32 {
            return Err(StorageError::InvalidData(
                "fallback_token_sha256 must be 32 bytes".to_owned(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT OR IGNORE INTO paired_devices (
                 device_id, device_label, token_sha256, paired_unix_ms, last_seen_unix_ms
             ) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(device_id)
        .bind(label)
        .bind(fallback_token_sha256)
        .bind(now_unix_ms)
        .bind(now_unix_ms)
        .execute(&mut *tx)
        .await?;

        sqlx::query("UPDATE paired_devices SET last_seen_unix_ms = ? WHERE device_id = ?")
            .bind(now_unix_ms)
            .bind(device_id)
            .execute(&mut *tx)
            .await?;

        sqlx::query(
            "INSERT INTO web_push_subscriptions (
                 endpoint, device_id, p256dh_base64url, auth_base64url, created_unix_ms, updated_unix_ms
             ) VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(endpoint) DO UPDATE SET
                 device_id = excluded.device_id,
                 p256dh_base64url = excluded.p256dh_base64url,
                 auth_base64url = excluded.auth_base64url,
                 updated_unix_ms = excluded.updated_unix_ms",
        )
        .bind(endpoint)
        .bind(device_id)
        .bind(p256dh_base64url)
        .bind(auth_base64url)
        .bind(now_unix_ms)
        .bind(now_unix_ms)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }

    /// Removes a Web Push subscription by `endpoint`. Returns `true` if a row was deleted.
    ///
    /// # Errors
    /// Returns [`StorageError`] if executing the DELETE fails.
    pub async fn delete_web_push_subscription(&self, endpoint: &str) -> Result<bool, StorageError> {
        let result = sqlx::query("DELETE FROM web_push_subscriptions WHERE endpoint = ?")
            .bind(endpoint.trim())
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Lists all active Web Push subscriptions ordered by `updated_unix_ms DESC, endpoint ASC`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if querying SQLite fails.
    pub async fn list_web_push_subscriptions(
        &self,
    ) -> Result<Vec<WebPushSubscriptionRecord>, StorageError> {
        let rows = sqlx::query(
            "SELECT endpoint, device_id, p256dh_base64url, auth_base64url, created_unix_ms, updated_unix_ms
             FROM web_push_subscriptions
             ORDER BY updated_unix_ms DESC, endpoint ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(WebPushSubscriptionRecord {
                endpoint: row.try_get("endpoint")?,
                device_id: row.try_get("device_id")?,
                p256dh_base64url: row.try_get("p256dh_base64url")?,
                auth_base64url: row.try_get("auth_base64url")?,
                created_unix_ms: row.try_get("created_unix_ms")?,
                updated_unix_ms: row.try_get("updated_unix_ms")?,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "unit tests assert invariants directly on temporary SQLite databases"
)]
mod tests {
    use super::*;

    async fn temp_store() -> (tempfile::TempDir, SqliteStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(&dir.path().join("soramux.db"))
            .await
            .unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn vapid_keypair_persists_singleton_idempotently() {
        let (_dir, store) = temp_store().await;
        assert!(store.get_vapid_keypair().await.unwrap().is_none());

        let first = store
            .get_or_insert_vapid_keypair(b"pkcs8-first", "BPubKeyFirst", 1_000)
            .await
            .unwrap();
        assert_eq!(first.pkcs8_der, b"pkcs8-first");
        assert_eq!(first.public_key_base64url, "BPubKeyFirst");
        assert_eq!(first.created_unix_ms, 1_000);

        // Concurrent or subsequent startup preserves the initial keypair.
        let second = store
            .get_or_insert_vapid_keypair(b"pkcs8-second", "BPubKeySecond", 2_000)
            .await
            .unwrap();
        assert_eq!(second, first);
    }

    #[tokio::test]
    async fn mobile_pairing_invite_enforces_ttl_and_atomic_single_use_redemption() {
        let (_dir, store) = temp_store().await;
        let secret_a = [0x11_u8; 32];
        let token_a = [0x22_u8; 32];

        let invite = store
            .create_mobile_pairing_invite("inv-1", "Keiko iPhone", &secret_a, 1_000, 301_000)
            .await
            .unwrap();
        assert_eq!(invite.invite_id, "inv-1");
        assert_eq!(invite.expires_unix_ms, 301_000);

        // Wrong secret fails without burning the invite.
        let wrong_secret = [0x99_u8; 32];
        assert!(matches!(
            store
                .redeem_mobile_pairing_invite("inv-1", &wrong_secret, "dev-wrong", &token_a, 2_000)
                .await,
            Err(StorageError::NotFound { .. })
        ));

        // First valid redemption succeeds.
        let paired = store
            .redeem_mobile_pairing_invite("inv-1", &secret_a, "dev-1", &token_a, 2_500)
            .await
            .unwrap();
        assert_eq!(paired.device_id, "dev-1");
        assert_eq!(paired.device_label, "Keiko iPhone");
        assert!(!paired.push_enabled);

        // Replay of the same invite is rejected atomically.
        let token_b = [0x33_u8; 32];
        assert!(matches!(
            store
                .redeem_mobile_pairing_invite("inv-1", &secret_a, "dev-2", &token_b, 2_600)
                .await,
            Err(StorageError::NotFound { .. })
        ));

        // Expired invite cannot be redeemed.
        let secret_exp = [0x44_u8; 32];
        let token_exp = [0x55_u8; 32];
        store
            .create_mobile_pairing_invite("inv-exp", "iPad", &secret_exp, 1_000, 5_000)
            .await
            .unwrap();
        assert!(matches!(
            store
                .redeem_mobile_pairing_invite("inv-exp", &secret_exp, "dev-exp", &token_exp, 5_000)
                .await,
            Err(StorageError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn web_push_subscription_lifecycle_and_device_revocation_cascade() {
        let (_dir, store) = temp_store().await;
        let fallback_token = [0x77_u8; 32];

        store
            .upsert_web_push_subscription(
                "dev-pwa-1",
                "Pixel 10 PWA",
                &fallback_token,
                "https://fcm.googleapis.com/fcm/send/sub-1",
                "BNcRdreALRFXTkOOUHK1EtK2wtaz5Ry4YfYCA_0QTpQtUbVlUls0VJXg7A8u-Ts1XbjhazAkj7I99e8QcYP7DkM",
                "tBHItJI5svbpez7KI4CCXg",
                10_000,
            )
            .await
            .unwrap();

        let devices = store.list_paired_devices().await.unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, "dev-pwa-1");
        assert_eq!(devices[0].device_label, "Pixel 10 PWA");
        assert!(devices[0].push_enabled);

        let subs = store.list_web_push_subscriptions().await.unwrap();
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].device_id, "dev-pwa-1");

        // Unregistering the subscription flips push_enabled back to false while keeping device.
        assert!(
            store
                .delete_web_push_subscription("https://fcm.googleapis.com/fcm/send/sub-1")
                .await
                .unwrap()
        );
        let devices_after_unsub = store.list_paired_devices().await.unwrap();
        assert_eq!(devices_after_unsub.len(), 1);
        assert!(!devices_after_unsub[0].push_enabled);

        // Re-register and then revoke the device: ON DELETE CASCADE cleans subscriptions too.
        store
            .upsert_web_push_subscription(
                "dev-pwa-1",
                "Pixel 10 PWA",
                &fallback_token,
                "https://web.push.apple.com/sub-2",
                "BNcRdreALRFXTkOOUHK1EtK2wtaz5Ry4YfYCA_0QTpQtUbVlUls0VJXg7A8u-Ts1XbjhazAkj7I99e8QcYP7DkM",
                "tBHItJI5svbpez7KI4CCXg",
                12_000,
            )
            .await
            .unwrap();
        assert_eq!(store.list_web_push_subscriptions().await.unwrap().len(), 1);

        assert!(store.revoke_paired_device("dev-pwa-1").await.unwrap());
        assert!(!store.revoke_paired_device("dev-pwa-1").await.unwrap());
        assert_eq!(store.list_paired_devices().await.unwrap().len(), 0);
        assert_eq!(store.list_web_push_subscriptions().await.unwrap().len(), 0);
    }
}
