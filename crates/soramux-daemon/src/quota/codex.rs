//! Codex local `rate_limits` probe over `<profile>/sessions/**/*.jsonl`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use jiff::Timestamp;
use serde_json::Value;
use soramux_core::proto::{AccountProfile, QuotaWindow};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, SeekFrom};

use super::{
    QuotaProbeOutcome, detect_auth_ready, parse_percent, parse_timestamp_ms, profile_dir_error,
    unavailable,
};

/// Maximum JSONL files inspected per probe.
pub const CODEX_MAX_FILES: usize = 8;
/// Maximum bytes read from the tail of each JSONL file.
pub const CODEX_MAX_TAIL_BYTES: u64 = 1024 * 1024;

/// Probes Codex's newest session logs for a `rate_limits` payload.
pub(crate) async fn probe(profile: &AccountProfile, now_unix_ms: i64) -> QuotaProbeOutcome {
    let dir = Path::new(&profile.isolated_config_dir);
    if tokio::fs::metadata(dir).await.is_err() {
        return profile_dir_error(dir, false);
    }
    let auth_ready = detect_auth_ready(profile).await;
    let root = dir.join("sessions");
    let mut files = Vec::new();
    if let Err(error) = collect_jsonl_files(&root, &mut files).await {
        return unavailable(
            format!("scan Codex sessions `{}`: {error}", root.display()),
            auth_ready,
        );
    }
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    for (path, _) in files.into_iter().take(CODEX_MAX_FILES) {
        match latest_rate_limits_in_file(&path, now_unix_ms).await {
            Ok(Some(windows)) if !windows.is_empty() => {
                return QuotaProbeOutcome::Ok {
                    windows,
                    source: "codex-jsonl".to_owned(),
                    auth_ready: true,
                };
            }
            Ok(_) => {}
            Err(error) => {
                tracing::debug!(file = %path.display(), %error, "skipping unreadable Codex JSONL");
            }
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

fn collect_jsonl_files<'a>(
    dir: &'a Path,
    out: &'a mut Vec<(PathBuf, Timestamp)>,
) -> Pin<Box<dyn Future<Output = std::io::Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let mut entries = match tokio::fs::read_dir(dir).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        while let Some(entry) = entries.next_entry().await? {
            let file_type = entry.file_type().await?;
            let path = entry.path();
            if file_type.is_dir() {
                collect_jsonl_files(&path, out).await?;
            } else if file_type.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("jsonl"))
            {
                let modified = entry
                    .metadata()
                    .await?
                    .modified()
                    .ok()
                    .and_then(|time| Timestamp::try_from(time).ok())
                    .unwrap_or(Timestamp::UNIX_EPOCH);
                out.push((path, modified));
            }
        }
        Ok(())
    })
}

async fn latest_rate_limits_in_file(
    path: &Path,
    now_unix_ms: i64,
) -> Result<Option<Vec<QuotaWindow>>, String> {
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|error| format!("stat `{}`: {error}", path.display()))?;
    let start = metadata.len().saturating_sub(CODEX_MAX_TAIL_BYTES);
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|error| format!("open `{}`: {error}", path.display()))?;
    file.seek(SeekFrom::Start(start))
        .await
        .map_err(|error| format!("seek `{}`: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .await
        .map_err(|error| format!("read `{}`: {error}", path.display()))?;
    for line in bytes.split(|byte| *byte == b'\n').rev() {
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let observed = parse_timestamp_ms(
            value
                .get("timestamp")
                .or_else(|| value.pointer("/payload/timestamp")),
            now_unix_ms,
        );
        if let Some(windows) = windows_from_event(&value, observed) {
            return Ok(Some(windows));
        }
    }
    Ok(None)
}

/// Extracts `rate_limits` windows from one Codex event payload, tolerating common wrappers.
#[must_use]
pub(crate) fn windows_from_event(value: &Value, observed_unix_ms: i64) -> Option<Vec<QuotaWindow>> {
    let rate_limits = value
        .get("rate_limits")
        .or_else(|| value.pointer("/payload/rate_limits"))
        .or_else(|| value.pointer("/payload/info/rate_limits"))
        .or_else(|| value.pointer("/msg/rate_limits"))
        .or_else(|| value.get("rateLimits"))
        .or_else(|| value.pointer("/payload/rateLimits"));
    if let Some(rate_limits) = rate_limits {
        return windows_from_rate_limits(rate_limits, observed_unix_ms);
    }
    if value.get("primary").is_some() || value.get("secondary").is_some() {
        return windows_from_rate_limits(value, observed_unix_ms);
    }
    None
}

/// Parses a `rate_limits` object (`primary` = 5h, `secondary` = 7d).
#[must_use]
pub(crate) fn windows_from_rate_limits(
    value: &Value,
    observed_unix_ms: i64,
) -> Option<Vec<QuotaWindow>> {
    let object = value.as_object()?;
    let mut windows = Vec::new();
    for (key, entry) in object {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let used = entry
            .get("used_percent")
            .or_else(|| entry.get("usedPercent"))
            .or_else(|| entry.get("utilization"))
            .and_then(parse_percent);
        let Some(used) = used else {
            continue;
        };
        let window_name = match key.as_str() {
            "primary" => "5h_session",
            "secondary" => "7d_weekly",
            other => other,
        };
        let resets_at_unix_ms = entry
            .get("resets_at")
            .or_else(|| entry.get("resetsAt"))
            .map(|reset| parse_timestamp_ms(Some(reset), 0))
            .filter(|reset| *reset > 0)
            .or_else(|| {
                entry
                    .get("resets_in_seconds")
                    .or_else(|| entry.get("resetsInSeconds"))
                    .and_then(|value| {
                        value
                            .as_i64()
                            .or_else(|| value.as_str().and_then(|value| value.trim().parse().ok()))
                    })
                    .map(|seconds| observed_unix_ms.saturating_add(seconds.saturating_mul(1_000)))
            })
            .or_else(|| {
                entry
                    .get("resets_in")
                    .and_then(|value| {
                        value
                            .as_i64()
                            .or_else(|| value.as_str().and_then(|value| value.trim().parse().ok()))
                    })
                    .map(|seconds| observed_unix_ms.saturating_add(seconds.saturating_mul(1_000)))
            })
            .unwrap_or(0);
        windows.push(QuotaWindow {
            window_name: window_name.to_owned(),
            used_percent: used,
            resets_at_unix_ms,
            ..Default::default()
        });
    }
    windows.sort_by(|a, b| {
        window_rank(&a.window_name)
            .cmp(&window_rank(&b.window_name))
            .then_with(|| a.window_name.cmp(&b.window_name))
    });
    windows.dedup_by(|a, b| a.window_name == b.window_name);
    (!windows.is_empty()).then_some(windows)
}

fn window_rank(name: &str) -> u8 {
    match name {
        "5h_session" => 0,
        "7d_weekly" => 1,
        _ => 2,
    }
}
