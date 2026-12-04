//! Provider quota probes (ADR 0011 §3).
//!
//! HTTP probing is daemon-only: provider modules receive OAuth material in memory, build
//! request headers here, and never log credentials or include them in returned error text.
//! Tests inject [`QuotaHttpClient`] to exercise parsing, rate limits and fallbacks without
//! opening a network socket.

pub(crate) mod antigravity;
pub(crate) mod claude;
pub(crate) mod codex;

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use http::{HeaderMap, HeaderValue, StatusCode, Uri};
use http_body_util::BodyExt as _;
use hyper::body::Bytes;
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde_json::Value;
use soramux_core::proto::{AccountProfile, AgentProvider, QuotaWindow};

use crate::actors::account::{QuotaProbe, QuotaProbeOutcome};
use crate::registry::build_root_cert_store;

/// Per-request timeout for provider quota HTTP calls.
pub const QUOTA_HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum response body retained for quota JSON.
pub const QUOTA_HTTP_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// One outbound quota HTTP request. Debug output redacts every header value.
#[derive(Clone)]
pub struct QuotaHttpRequest {
    /// Absolute `https://` URL.
    pub url: String,
    /// Request headers (e.g. `Authorization: Bearer …`).
    pub headers: Vec<(String, String)>,
}

impl fmt::Debug for QuotaHttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("QuotaHttpRequest")
            .field("url", &self.url)
            .field("header_names", &names)
            .finish()
    }
}

/// Provider quota HTTP response after status, `Retry-After` and body parsing.
pub struct QuotaHttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// `Retry-After` converted to a delay in milliseconds.
    pub retry_after_ms: Option<i64>,
    /// Response body bytes (bounded by [`QUOTA_HTTP_MAX_BODY_BYTES`]).
    pub body: Vec<u8>,
}

impl fmt::Debug for QuotaHttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuotaHttpResponse")
            .field("status", &self.status)
            .field("retry_after_ms", &self.retry_after_ms)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// Object-safe HTTP transport used by [`CompositeQuotaProbe`].
pub trait QuotaHttpClient: Send + Sync + fmt::Debug {
    /// Performs one bounded GET request.
    fn get<'a>(
        &'a self,
        request: QuotaHttpRequest,
    ) -> Pin<Box<dyn Future<Output = Result<QuotaHttpResponse, String>> + Send + 'a>>;
}

/// Production `WebPKI` quota HTTP client (`hyper-rustls` + `webpki-roots`, ring provider only).
pub struct WebPkiQuotaHttpClient {
    client: Client<hyper_rustls::HttpsConnector<HttpConnector>, http_body_util::Empty<Bytes>>,
}

impl fmt::Debug for WebPkiQuotaHttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebPkiQuotaHttpClient")
            .finish_non_exhaustive()
    }
}

impl WebPkiQuotaHttpClient {
    /// Builds the client using webpki roots plus an optional `SSL_CERT_FILE` bundle.
    ///
    /// # Errors
    /// If the rustls client configuration cannot be constructed.
    pub fn new() -> anyhow::Result<Self> {
        let ssl_cert_file = std::env::var_os("SSL_CERT_FILE")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from);
        let roots = build_root_cert_store(ssl_cert_file.as_deref());
        let tls_config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|error| anyhow::anyhow!("configure quota rustls protocol versions: {error}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
        let https = HttpsConnectorBuilder::new()
            .with_tls_config(tls_config)
            .https_only()
            .enable_http1()
            .enable_http2()
            .build();
        Ok(Self {
            client: Client::builder(TokioExecutor::new()).build(https),
        })
    }

    async fn get_inner(&self, request: QuotaHttpRequest) -> Result<QuotaHttpResponse, String> {
        let uri: Uri = request
            .url
            .parse()
            .map_err(|error| format!("invalid quota URL `{}`: {error}", request.url))?;
        if uri.scheme_str() != Some("https") {
            return Err("quota probes require https:// URLs".to_owned());
        }
        if uri.host().is_none_or(str::is_empty) {
            return Err("quota URL is missing a host".to_owned());
        }
        let mut builder = http::Request::builder()
            .method(http::Method::GET)
            .uri(uri)
            .header(
                http::header::USER_AGENT,
                format!("soramuxd/{}", env!("CARGO_PKG_VERSION")),
            )
            .header(http::header::ACCEPT, "application/json");
        for (name, value) in &request.headers {
            builder = builder.header(
                name.as_str(),
                HeaderValue::from_str(value)
                    .map_err(|_| format!("quota request header `{name}` contains invalid bytes"))?,
            );
        }
        let request = builder
            .body(http_body_util::Empty::<Bytes>::new())
            .map_err(|error| format!("build quota HTTP request: {error}"))?;
        tokio::time::timeout(QUOTA_HTTP_TIMEOUT, async {
            let response = self
                .client
                .request(request)
                .await
                .map_err(|error| format!("quota HTTPS request failed: {error}"))?;
            let status = response.status();
            let retry_after_ms = parse_retry_after(response.headers());
            let body = read_body_capped(response.into_body()).await?;
            Ok(QuotaHttpResponse {
                status: status.as_u16(),
                retry_after_ms,
                body,
            })
        })
        .await
        .map_err(|_| format!("quota HTTPS request timed out after {QUOTA_HTTP_TIMEOUT:?}"))?
    }
}

impl QuotaHttpClient for WebPkiQuotaHttpClient {
    fn get<'a>(
        &'a self,
        request: QuotaHttpRequest,
    ) -> Pin<Box<dyn Future<Output = Result<QuotaHttpResponse, String>> + Send + 'a>> {
        Box::pin(self.get_inner(request))
    }
}

async fn read_body_capped(mut body: hyper::body::Incoming) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|error| format!("read quota response body: {error}"))?;
        if let Some(data) = frame.data_ref() {
            if out.len().saturating_add(data.len()) > QUOTA_HTTP_MAX_BODY_BYTES {
                return Err(format!(
                    "quota response body exceeds {QUOTA_HTTP_MAX_BODY_BYTES} bytes"
                ));
            }
            out.extend_from_slice(data);
        }
    }
    Ok(out)
}

/// Parses `Retry-After` seconds or an RFC 2822 HTTP date into a delay.
#[must_use]
pub(crate) fn parse_retry_after(headers: &HeaderMap) -> Option<i64> {
    let value = headers
        .get(http::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(seconds) = value.parse::<i64>() {
        return Some(seconds.saturating_mul(1_000).max(0));
    }
    let timestamp = jiff::fmt::rfc2822::parse(value)
        .ok()?
        .timestamp()
        .as_millisecond();
    let now = jiff::Timestamp::now().as_millisecond();
    Some(timestamp.saturating_sub(now).max(0))
}

struct UnavailableHttpClient {
    reason: String,
}

impl fmt::Debug for UnavailableHttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnavailableHttpClient")
            .field("reason", &self.reason)
            .finish()
    }
}

impl QuotaHttpClient for UnavailableHttpClient {
    fn get<'a>(
        &'a self,
        _request: QuotaHttpRequest,
    ) -> Pin<Box<dyn Future<Output = Result<QuotaHttpResponse, String>> + Send + 'a>> {
        let reason = self.reason.clone();
        Box::pin(async move { Err(reason) })
    }
}

/// Provider-dispatching quota probe injected into `AccountQuotaActor`.
pub struct CompositeQuotaProbe {
    http: Arc<dyn QuotaHttpClient>,
    claude_base_url: String,
}

impl fmt::Debug for CompositeQuotaProbe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompositeQuotaProbe")
            .field("http", &self.http)
            .field("claude_base_url", &self.claude_base_url)
            .finish()
    }
}

impl CompositeQuotaProbe {
    /// Production probe using the daemon's `WebPKI` client.
    #[must_use]
    pub fn production() -> Self {
        let http = match WebPkiQuotaHttpClient::new() {
            Ok(client) => Arc::new(client) as Arc<dyn QuotaHttpClient>,
            Err(error) => {
                tracing::error!(%error, "quota HTTP client unavailable; probes will report unavailable");
                Arc::new(UnavailableHttpClient {
                    reason: "quota HTTP client could not be initialized".to_owned(),
                })
            }
        };
        Self {
            http,
            claude_base_url: "https://api.anthropic.com".to_owned(),
        }
    }

    /// Probe with an injected HTTP client (tests).
    #[must_use]
    #[cfg(test)]
    pub fn with_http(http: Arc<dyn QuotaHttpClient>) -> Self {
        Self {
            http,
            claude_base_url: "https://api.anthropic.com".to_owned(),
        }
    }

    /// Probe with an injected HTTP client and Claude base URL (tests).
    #[must_use]
    #[cfg(test)]
    pub fn with_http_and_claude_base(
        http: Arc<dyn QuotaHttpClient>,
        claude_base_url: impl Into<String>,
    ) -> Self {
        Self {
            http,
            claude_base_url: claude_base_url.into(),
        }
    }

    async fn probe_inner(&self, profile: &AccountProfile, now_unix_ms: i64) -> QuotaProbeOutcome {
        let dir = std::path::PathBuf::from(&profile.isolated_config_dir);
        if tokio::fs::metadata(&dir).await.is_err() {
            return profile_dir_error(&dir, false);
        }
        let auth_ready = detect_auth_ready(profile).await;
        match read_rate_limit_marker(&dir).await {
            Ok(Some(marker)) => {
                return QuotaProbeOutcome::RateLimited {
                    retry_after_ms: marker.retry_after_ms,
                    message: marker
                        .message
                        .unwrap_or_else(|| "local rate-limit marker present".to_owned()),
                };
            }
            Ok(None) => {}
            Err(message) => return unavailable(message, auth_ready),
        }

        match profile.provider.as_known() {
            Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE) => {
                claude::probe(
                    profile,
                    &self.claude_base_url,
                    self.http.as_ref(),
                    now_unix_ms,
                )
                .await
            }
            Some(AgentProvider::AGENT_PROVIDER_CODEX) => codex::probe(profile, now_unix_ms).await,
            Some(AgentProvider::AGENT_PROVIDER_ANTIGRAVITY) => {
                antigravity::probe(profile, now_unix_ms).await
            }
            Some(
                AgentProvider::AGENT_PROVIDER_OPENCODE
                | AgentProvider::AGENT_PROVIDER_CURSOR
                | AgentProvider::AGENT_PROVIDER_CUSTOM,
            ) => QuotaProbeOutcome::Ok {
                windows: Vec::new(),
                source: if has_env_credentials(profile) {
                    "api-key".to_owned()
                } else if auth_ready {
                    "local-usage".to_owned()
                } else {
                    "unauthenticated".to_owned()
                },
                auth_ready,
            },
            _ => QuotaProbeOutcome::Ok {
                windows: Vec::new(),
                source: "local-usage".to_owned(),
                auth_ready,
            },
        }
    }
}

impl Default for CompositeQuotaProbe {
    fn default() -> Self {
        Self::production()
    }
}

impl QuotaProbe for CompositeQuotaProbe {
    fn probe<'a>(
        &'a self,
        profile: &'a AccountProfile,
        _sqlite: &'a soramux_storage::SqliteStore,
        now_unix_ms: i64,
    ) -> Pin<Box<dyn Future<Output = QuotaProbeOutcome> + Send + 'a>> {
        Box::pin(self.probe_inner(profile, now_unix_ms))
    }
}

#[derive(Debug, serde::Deserialize)]
struct RateLimitMarker {
    #[serde(default)]
    retry_after_ms: Option<i64>,
    #[serde(default)]
    message: Option<String>,
}

async fn read_rate_limit_marker(dir: &std::path::Path) -> Result<Option<RateLimitMarker>, String> {
    let path = dir.join(crate::actors::account::RATE_LIMIT_MARKER_FILE);
    match tokio::fs::read(&path).await {
        Ok(bytes) => serde_json::from_slice::<RateLimitMarker>(&bytes)
            .map(Some)
            .map_err(|error| format!("parse `{}`: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read `{}`: {error}", path.display())),
    }
}

/// Whether any configured `extra_env` entry is a provider credential.
#[must_use]
pub(crate) fn has_env_credentials(profile: &AccountProfile) -> bool {
    profile.extra_env.iter().any(|(key, value)| {
        !value.trim().is_empty()
            && crate::actors::account::CREDENTIAL_ENV_KEYS
                .iter()
                .any(|candidate| key.eq_ignore_ascii_case(candidate))
    })
}

pub(crate) async fn any_entry(dir: &std::path::Path, names: &[&str], want_dir: bool) -> bool {
    for name in names {
        let Ok(metadata) = tokio::fs::metadata(dir.join(name)).await else {
            continue;
        };
        if (want_dir && metadata.is_dir()) || (!want_dir && metadata.is_file()) {
            return true;
        }
    }
    false
}

/// Best-effort auth-artifact detection for quota fallbacks.
pub(crate) async fn detect_auth_ready(profile: &AccountProfile) -> bool {
    if has_env_credentials(profile) {
        return true;
    }
    let dir = std::path::Path::new(&profile.isolated_config_dir);
    let files = match profile.provider.as_known() {
        Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE) => {
            any_entry(dir, &[".credentials.json", ".claude.json"], false).await
        }
        Some(AgentProvider::AGENT_PROVIDER_CODEX) => any_entry(dir, &["auth.json"], false).await,
        Some(AgentProvider::AGENT_PROVIDER_ANTIGRAVITY) => {
            any_entry(
                dir,
                &[
                    ".gemini/oauth_creds.json",
                    ".gemini/google_accounts.json",
                    "antigravity-cli/auth.json",
                    "antigravity-cli/credentials.json",
                ],
                false,
            )
            .await
        }
        Some(AgentProvider::AGENT_PROVIDER_OPENCODE) => {
            any_entry(
                dir,
                &[
                    "auth.json",
                    "opencode/auth.json",
                    "opencode/antigravity-accounts.json",
                ],
                false,
            )
            .await
        }
        Some(AgentProvider::AGENT_PROVIDER_CURSOR) => {
            any_entry(dir, &["auth.json", ".cursor/auth.json"], false).await
        }
        _ => {
            any_entry(
                dir,
                &[".credentials.json", "auth.json", "config.toml"],
                false,
            )
            .await
        }
    };
    files || any_entry(dir, &[".gemini", "antigravity-cli", "opencode"], true).await
}

/// Parses an RFC3339 or numeric timestamp into Unix milliseconds.
#[must_use]
pub(crate) fn parse_timestamp_ms(value: Option<&Value>, fallback_unix_ms: i64) -> i64 {
    match value {
        Some(Value::String(text)) => text
            .parse::<jiff::Timestamp>()
            .map_or(fallback_unix_ms, jiff::Timestamp::as_millisecond),
        Some(Value::Number(number)) => match number.as_i64() {
            Some(raw) if raw.unsigned_abs() < 100_000_000_000 => raw.saturating_mul(1_000),
            Some(raw) => raw,
            None => fallback_unix_ms,
        },
        _ => fallback_unix_ms,
    }
}

/// Reads a percentage field, clamping it into `0..=100`.
#[must_use]
pub(crate) fn parse_percent(value: &Value) -> Option<f64> {
    let raw = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    Some(raw.clamp(0.0, 100.0))
}

fn window_name_for_key(key: &str) -> String {
    match key {
        "five_hour" | "fiveHour" | "5h" | "5h_session" | "primary" => "5h_session".to_owned(),
        "seven_day" | "sevenDay" | "weekly" | "7d" | "7d_weekly" | "secondary" => {
            "7d_weekly".to_owned()
        }
        other => other.to_owned(),
    }
}

/// Extracts named quota windows (`{utilization|used_percent, resets_at}`) from a JSON object.
#[must_use]
pub(crate) fn parse_named_windows(value: &Value, fallback_unix_ms: i64) -> Vec<QuotaWindow> {
    let Some(object) = value.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, entry) in object {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let used = entry
            .get("utilization")
            .or_else(|| entry.get("used_percent"))
            .or_else(|| entry.get("usedPercent"))
            .or_else(|| entry.get("percent"))
            .and_then(parse_percent);
        let Some(used) = used else {
            continue;
        };
        let resets_at_unix_ms = parse_timestamp_ms(
            entry
                .get("resets_at")
                .or_else(|| entry.get("resetsAt"))
                .or_else(|| entry.get("reset_at")),
            fallback_unix_ms,
        );
        out.push(QuotaWindow {
            window_name: window_name_for_key(key),
            used_percent: used,
            resets_at_unix_ms,
            ..Default::default()
        });
    }
    out.sort_by(|a, b| {
        window_rank(&a.window_name)
            .cmp(&window_rank(&b.window_name))
            .then_with(|| a.window_name.cmp(&b.window_name))
    });
    out
}

fn window_rank(name: &str) -> u8 {
    match name {
        "5h_session" => 0,
        "7d_weekly" => 1,
        _ => 2,
    }
}

/// Rejects malformed provider responses without including secret-bearing request data.
pub(crate) fn unavailable(message: impl Into<String>, auth_ready: bool) -> QuotaProbeOutcome {
    QuotaProbeOutcome::Unavailable {
        message: message.into(),
        auth_ready,
    }
}

/// Shared status/body mapping for provider probes.
pub(crate) fn status_outcome(
    response: &QuotaHttpResponse,
    provider_label: &str,
    auth_ready: bool,
) -> Result<Value, QuotaProbeOutcome> {
    let status = StatusCode::from_u16(response.status).unwrap_or(StatusCode::BAD_GATEWAY);
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(QuotaProbeOutcome::RateLimited {
            retry_after_ms: response.retry_after_ms,
            message: format!("{provider_label} quota endpoint returned HTTP 429"),
        });
    }
    if !status.is_success() {
        return Err(unavailable(
            format!(
                "{provider_label} quota endpoint returned HTTP {}",
                status.as_u16()
            ),
            auth_ready,
        ));
    }
    serde_json::from_slice::<Value>(&response.body).map_err(|error| {
        unavailable(
            format!("{provider_label} quota response was not valid JSON: {error}"),
            auth_ready,
        )
    })
}

/// Creates a profile-pinned probe error when the profile directory vanished.
pub(crate) fn profile_dir_error(dir: &std::path::Path, auth_ready: bool) -> QuotaProbeOutcome {
    unavailable(
        format!("profile directory `{}` is missing", dir.display()),
        auth_ready,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use http::HeaderValue;
    use soramux_core::proto::AgentProvider;
    use tempfile::TempDir;

    use super::*;

    #[derive(Debug)]
    struct FakeHttp {
        responses: Mutex<VecDeque<QuotaHttpResponse>>,
        requests: Mutex<Vec<QuotaHttpRequest>>,
    }

    impl FakeHttp {
        fn new(responses: Vec<QuotaHttpResponse>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<QuotaHttpRequest> {
            let requests = self.requests.lock().unwrap();
            requests
                .iter()
                .map(|request| QuotaHttpRequest {
                    url: request.url.clone(),
                    headers: request.headers.clone(),
                })
                .collect()
        }
    }

    impl QuotaHttpClient for FakeHttp {
        fn get<'a>(
            &'a self,
            request: QuotaHttpRequest,
        ) -> Pin<Box<dyn Future<Output = Result<QuotaHttpResponse, String>> + Send + 'a>> {
            self.requests.lock().unwrap().push(request);
            let response = self.responses.lock().unwrap().pop_front();
            Box::pin(async move {
                response.ok_or_else(|| "fake HTTP response queue is empty".to_owned())
            })
        }
    }

    fn profile(
        provider: AgentProvider,
        dir: &TempDir,
        extra_env: &[(&str, &str)],
    ) -> AccountProfile {
        AccountProfile {
            profile_id: "profile-1".to_owned(),
            cluster_id: "local".to_owned(),
            name: "test".to_owned(),
            provider: provider.into(),
            isolated_config_dir: dir.path().to_string_lossy().into_owned(),
            extra_env: extra_env
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            ..Default::default()
        }
    }

    fn response(status: u16, retry_after_ms: Option<i64>, body: &[u8]) -> QuotaHttpResponse {
        QuotaHttpResponse {
            status,
            retry_after_ms,
            body: body.to_vec(),
        }
    }

    fn ok_windows(outcome: QuotaProbeOutcome) -> (Vec<QuotaWindow>, String, bool) {
        match outcome {
            QuotaProbeOutcome::Ok {
                windows,
                source,
                auth_ready,
            } => (windows, source, auth_ready),
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn claude_oauth_probe_parses_fixture_and_redacts_token() {
        let dir = tempfile::tempdir().unwrap();
        let profile = profile(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, &dir, &[]);
        std::fs::write(
            dir.path().join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat-secret"}}"#,
        )
        .unwrap();
        let http = Arc::new(FakeHttp::new(vec![response(
            200,
            None,
            include_bytes!("../../tests/fixtures/quota/claude_usage.json"),
        )]));
        let probe = CompositeQuotaProbe::with_http_and_claude_base(
            http.clone(),
            "https://api.anthropic.test",
        );
        let (windows, source, auth_ready) = ok_windows(probe.probe_inner(&profile, 0).await);
        assert_eq!(source, "claude-oauth");
        assert!(auth_ready);
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].window_name, "5h_session");
        assert!((windows[0].used_percent - 42.5).abs() < f64::EPSILON);
        assert_eq!(windows[1].window_name, "7d_weekly");
        assert!((windows[1].used_percent - 71.0).abs() < f64::EPSILON);
        assert_eq!(windows[2].window_name, "seven_day_opus");
        assert!(windows[0].resets_at_unix_ms > 0);

        let requests = http.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].url,
            "https://api.anthropic.test/api/oauth/usage"
        );
        assert!(
            requests[0]
                .headers
                .iter()
                .any(|(name, value)| name == "authorization"
                    && value == "Bearer sk-ant-oat-secret")
        );
        assert!(
            requests[0]
                .headers
                .iter()
                .any(|(name, value)| name == "anthropic-beta" && value == "oauth-2025-04-20")
        );
        let debug = format!("{:?}", requests[0]);
        assert!(!debug.contains("sk-ant-oat-secret"));
        assert!(debug.contains("authorization"));
    }

    #[tokio::test]
    async fn claude_429_returns_rate_limited_with_retry_after() {
        let dir = tempfile::tempdir().unwrap();
        let profile = profile(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE, &dir, &[]);
        std::fs::write(
            dir.path().join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat-secret"}}"#,
        )
        .unwrap();
        let http = Arc::new(FakeHttp::new(vec![response(
            429,
            Some(120_000),
            include_bytes!("../../tests/fixtures/quota/claude_rate_limited.json"),
        )]));
        let probe = CompositeQuotaProbe::with_http(http);
        match probe.probe_inner(&profile, 0).await {
            QuotaProbeOutcome::RateLimited {
                retry_after_ms,
                message,
            } => {
                assert_eq!(retry_after_ms, Some(120_000));
                assert!(message.contains("429"));
                assert!(!message.contains("sk-ant-oat-secret"));
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    #[test]
    fn retry_after_seconds_are_converted_to_ms() {
        let mut headers = HeaderMap::new();
        headers.insert(http::header::RETRY_AFTER, HeaderValue::from_static("90"));
        assert_eq!(parse_retry_after(&headers), Some(90_000));
        headers.insert(
            http::header::RETRY_AFTER,
            HeaderValue::from_static("invalid"),
        );
        assert_eq!(parse_retry_after(&headers), None);
    }

    #[tokio::test]
    async fn claude_api_key_profile_returns_api_key_without_http() {
        let dir = tempfile::tempdir().unwrap();
        let profile = profile(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &dir,
            &[("ANTHROPIC_API_KEY", "sk-ant-api-secret")],
        );
        let http = Arc::new(FakeHttp::new(Vec::new()));
        let probe = CompositeQuotaProbe::with_http(http.clone());
        let (windows, source, auth_ready) = ok_windows(probe.probe_inner(&profile, 0).await);
        assert_eq!(source, "api-key");
        assert_eq!(windows, Vec::new());
        assert!(auth_ready);
        assert!(http.requests().is_empty());
    }

    #[tokio::test]
    async fn codex_probe_reads_latest_rate_limits_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let profile = profile(AgentProvider::AGENT_PROVIDER_CODEX, &dir, &[]);
        let sessions = dir.path().join("sessions").join("2026").join("12");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join("rollout.jsonl"),
            include_bytes!("../../tests/fixtures/quota/codex_rate_limits.jsonl"),
        )
        .unwrap();
        let http = Arc::new(FakeHttp::new(Vec::new()));
        let probe = CompositeQuotaProbe::with_http(http.clone());
        let (windows, source, _) = ok_windows(probe.probe_inner(&profile, 0).await);
        assert_eq!(source, "codex-jsonl");
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window_name, "5h_session");
        assert!((windows[0].used_percent - 21.5).abs() < f64::EPSILON);
        assert_eq!(windows[1].window_name, "7d_weekly");
        assert!((windows[1].used_percent - 45.0).abs() < f64::EPSILON);
        assert!(http.requests().is_empty());
    }

    #[tokio::test]
    async fn antigravity_unauthenticated_and_cache_paths() {
        let dir = tempfile::tempdir().unwrap();
        let mut profile = profile(AgentProvider::AGENT_PROVIDER_ANTIGRAVITY, &dir, &[]);
        // Never shell out to a locally installed `agy` from unit tests.
        profile.executable_path = dir
            .path()
            .join("no-such-agy")
            .to_string_lossy()
            .into_owned();
        let http = Arc::new(FakeHttp::new(Vec::new()));
        let probe = CompositeQuotaProbe::with_http(http.clone());
        let (windows, source, auth_ready) = ok_windows(probe.probe_inner(&profile, 0).await);
        assert_eq!(source, "unauthenticated");
        assert_eq!(windows, Vec::new());
        assert!(!auth_ready);

        let cache_dir = dir.path().join(".gemini");
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::write(
            cache_dir.join("quota_cache.json"),
            include_bytes!("../../tests/fixtures/quota/antigravity_quota_cache.json"),
        )
        .unwrap();
        std::fs::write(cache_dir.join("oauth_creds.json"), "{}").unwrap();
        let (windows, source, auth_ready) = ok_windows(probe.probe_inner(&profile, 0).await);
        assert_eq!(source, "antigravity-cache");
        assert!(auth_ready);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window_name, "5h_session");
        assert!((windows[0].used_percent - 33.0).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn cursor_api_key_reports_api_key_and_no_windows() {
        let dir = tempfile::tempdir().unwrap();
        let profile = profile(
            AgentProvider::AGENT_PROVIDER_CURSOR,
            &dir,
            &[("CURSOR_API_KEY", "sk-cursor-secret")],
        );
        let http = Arc::new(FakeHttp::new(Vec::new()));
        let probe = CompositeQuotaProbe::with_http(http);
        let (windows, source, auth_ready) = ok_windows(probe.probe_inner(&profile, 0).await);
        assert_eq!(source, "api-key");
        assert_eq!(windows, Vec::new());
        assert!(auth_ready);
    }
}
