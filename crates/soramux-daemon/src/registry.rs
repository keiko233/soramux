//! Official ACP Registry `WebPKI` HTTPS client, atomic disk cache, and canonical schema parser
//! (docs/architecture/acp-provider-resolution-and-terminal-mode.md §4.2, ADR 0010).
//!
//! Uses a dedicated public-WebPKI HTTP/1.1 + HTTP/2 client built on `hyper-util` legacy client +
//! `hyper-rustls` (`ring` provider only, `webpki-roots` + optional `SSL_CERT_FILE` PEM roots),
//! completely separate from `soramux-transport`'s key-pinned peer mTLS client.
//!
//! Security invariants:
//! - Only `https://` URLs are accepted, including across redirects (max 5 redirects).
//! - Response bodies stream directly to disk and abort immediately on exceeding size caps
//!   (`registry.json` <= 16 MiB, binary archives <= 512 MiB).
//! - Registry `id`, `version`, and binary `target` segments are validated against
//!   `^[a-z0-9][a-z0-9._-]{0,63}$` before touching the filesystem or capability cache keys;
//!   invalid entries are dropped with a warning.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use http::{HeaderMap, StatusCode, Uri};
use http_body_util::{BodyExt as _, Empty};
use hyper::body::Bytes;
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use rustls::RootCertStore;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use serde::Deserialize;
use soramux_core::agent::{AgentCatalog, ProviderId, validate_identifier_segment};
use soramux_core::proto::AcpRegistryEntry;
use tokio::io::AsyncWriteExt as _;

use crate::agent_config::current_registry_target;
use crate::error::{DaemonError, DaemonResult};

/// Maximum redirect hops followed by the ACP Registry HTTPS client (ADR 0010 §4.2).
pub const MAX_REDIRECTS: usize = 5;
/// Maximum size in bytes accepted for `registry.json` (16 MiB, ADR 0010 §4.2).
pub const MAX_REGISTRY_JSON_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum size in bytes accepted for a binary adapter archive (512 MiB, ADR 0010 §4.2).
pub const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
/// Connect + response-head timeout per HTTP hop.
pub const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Per-chunk read timeout while streaming response bodies to disk.
pub const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// Relative path under `<data_dir>` for the cached ACP Registry manifest.
pub const REGISTRY_CACHE_REL_PATH: &str = "cache/acp-registry/registry.json";

/// Object-safe async downloader used by `SyncAcpRegistry` and `InstallAgentAdapter`.
///
/// Production uses [`WebPkiRegistryFetcher`]; tests inject a local fixture fetcher without real
/// network access.
pub trait RegistryHttpFetcher: Send + Sync + fmt::Debug {
    /// Streams `url` to `dest`, enforcing `https://`, redirect limits, timeouts, and `max_bytes`.
    /// Returns the exact number of bytes written.
    fn fetch_to_file<'a>(
        &'a self,
        url: &'a str,
        dest: &'a Path,
        max_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = DaemonResult<u64>> + Send + 'a>>;
}

/// Validates that `raw` is a well-formed `https://` URI with a non-empty host.
///
/// # Errors
/// Returns [`DaemonError::InvalidArgument`] if the URL is malformed or does not use `https://`.
pub fn validate_https_url(raw: &str) -> DaemonResult<Uri> {
    let trimmed = raw.trim();
    let uri: Uri = trimmed
        .parse()
        .map_err(|e| DaemonError::invalid(format!("invalid URL `{trimmed}`: {e}")))?;
    if uri.scheme_str() != Some("https") {
        return Err(DaemonError::invalid(format!(
            "only https:// URLs are permitted (got `{trimmed}`)"
        )));
    }
    if uri.host().is_none_or(str::is_empty) {
        return Err(DaemonError::invalid(format!(
            "URL `{trimmed}` is missing a host"
        )));
    }
    Ok(uri)
}

/// Resolves an HTTP `Location` redirect header against `current` and requires the target to use
/// `https://` (ADR 0010 §4.2).
///
/// # Errors
/// Returns [`DaemonError::FailedPrecondition`] if the redirect target is malformed or downgrades
/// away from `https://`.
pub fn resolve_redirect_uri(current: &Uri, location: &str) -> DaemonResult<Uri> {
    let trimmed = location.trim();
    if trimmed.is_empty() {
        return Err(DaemonError::precondition(
            "redirect missing Location header",
        ));
    }
    // Scheme-relative redirect (`//host/path`): always stay on https.
    if let Some(rest) = trimmed.strip_prefix("//") {
        let candidate = format!("https://{rest}");
        return validate_https_url(&candidate)
            .map_err(|e| DaemonError::precondition(format!("unsafe redirect: {e}")));
    }
    // Absolute redirect: must be https://.
    if trimmed.contains("://") {
        return validate_https_url(trimmed)
            .map_err(|e| DaemonError::precondition(format!("unsafe redirect: {e}")));
    }
    // Path-relative redirect against current authority.
    let authority = current
        .authority()
        .ok_or_else(|| DaemonError::precondition("current URI has no authority"))?;
    let path_and_query = if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        let base_path = current.path();
        let dir = base_path.rsplit_once('/').map_or("/", |(prefix, _)| prefix);
        if dir.is_empty() {
            format!("/{trimmed}")
        } else {
            format!("{dir}/{trimmed}")
        }
    };
    let candidate = format!("https://{authority}{path_and_query}");
    validate_https_url(&candidate)
        .map_err(|e| DaemonError::precondition(format!("unsafe redirect: {e}")))
}

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

/// Builds the `WebPKI` `rustls::RootCertStore` from `webpki-roots` plus optional extra PEM roots
/// from `ssl_cert_file` (typically `SSL_CERT_FILE`, ADR 0010 §4.2).
#[must_use]
pub fn build_root_cert_store(ssl_cert_file: Option<&Path>) -> RootCertStore {
    let mut store = RootCertStore::empty();
    store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = ssl_cert_file.filter(|p| !p.as_os_str().is_empty()) {
        match CertificateDer::pem_file_iter(path) {
            Ok(iter) => {
                let mut added = 0usize;
                for cert_res in iter {
                    match cert_res {
                        Ok(cert) => {
                            if let Err(error) = store.add(cert) {
                                tracing::warn!(path = %path.display(), %error, "ignoring invalid PEM cert in SSL_CERT_FILE");
                            } else {
                                added += 1;
                            }
                        }
                        Err(error) => {
                            tracing::warn!(path = %path.display(), %error, "ignoring unreadable PEM entry in SSL_CERT_FILE");
                        }
                    }
                }
                tracing::debug!(path = %path.display(), added, "loaded extra PEM roots from SSL_CERT_FILE");
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "failed to open SSL_CERT_FILE for extra PEM roots");
            }
        }
    }
    store
}

/// Production HTTPS fetcher backed by `hyper-util` + `hyper-rustls` (`ring` provider only).
pub struct WebPkiRegistryFetcher {
    client: Client<hyper_rustls::HttpsConnector<HttpConnector>, Empty<Bytes>>,
    request_timeout: Duration,
    read_timeout: Duration,
}

impl fmt::Debug for WebPkiRegistryFetcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebPkiRegistryFetcher")
            .field("request_timeout", &self.request_timeout)
            .field("read_timeout", &self.read_timeout)
            .finish_non_exhaustive()
    }
}

impl WebPkiRegistryFetcher {
    /// Creates a new `WebPKI` HTTPS fetcher using the `ring` crypto provider, `webpki-roots`, and
    /// optional extra PEM roots from `SSL_CERT_FILE`.
    ///
    /// # Errors
    /// Returns an error if the rustls `ClientConfig` cannot be constructed.
    pub fn new() -> anyhow::Result<Self> {
        let ssl_cert_file = std::env::var_os("SSL_CERT_FILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::with_extra_roots(ssl_cert_file.as_deref())
    }

    /// Creates a fetcher with an explicit optional PEM root bundle path (for tests).
    ///
    /// # Errors
    /// Returns an error if the rustls `ClientConfig` cannot be constructed.
    pub fn with_extra_roots(ssl_cert_file: Option<&Path>) -> anyhow::Result<Self> {
        let roots = build_root_cert_store(ssl_cert_file);
        let tls_config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|e| anyhow::anyhow!("configure rustls protocol versions: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();

        let https = HttpsConnectorBuilder::new()
            .with_tls_config(tls_config)
            .https_only()
            .enable_http1()
            .enable_http2()
            .build();

        let client = Client::builder(TokioExecutor::new()).build(https);
        Ok(Self {
            client,
            request_timeout: HTTP_REQUEST_TIMEOUT,
            read_timeout: HTTP_READ_TIMEOUT,
        })
    }

    async fn fetch_inner(&self, url: &str, dest: &Path, max_bytes: u64) -> DaemonResult<u64> {
        let mut current = validate_https_url(url)?;
        let mut redirects = 0usize;

        let response = loop {
            let req = http::Request::builder()
                .method(http::Method::GET)
                .uri(current.clone())
                .header(
                    http::header::USER_AGENT,
                    format!("soramuxd/{}", env!("CARGO_PKG_VERSION")),
                )
                .header(http::header::ACCEPT, "*/*")
                .body(Empty::<Bytes>::new())
                .map_err(|e| DaemonError::Internal(format!("build registry HTTP request: {e}")))?;

            let resp = tokio::time::timeout(self.request_timeout, self.client.request(req))
                .await
                .map_err(|_| {
                    DaemonError::unavailable(format!(
                        "HTTPS request to `{current}` timed out after {:?}",
                        self.request_timeout
                    ))
                })?
                .map_err(|e| {
                    DaemonError::unavailable(format!("HTTPS request to `{current}` failed: {e}"))
                })?;

            let status = resp.status();
            if is_redirect_status(status) {
                if redirects >= MAX_REDIRECTS {
                    return Err(DaemonError::precondition(format!(
                        "exceeded maximum of {MAX_REDIRECTS} HTTPS redirects fetching `{url}`"
                    )));
                }
                let location = resp
                    .headers()
                    .get(http::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| {
                        DaemonError::precondition(format!(
                            "HTTP {status} redirect from `{current}` missing valid Location header"
                        ))
                    })?;
                current = resolve_redirect_uri(&current, location)?;
                redirects += 1;
                continue;
            }

            if !status.is_success() {
                return Err(DaemonError::unavailable(format!(
                    "HTTPS GET `{current}` returned HTTP {}",
                    status.as_u16()
                )));
            }
            break resp;
        };

        check_content_length(response.headers(), max_bytes)?;
        stream_body_to_file_capped(response.into_body(), dest, max_bytes, self.read_timeout).await
    }
}

impl RegistryHttpFetcher for WebPkiRegistryFetcher {
    fn fetch_to_file<'a>(
        &'a self,
        url: &'a str,
        dest: &'a Path,
        max_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = DaemonResult<u64>> + Send + 'a>> {
        Box::pin(self.fetch_inner(url, dest, max_bytes))
    }
}

/// Checks `Content-Length` up front for fast rejection when a response advertises an oversize body.
fn check_content_length(headers: &HeaderMap, max_bytes: u64) -> DaemonResult<()> {
    if let Some(val) = headers.get(http::header::CONTENT_LENGTH)
        && let Ok(text) = val.to_str()
        && let Ok(len) = text.trim().parse::<u64>()
        && len > max_bytes
    {
        return Err(DaemonError::precondition(format!(
            "response Content-Length ({len} bytes) exceeds maximum allowed size ({max_bytes} bytes)"
        )));
    }
    Ok(())
}

/// Streams an HTTP response body directly to `dest`, enforcing `max_bytes` and per-frame
/// `read_timeout`. Cleans up `dest` on any error.
///
/// # Errors
/// Returns an error if the destination file cannot be created/written, a frame times out or fails
/// to read, or the streamed size exceeds `max_bytes`.
pub async fn stream_body_to_file_capped<B>(
    mut body: B,
    dest: &Path,
    max_bytes: u64,
    read_timeout: Duration,
) -> DaemonResult<u64>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
    B::Error: fmt::Display,
{
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| {
            DaemonError::Internal(format!("create dir `{}`: {e}", parent.display()))
        })?;
    }
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| DaemonError::Internal(format!("create `{}`: {e}", dest.display())))?;

    let mut written: u64 = 0;
    let res: DaemonResult<u64> = async {
        loop {
            let next = tokio::time::timeout(read_timeout, body.frame())
                .await
                .map_err(|_| {
                    DaemonError::unavailable(format!(
                        "timed out reading HTTPS response body after {read_timeout:?}"
                    ))
                })?;
            let Some(frame_res) = next else {
                break;
            };
            let frame = frame_res.map_err(|e| {
                DaemonError::unavailable(format!("reading HTTPS response body: {e}"))
            })?;
            if let Ok(chunk) = frame.into_data() {
                let len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
                let next_total = written.saturating_add(len);
                if next_total > max_bytes {
                    return Err(DaemonError::precondition(format!(
                        "response body exceeds maximum allowed size ({max_bytes} bytes)"
                    )));
                }
                file.write_all(&chunk).await.map_err(|e| {
                    DaemonError::Internal(format!("writing `{}`: {e}", dest.display()))
                })?;
                written = next_total;
            }
        }
        file.flush()
            .await
            .map_err(|e| DaemonError::Internal(format!("flushing `{}`: {e}", dest.display())))?;
        file.sync_all()
            .await
            .map_err(|e| DaemonError::Internal(format!("syncing `{}`: {e}", dest.display())))?;
        Ok(written)
    }
    .await;

    if res.is_err() {
        drop(file);
        let _ = tokio::fs::remove_file(dest).await;
    }
    res
}

// ---------------------------------------------------------------------------
// Canonical ACP Registry JSON schema & atomic cache
// ---------------------------------------------------------------------------

/// Parsed binary target distribution from `registry.json` (`distribution.binary.<target>`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BinaryDistribution {
    /// HTTPS URL to `.tar.gz` / `.tgz` / `.zip` / raw executable.
    pub archive: String,
    /// Executable command path relative to the extracted directory (e.g. `"./goose"`).
    pub cmd: String,
    /// Extra argv passed after `cmd`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables defined by the manifest.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional SHA-256 hex digest (required by default unless `allow_unverified = true`).
    #[serde(default)]
    pub sha256: Option<String>,
}

/// Parsed `npx` or `uvx` distribution from `registry.json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PackageDistribution {
    /// Package coordinate (e.g. `"@scope/pkg@1.2.3"` or `"pkg==1.2.3"` or bare package name).
    pub package: String,
    /// Extra argv passed to the entrypoint.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables defined by the manifest.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Distribution section of an ACP Registry agent entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedDistribution {
    /// Platform-keyed binary distributions (keys already validated as safe path segments).
    pub binary: BTreeMap<String, BinaryDistribution>,
    /// Optional Node/npm (`npx`) distribution.
    pub npx: Option<PackageDistribution>,
    /// Optional Python `uv` (`uvx`) distribution.
    pub uvx: Option<PackageDistribution>,
}

/// One validated agent entry from the canonical ACP Registry `registry.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRegistryAgent {
    /// Validated registry id (produces `provider_id = "registry:<id>"`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Validated version segment.
    pub version: String,
    /// Short description.
    pub description: String,
    /// Validated distribution methods.
    pub distribution: ParsedDistribution,
}

#[derive(Debug, Deserialize)]
struct RawRegistryDocument {
    #[serde(default)]
    agents: Vec<RawRegistryAgent>,
}

#[derive(Debug, Deserialize)]
struct RawRegistryAgent {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    distribution: RawDistribution,
}

#[derive(Debug, Default, Deserialize)]
struct RawDistribution {
    #[serde(default)]
    binary: BTreeMap<String, BinaryDistribution>,
    #[serde(default)]
    npx: Option<PackageDistribution>,
    #[serde(default)]
    uvx: Option<PackageDistribution>,
}

/// Parses canonical ACP Registry `registry.json`, dropping any entry with an invalid `id`,
/// `version`, or empty distribution (and dropping invalid binary `target` keys) with a warning
/// (ADR 0010 §4.2).
///
/// # Errors
/// Returns [`DaemonError::InvalidArgument`] if the JSON itself is malformed.
pub fn parse_registry_json(raw: &str) -> DaemonResult<Vec<ParsedRegistryAgent>> {
    let doc: RawRegistryDocument = serde_json::from_str(raw)
        .map_err(|e| DaemonError::invalid(format!("invalid ACP registry JSON: {e}")))?;
    let mut out = Vec::with_capacity(doc.agents.len());

    for agent in doc.agents {
        let id = agent.id.trim();
        let version = agent.version.trim();
        if let Err(err) = validate_identifier_segment("registry agent", id) {
            tracing::warn!(raw_id = %agent.id, %err, "dropping ACP registry entry with invalid id");
            continue;
        }
        if let Err(err) = ProviderId::parse(&format!("registry:{id}")) {
            tracing::warn!(id, %err, "dropping ACP registry entry with invalid derived provider_slug");
            continue;
        }
        if let Err(err) = validate_identifier_segment("registry version", version) {
            tracing::warn!(id, raw_version = %agent.version, %err, "dropping ACP registry entry with invalid version");
            continue;
        }

        let mut binary = BTreeMap::new();
        for (target, dist) in agent.distribution.binary {
            if let Err(err) = validate_identifier_segment("binary target", &target) {
                tracing::warn!(id, %target, %err, "dropping invalid binary target from ACP registry entry");
                continue;
            }
            binary.insert(target, dist);
        }

        if binary.is_empty() && agent.distribution.npx.is_none() && agent.distribution.uvx.is_none()
        {
            tracing::warn!(
                id,
                "dropping ACP registry entry with no supported distribution"
            );
            continue;
        }

        let name = {
            let trimmed = agent.name.trim();
            if trimmed.is_empty() {
                id.to_owned()
            } else {
                trimmed.to_owned()
            }
        };

        out.push(ParsedRegistryAgent {
            id: id.to_owned(),
            name,
            version: version.to_owned(),
            description: agent.description.trim().to_owned(),
            distribution: ParsedDistribution {
                binary,
                npx: agent.distribution.npx,
                uvx: agent.distribution.uvx,
            },
        });
    }

    Ok(out)
}

/// Path to the cached ACP Registry file (`<data_dir>/cache/acp-registry/registry.json`).
#[must_use]
pub fn registry_cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join(REGISTRY_CACHE_REL_PATH)
}

/// Fetches `registry_url` via `fetcher`, validates the JSON, and atomically saves it to
/// `<data_dir>/cache/acp-registry/registry.json` (ADR 0010 §4.2).
///
/// # Errors
/// Returns download, size-cap, JSON validation, or filesystem errors.
pub async fn sync_registry_to_cache(
    fetcher: &dyn RegistryHttpFetcher,
    data_dir: &Path,
    registry_url: &str,
) -> DaemonResult<(Vec<ParsedRegistryAgent>, i64)> {
    let final_path = registry_cache_path(data_dir);
    let parent = final_path
        .parent()
        .ok_or_else(|| DaemonError::Internal("registry cache path has no parent".to_owned()))?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|e| DaemonError::Internal(format!("create registry cache dir: {e}")))?;

    let tmp_path = parent.join(format!(
        ".registry-{}.tmp",
        uuid::Uuid::now_v7().hyphenated()
    ));

    let download = fetcher
        .fetch_to_file(registry_url, &tmp_path, MAX_REGISTRY_JSON_BYTES)
        .await;
    if let Err(err) = download {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err);
    }

    let raw = match tokio::fs::read_to_string(&tmp_path).await {
        Ok(s) => s,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(DaemonError::Internal(format!(
                "read downloaded registry.json: {e}"
            )));
        }
    };

    let entries = match parse_registry_json(&raw) {
        Ok(entries) => entries,
        Err(err) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err);
        }
    };

    tokio::fs::rename(&tmp_path, &final_path)
        .await
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            DaemonError::Internal(format!("atomically promote registry.json: {e}"))
        })?;

    let synced_unix_ms = file_mtime_unix_ms(&final_path).unwrap_or_else(crate::context::now_ms);
    Ok((entries, synced_unix_ms))
}

/// Reads and parses the cached `<data_dir>/cache/acp-registry/registry.json`, returning an empty
/// list and `synced_unix_ms = 0` when the cache does not exist yet.
///
/// # Errors
/// Returns an error if the cache file exists but cannot be read or parsed.
pub fn load_cached_registry(data_dir: &Path) -> DaemonResult<(Vec<ParsedRegistryAgent>, i64)> {
    let path = registry_cache_path(data_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(err) => {
            return Err(DaemonError::Internal(format!(
                "read `{}`: {err}",
                path.display()
            )));
        }
    };
    let entries = parse_registry_json(&raw)?;
    let synced_unix_ms = file_mtime_unix_ms(&path).unwrap_or(0);
    Ok((entries, synced_unix_ms))
}

fn file_mtime_unix_ms(path: &Path) -> Option<i64> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let ts = jiff::Timestamp::try_from(modified).ok()?;
    Some(ts.as_millisecond())
}

/// Projects parsed registry entries into wire [`AcpRegistryEntry`] messages, applying the optional
/// substring `query` filter and annotating `installed` / `installed_version` from `catalog`.
#[must_use]
pub fn project_registry_entries(
    entries: &[ParsedRegistryAgent],
    catalog: &AgentCatalog,
    query: &str,
) -> Vec<AcpRegistryEntry> {
    project_registry_entries_for_target(entries, catalog, query, current_registry_target())
}

/// Like [`project_registry_entries`] with an explicit binary target for deterministic testing.
#[must_use]
pub fn project_registry_entries_for_target(
    entries: &[ParsedRegistryAgent],
    catalog: &AgentCatalog,
    query: &str,
    target: &str,
) -> Vec<AcpRegistryEntry> {
    let needle = query.trim().to_ascii_lowercase();
    entries
        .iter()
        .filter(|e| {
            needle.is_empty()
                || e.id.to_ascii_lowercase().contains(&needle)
                || e.name.to_ascii_lowercase().contains(&needle)
                || e.description.to_ascii_lowercase().contains(&needle)
        })
        .map(|e| {
            let (distribution_kind, sha256_present) =
                if let Some(bin) = e.distribution.binary.get(target) {
                    (
                        "binary".to_owned(),
                        bin.sha256.as_deref().is_some_and(|s| !s.trim().is_empty()),
                    )
                } else if e.distribution.npx.is_some() {
                    ("npx".to_owned(), false)
                } else if e.distribution.uvx.is_some() {
                    ("uvx".to_owned(), false)
                } else {
                    ("binary".to_owned(), false)
                };
            let provider_id = format!("registry:{}", e.id);
            let installed_rec = catalog.installed_adapters.get(&provider_id);
            AcpRegistryEntry {
                id: e.id.clone(),
                name: e.name.clone(),
                version: e.version.clone(),
                description: e.description.clone(),
                distribution_kind,
                sha256_present,
                installed: installed_rec.is_some(),
                installed_version: installed_rec.map_or_else(String::new, |r| r.version.clone()),
                ..Default::default()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;

    #[test]
    fn https_url_and_redirect_validation_rejects_downgrades() {
        assert!(validate_https_url("https://cdn.agentclientprotocol.com/registry.json").is_ok());
        assert!(validate_https_url("http://cdn.agentclientprotocol.com/registry.json").is_err());
        assert!(validate_https_url("file:///etc/passwd").is_err());

        let base: Uri = "https://github.com/org/repo/releases/download/v1/app.tar.gz"
            .parse()
            .unwrap();
        let ok_abs =
            resolve_redirect_uri(&base, "https://objects.githubusercontent.com/blob").unwrap();
        assert_eq!(ok_abs.scheme_str(), Some("https"));

        let ok_rel = resolve_redirect_uri(&base, "/other/path.tar.gz").unwrap();
        assert_eq!(ok_rel.to_string(), "https://github.com/other/path.tar.gz");

        let ok_scheme_rel = resolve_redirect_uri(&base, "//cdn.example.com/asset.tar.gz").unwrap();
        assert_eq!(
            ok_scheme_rel.to_string(),
            "https://cdn.example.com/asset.tar.gz"
        );

        // Downgrade to http:// must be rejected.
        assert!(resolve_redirect_uri(&base, "http://cdn.example.com/asset.tar.gz").is_err());
        assert!(resolve_redirect_uri(&base, "ftp://cdn.example.com/asset.tar.gz").is_err());
    }

    #[tokio::test]
    async fn stream_body_enforces_size_cap_and_cleans_up_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let ok_dest = dir.path().join("ok.bin");
        let n = stream_body_to_file_capped(
            Full::new(Bytes::from_static(b"hello world")),
            &ok_dest,
            11,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(n, 11);
        assert_eq!(std::fs::read(&ok_dest).unwrap(), b"hello world");

        let too_big_dest = dir.path().join("too_big.bin");
        let err = stream_body_to_file_capped(
            Full::new(Bytes::from_static(b"0123456789ab")),
            &too_big_dest,
            10,
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DaemonError::FailedPrecondition(_)), "{err}");
        assert!(
            !too_big_dest.exists(),
            "partial file must be removed when size cap is exceeded"
        );
    }

    #[test]
    fn parse_registry_drops_invalid_identifiers_and_keeps_valid_entries() {
        let raw = r#"{
            "version": "1.0.0",
            "agents": [
                {
                    "id": "goose",
                    "name": "Goose",
                    "version": "1.2.0",
                    "description": "Block agent",
                    "distribution": {
                        "binary": {
                            "linux-x86_64": {
                                "archive": "https://example.com/goose.tar.gz",
                                "cmd": "./goose",
                                "args": ["acp"],
                                "sha256": "deadbeef"
                            },
                            "../bad-target": {
                                "archive": "https://example.com/evil.tar.gz",
                                "cmd": "./evil"
                            }
                        }
                    }
                },
                {
                    "id": "../escape",
                    "name": "Evil",
                    "version": "1.0.0",
                    "distribution": {
                        "npx": { "package": "evil@1.0.0" }
                    }
                },
                {
                    "id": "bad:colon",
                    "name": "Colon",
                    "version": "1.0.0",
                    "distribution": {
                        "npx": { "package": "bad@1.0.0" }
                    }
                },
                {
                    "id": "good-npx",
                    "name": "Good NPX",
                    "version": "2.0.0",
                    "distribution": {
                        "npx": { "package": "@org/good@2.0.0", "args": ["--acp"] }
                    }
                },
                {
                    "id": "bad-ver",
                    "name": "Bad Version",
                    "version": "../1.0",
                    "distribution": {
                        "uvx": { "package": "pkg==1.0" }
                    }
                }
            ]
        }"#;

        let parsed = parse_registry_json(raw).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "goose");
        assert_eq!(parsed[0].distribution.binary.len(), 1);
        assert!(parsed[0].distribution.binary.contains_key("linux-x86_64"));
        assert_eq!(parsed[1].id, "good-npx");

        let catalog = AgentCatalog::builtin_default();
        let projected =
            project_registry_entries_for_target(&parsed, &catalog, "goo", "linux-x86_64");
        assert_eq!(projected.len(), 2);
        assert_eq!(projected[0].distribution_kind, "binary");
        assert!(projected[0].sha256_present);
        assert_eq!(projected[1].distribution_kind, "npx");
        assert!(!projected[1].sha256_present);
    }

    #[test]
    fn webpki_client_constructs_with_ring_provider() {
        let fetcher = WebPkiRegistryFetcher::with_extra_roots(None).unwrap();
        assert_eq!(fetcher.request_timeout, HTTP_REQUEST_TIMEOUT);
    }
}
