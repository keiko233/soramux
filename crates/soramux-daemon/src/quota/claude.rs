//! Claude Code OAuth usage probe (`GET /api/oauth/usage`).

use std::path::Path;

use serde_json::Value;
use soramux_core::proto::{AccountProfile, QuotaWindow};

use super::{
    QuotaHttpClient, QuotaHttpRequest, QuotaProbeOutcome, detect_auth_ready, parse_named_windows,
    profile_dir_error, status_outcome, unavailable,
};

/// Production Anthropic OAuth usage endpoint path.
pub const CLAUDE_USAGE_PATH: &str = "/api/oauth/usage";
/// Required beta header for the OAuth usage endpoint.
pub const CLAUDE_OAUTH_BETA: &str = "oauth-2025-04-20";

/// Probes Claude Code using the profile's OAuth access token.
pub(crate) async fn probe(
    profile: &AccountProfile,
    base_url: &str,
    http: &dyn QuotaHttpClient,
    now_unix_ms: i64,
) -> QuotaProbeOutcome {
    let dir = Path::new(&profile.isolated_config_dir);
    if tokio::fs::metadata(dir).await.is_err() {
        return profile_dir_error(dir, false);
    }
    let auth_ready = detect_auth_ready(profile).await;
    let access_token = match read_access_token(dir).await {
        Ok(token) => token,
        Err(message) => return unavailable(message, auth_ready),
    };
    let Some(access_token) = access_token else {
        if has_api_key(profile) {
            return QuotaProbeOutcome::Ok {
                windows: Vec::new(),
                source: "api-key".to_owned(),
                auth_ready: true,
            };
        }
        return QuotaProbeOutcome::Ok {
            windows: Vec::new(),
            source: "unauthenticated".to_owned(),
            auth_ready,
        };
    };
    let url = format!("{}{CLAUDE_USAGE_PATH}", base_url.trim_end_matches('/'));
    let response = http
        .get(QuotaHttpRequest {
            url,
            headers: vec![
                ("authorization".to_owned(), format!("Bearer {access_token}")),
                ("anthropic-beta".to_owned(), CLAUDE_OAUTH_BETA.to_owned()),
            ],
        })
        .await;
    let response = match response {
        Ok(response) => response,
        Err(message) => return unavailable(message, true),
    };
    let value = match status_outcome(&response, "Claude Code", true) {
        Ok(value) => value,
        Err(outcome) => return outcome,
    };
    let windows = parse_usage_windows(&value, now_unix_ms);
    if windows.is_empty() {
        return unavailable(
            "Claude Code usage response contained no quota windows",
            true,
        );
    }
    QuotaProbeOutcome::Ok {
        windows,
        source: "claude-oauth".to_owned(),
        auth_ready: true,
    }
}

fn has_api_key(profile: &AccountProfile) -> bool {
    profile.extra_env.iter().any(|(key, value)| {
        (key.eq_ignore_ascii_case("ANTHROPIC_API_KEY")
            || key.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN"))
            && !value.trim().is_empty()
    })
}

async fn read_access_token(dir: &Path) -> Result<Option<String>, String> {
    let path = dir.join(".credentials.json");
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "read Claude credentials `{}`: {error}",
                path.display()
            ));
        }
    };
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("parse Claude credentials `{}`: {error}", path.display()))?;
    let token = value
        .pointer("/claudeAiOauth/accessToken")
        .or_else(|| value.pointer("/claudeAiOauth/access_token"))
        .or_else(|| value.get("accessToken"))
        .or_else(|| value.get("access_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_owned);
    Ok(token)
}

/// Parses `five_hour`, `seven_day` and model-specific windows from a usage payload.
#[must_use]
pub(crate) fn parse_usage_windows(value: &Value, fallback_unix_ms: i64) -> Vec<QuotaWindow> {
    let payload = value.get("usage").unwrap_or(value);
    let windows = parse_named_windows(payload, fallback_unix_ms);
    if !windows.is_empty() {
        return windows;
    }
    payload.get("windows").map_or_else(Vec::new, |windows| {
        parse_named_windows(windows, fallback_unix_ms)
    })
}
