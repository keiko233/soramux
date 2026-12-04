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
    if let Some(json) =
        soramux_runtime::provider_status::probe_antigravity_usage_json(profile).await
    {
        let windows = parse_usage_windows(&json);
        if !windows.is_empty() {
            return QuotaProbeOutcome::Ok {
                windows,
                source: "cli_probe".to_owned(),
                auth_ready: true,
            };
        }
    }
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

/// Parses `agy usage --json` (`command.data.groups[].buckets[]`) into quota windows.
///
/// Each bucket becomes `<5h_session|7d_weekly>:<group name>` with `used = (1 - remaining) * 100`.
/// A zero/epoch `reset_time` (an untouched bucket) maps to `resets_at_unix_ms = 0`.
#[must_use]
pub(crate) fn parse_usage_windows(stdout: &str) -> Vec<QuotaWindow> {
    let Ok(value) = serde_json::from_str::<Value>(stdout.trim()) else {
        return Vec::new();
    };
    let Some(groups) = value
        .pointer("/command/data/groups")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for group in groups {
        let group_name = group.get("name").and_then(Value::as_str).unwrap_or("");
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        let mut windows: Vec<QuotaWindow> = buckets
            .iter()
            .filter_map(|bucket| {
                let kind = match bucket.get("window").and_then(Value::as_str)? {
                    "5h" => "5h_session",
                    "weekly" => "7d_weekly",
                    _ => return None,
                };
                let remaining = bucket.get("remaining_fraction").and_then(Value::as_f64)?;
                let resets_at_unix_ms = bucket
                    .get("reset_time")
                    .and_then(Value::as_str)
                    .and_then(|text| text.parse::<jiff::Timestamp>().ok())
                    .map_or(0, jiff::Timestamp::as_millisecond)
                    .max(0);
                Some(QuotaWindow {
                    window_name: if group_name.is_empty() {
                        kind.to_owned()
                    } else {
                        format!("{kind}:{group_name}")
                    },
                    used_percent: ((1.0 - remaining) * 100.0).clamp(0.0, 100.0),
                    resets_at_unix_ms,
                    ..Default::default()
                })
            })
            .collect();
        windows.sort_by_key(|window| !window.window_name.starts_with("5h_session"));
        out.extend(windows);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_usage_json_becomes_grouped_windows() {
        let json = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
          {"name":"Gemini Models","buckets":[
            {"window":"weekly","remaining_fraction":0.75,"reset_time":"2026-12-08T07:01:56Z"},
            {"window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}}"#;
        let windows = parse_usage_windows(json);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window_name, "5h_session:Gemini Models");
        assert!(windows[0].used_percent.abs() < f64::EPSILON);
        assert_eq!(windows[0].resets_at_unix_ms, 0);
        assert_eq!(windows[1].window_name, "7d_weekly:Gemini Models");
        assert!((windows[1].used_percent - 25.0).abs() < 1e-9);
        assert!(windows[1].resets_at_unix_ms > 0);
        assert_eq!(parse_usage_windows("not json").len(), 0);
    }
}
