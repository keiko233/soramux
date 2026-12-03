//! Best-effort Antigravity auth/cache detection.

use std::path::Path;

use serde_json::Value;
use soramux_core::proto::{AccountProfile, QuotaWindow};

use super::{
    QuotaProbeOutcome, detect_auth_ready, parse_named_windows, profile_dir_error, unavailable,
};

/// Candidate local quota cache files inside an Antigravity profile.
pub const ANTIGRAVITY_QUOTA_CACHE_PATHS: &[&str] = &[
    ".gemini/antigravity/quota_cache.json",
    ".gemini/quota_cache.json",
    ".gemini/antigravity/quota.json",
    "antigravity-cli/quota_cache.json",
    "antigravity-cli/cache/quota.json",
];

/// Probes Antigravity's local auth artifacts and quota cache without network calls.
pub(crate) async fn probe(profile: &AccountProfile, now_unix_ms: i64) -> QuotaProbeOutcome {
    let dir = Path::new(&profile.isolated_config_dir);
    if tokio::fs::metadata(dir).await.is_err() {
        return profile_dir_error(dir, false);
    }
    let auth_ready = detect_auth_ready(profile).await;
    for relative in ANTIGRAVITY_QUOTA_CACHE_PATHS {
        let path = dir.join(relative);
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return unavailable(
                    format!("read Antigravity quota cache `{}`: {error}", path.display()),
                    auth_ready,
                );
            }
        };
        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(error) => {
                return unavailable(
                    format!(
                        "parse Antigravity quota cache `{}`: {error}",
                        path.display()
                    ),
                    auth_ready,
                );
            }
        };
        let windows = parse_cache_windows(&value, now_unix_ms);
        if !windows.is_empty() {
            return QuotaProbeOutcome::Ok {
                windows,
                source: "antigravity-cache".to_owned(),
                auth_ready,
            };
        }
    }
    QuotaProbeOutcome::Ok {
        windows: Vec::new(),
        source: if auth_ready {
            "local-usage".to_owned()
        } else {
            "unauthenticated".to_owned()
        },
        auth_ready,
    }
}

/// Parses known quota-cache wrappers and nested window maps.
#[must_use]
pub(crate) fn parse_cache_windows(value: &Value, now_unix_ms: i64) -> Vec<QuotaWindow> {
    let candidates = [
        value.get("windows"),
        value.get("quota"),
        value.get("quota_windows"),
        value.pointer("/quota/windows"),
        value.pointer("/limits/windows"),
        Some(value),
    ];
    for candidate in candidates.into_iter().flatten() {
        let windows = parse_named_windows(candidate, now_unix_ms);
        if !windows.is_empty() {
            return windows;
        }
    }
    Vec::new()
}
