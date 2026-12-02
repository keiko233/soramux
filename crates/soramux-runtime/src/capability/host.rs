//! Host-runtime [`CapabilityProbe`] implementation
//! (docs/architecture/agent-capability-discovery.md §3.2, §7).
//!
//! Runs bounded single-shot CLI catalog commands via [`HostDriver::run_helper_bounded`] and
//! non-prompting ACP probes via [`AcpSessionHandle::probe`], always using the profile's
//! sanitized environment (`build_sanitized_env`, zero ambient credentials, no
//! `SORAMUX_SESSION_TOKEN`) and a fresh `0700` scratch cwd under `<data_dir>/probe/<uuidv7>`
//! that is removed immediately after teardown.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use soramux_core::capability::{
    CAPABILITY_PROBE_SOFT_TTL_MS, CapabilityProbeOutcome, truncate_error_message,
};
use soramux_core::proto::{AgentProvider, AgentTransport, CapabilitySource, RuntimeKind};
use soramux_core::runtime::{
    RuntimeDriver as _, SpawnSpec, antigravity_isolation_args, build_sanitized_env,
};

use crate::RuntimeError;
use crate::acp::{AcpProbeResult, AcpSessionHandle, config_options_to_probe_outcome};
use crate::capability::parsers::{
    codex::{self, CodexModelsCache},
    opencode,
    redact::redact_secrets,
};
use crate::capability::{
    CapabilityProbe, CapabilityProbeError, CapabilityProbeRequest, ProbeFuture,
};
use crate::host::{HostDriver, HostProcess, find_on_path, read_capped};

/// Bounded timeout for single-shot CLI capability probes (spec §3.2: 10 s).
pub const CLI_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum stdout / stderr bytes captured by CLI capability probes (spec §3.2: 1 MiB).
pub const CLI_PROBE_MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// Bounded timeout for non-prompting ACP capability probes (`initialize` -> `session/new`).
pub const ACP_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum stderr bytes drained while an ACP probe process is running (prevents pipe backpressure).
const ACP_STDERR_DRAIN_CAP: usize = 16 * 1024;

/// Allowed positive clock skew when validating `models_cache.json`'s `fetched_at` timestamp (60 s).
const CACHE_FUTURE_SKEW_MS: i64 = 60_000;

/// Host-runtime implementation of [`CapabilityProbe`].
///
/// Executes per-provider capability discovery chains on the local host using [`HostDriver`]
/// and [`AcpSessionHandle::probe`]. Non-host [`RuntimeKind`]s are rejected with
/// [`CapabilityProbeError::UnsupportedRuntime`].
#[derive(Debug, Clone)]
pub struct HostCapabilityProbe {
    driver: HostDriver,
    cli_timeout: Duration,
    acp_timeout: Duration,
    max_output_bytes: usize,
    path_override: Option<OsString>,
    codex_cache_ttl_ms: i64,
}

impl Default for HostCapabilityProbe {
    fn default() -> Self {
        Self::new()
    }
}

impl HostCapabilityProbe {
    /// Creates a host capability probe with default spec §3.2 limits (10 s timeout, 1 MiB cap).
    #[must_use]
    pub fn new() -> Self {
        Self::with_driver(HostDriver::new())
    }

    /// Creates a host capability probe backed by an explicit [`HostDriver`].
    #[must_use]
    pub fn with_driver(driver: HostDriver) -> Self {
        Self {
            driver,
            cli_timeout: CLI_PROBE_TIMEOUT,
            acp_timeout: ACP_PROBE_TIMEOUT,
            max_output_bytes: CLI_PROBE_MAX_OUTPUT_BYTES,
            path_override: None,
            codex_cache_ttl_ms: CAPABILITY_PROBE_SOFT_TTL_MS,
        }
    }

    /// Overrides the `PATH` searched for provider binaries and forwarded into sanitized child
    /// environments. Useful for deterministic tests without mutating process-global `PATH`.
    #[must_use]
    pub fn with_path(mut self, path: impl Into<OsString>) -> Self {
        self.path_override = Some(path.into());
        self
    }

    /// Overrides the timeout applied to both CLI and ACP probe steps.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.cli_timeout = timeout;
        self.acp_timeout = timeout;
        self
    }

    fn sanitized_env(&self, request: &CapabilityProbeRequest) -> BTreeMap<String, String> {
        let spec = request.account_env_spec(cfg!(target_os = "macos"));
        build_sanitized_env(&spec, |key| {
            if key == "PATH"
                && let Some(override_path) = &self.path_override
            {
                return Some(override_path.to_string_lossy().into_owned());
            }
            std::env::var(key).ok()
        })
    }

    async fn probe_host(
        &self,
        request: CapabilityProbeRequest,
    ) -> Result<CapabilityProbeOutcome, CapabilityProbeError> {
        if request.runtime_kind != RuntimeKind::RUNTIME_KIND_HOST {
            return Err(CapabilityProbeError::UnsupportedRuntime(
                request.runtime_kind,
            ));
        }

        let env = self.sanitized_env(&request);
        match request.provider {
            AgentProvider::AGENT_PROVIDER_CODEX => self.probe_codex(&request, &env).await,
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => self.probe_claude(&request, &env).await,
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => {
                self.probe_antigravity(&request, &env).await
            }
            AgentProvider::AGENT_PROVIDER_OPENCODE => self.probe_opencode(&request, &env).await,
            // Spec §3.2: Cursor probing stays disabled until profile isolation, `cursor-agent models`,
            // and `cursor-agent acp` stability are empirically verified.
            AgentProvider::AGENT_PROVIDER_CURSOR
            | AgentProvider::AGENT_PROVIDER_CUSTOM
            | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => {
                Err(CapabilityProbeError::UnsupportedProvider(request.provider))
            }
        }
    }

    /// Codex chain (spec §3.2):
    /// 1. `$CODEX_HOME/models_cache.json` (zero-spawn local cache, skipped on `force = true`)
    /// 2. `codex debug models` (never `--bundled`)
    /// 3. `codex-acp` ACP probe-only session
    async fn probe_codex(
        &self,
        request: &CapabilityProbeRequest,
        env: &BTreeMap<String, String>,
    ) -> Result<CapabilityProbeOutcome, CapabilityProbeError> {
        // Step 1: zero-spawn local cache read.
        if !request.force
            && let Some(outcome) = self.try_codex_local_cache(request, env).await
        {
            return Ok(outcome);
        }

        let mut last_error: Option<CapabilityProbeError> = None;

        // Step 2: `codex debug models` (never pass `--bundled`).
        if let Some(codex_bin) = resolve_binary("codex", env) {
            let argv = vec![
                codex_bin.to_string_lossy().into_owned(),
                "debug".to_owned(),
                "models".to_owned(),
            ];
            match self
                .run_cli_step(request, env, argv, "codex debug models")
                .await
            {
                Ok(stdout) => match codex::parse_debug_models(&stdout) {
                    Ok(catalog) => {
                        return Ok(catalog
                            .into_probe_outcome(CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE));
                    }
                    Err(err) => {
                        tracing::debug!(
                            profile_id = %request.profile_id,
                            error = %err,
                            "codex debug models parse failed; falling back to codex-acp"
                        );
                        last_error = Some(CapabilityProbeError::ParseError {
                            source_name: "codex debug models",
                            message: redact_for_request(&err.to_string(), request),
                        });
                    }
                },
                Err(err) => {
                    tracing::debug!(
                        profile_id = %request.profile_id,
                        error = %err,
                        "codex debug models failed; falling back to codex-acp"
                    );
                    last_error = Some(err);
                }
            }
        }

        // Step 3: `codex-acp` ACP probe-only session.
        if let Some(acp_bin) = resolve_binary("codex-acp", env) {
            let argv = vec![acp_bin.to_string_lossy().into_owned()];
            return match self.run_acp_step(request, env, argv).await {
                Ok(outcome) if has_acp_signal(&outcome) => Ok(outcome),
                Ok(empty) => match last_error {
                    Some(err) => Err(err),
                    None => Ok(empty),
                },
                Err(err) => Err(err),
            };
        }

        match last_error {
            Some(err) => Err(err),
            None => Err(CapabilityProbeError::NotInstalled {
                provider: AgentProvider::AGENT_PROVIDER_CODEX,
                detail: "neither `codex` nor `codex-acp` found on PATH".to_owned(),
            }),
        }
    }

    async fn try_codex_local_cache(
        &self,
        request: &CapabilityProbeRequest,
        env: &BTreeMap<String, String>,
    ) -> Option<CapabilityProbeOutcome> {
        let codex_home = env
            .get("CODEX_HOME")
            .map_or_else(|| request.isolated_config_dir.clone(), PathBuf::from);
        let cache_path = codex_home.join("models_cache.json");
        let bytes = match tokio::fs::read(&cache_path).await {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(err) => {
                tracing::debug!(
                    path = %cache_path.display(),
                    error = %err,
                    "failed to read codex models_cache.json"
                );
                return None;
            }
        };
        let cache = match codex::parse_models_cache(&bytes) {
            Ok(cache) => cache,
            Err(err) => {
                tracing::debug!(
                    path = %cache_path.display(),
                    error = %err,
                    "failed to parse codex models_cache.json"
                );
                return None;
            }
        };
        let now_ms = jiff::Timestamp::now().as_millisecond();
        // Zero-spawn step: binary version is not known here, so `known_binary_version` is `None`.
        if !is_codex_cache_valid(&cache, None, now_ms, self.codex_cache_ttl_ms) {
            tracing::debug!(
                path = %cache_path.display(),
                fetched_at = ?cache.fetched_at,
                "codex models_cache.json is stale or missing valid timestamp"
            );
            return None;
        }
        Some(
            cache
                .catalog
                .into_probe_outcome(CapabilitySource::CAPABILITY_SOURCE_LOCAL_CACHE),
        )
    }

    /// Claude Code chain (spec §3.2):
    /// ACP probe via `claude-agent-acp` only. If absent, returns `CAPABILITY_SOURCE_NONE`
    /// (not an error). Never invokes `claude --bare` or undocumented `stream-json`.
    async fn probe_claude(
        &self,
        request: &CapabilityProbeRequest,
        env: &BTreeMap<String, String>,
    ) -> Result<CapabilityProbeOutcome, CapabilityProbeError> {
        let Some(acp_bin) = resolve_binary("claude-agent-acp", env) else {
            return Ok(CapabilityProbeOutcome {
                source: CapabilitySource::CAPABILITY_SOURCE_NONE,
                ..Default::default()
            });
        };
        let argv = vec![acp_bin.to_string_lossy().into_owned()];
        self.run_acp_step(request, env, argv).await
    }

    /// Antigravity chain (spec §3.2):
    /// 1. `agy acp` with [`antigravity_isolation_args`].
    /// 2. `agy models` CLI fallback is gated off until `--gemini-dir` / `--app-data-dir`
    ///    isolation is empirically verified.
    async fn probe_antigravity(
        &self,
        request: &CapabilityProbeRequest,
        env: &BTreeMap<String, String>,
    ) -> Result<CapabilityProbeOutcome, CapabilityProbeError> {
        let Some(agy_bin) = resolve_binary("agy", env) else {
            return Err(CapabilityProbeError::NotInstalled {
                provider: AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
                detail: "`agy` not found on PATH".to_owned(),
            });
        };
        let mut argv = vec![agy_bin.to_string_lossy().into_owned(), "acp".to_owned()];
        argv.extend(antigravity_isolation_args(&request.isolated_config_dir));

        let acp_result = self.run_acp_step(request, env, argv).await;

        // TODO(capability-discovery, spec §3.2): Gated `agy models` CLI fallback is intentionally
        // disabled until empirical verification confirms that `agy models` strictly honors
        // `--gemini-dir` and `--app-data-dir` (never reading ambient `~/.gemini`) and a fixture-
        // tested parser exists for authenticated `agy models` output.
        acp_result
    }

    /// `OpenCode` chain (spec §3.2):
    /// 1. `opencode models` (with `--refresh` when `request.force == true`)
    /// 2. `opencode acp` ACP probe-only session
    async fn probe_opencode(
        &self,
        request: &CapabilityProbeRequest,
        env: &BTreeMap<String, String>,
    ) -> Result<CapabilityProbeOutcome, CapabilityProbeError> {
        let Some(opencode_bin) = resolve_binary("opencode", env) else {
            return Err(CapabilityProbeError::NotInstalled {
                provider: AgentProvider::AGENT_PROVIDER_OPENCODE,
                detail: "`opencode` not found on PATH".to_owned(),
            });
        };
        let bin_str = opencode_bin.to_string_lossy().into_owned();

        // Step 1: `opencode models [--refresh]`.
        let mut cli_argv = vec![bin_str.clone(), "models".to_owned()];
        let cmd_label = if request.force {
            cli_argv.push("--refresh".to_owned());
            "opencode models --refresh"
        } else {
            "opencode models"
        };

        let last_error = match self.run_cli_step(request, env, cli_argv, cmd_label).await {
            Ok(stdout) => {
                let text = String::from_utf8_lossy(&stdout);
                match opencode::parse_models(&text) {
                    Ok(catalog) => {
                        return Ok(catalog
                            .into_probe_outcome(CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE));
                    }
                    Err(err) => {
                        tracing::debug!(
                            profile_id = %request.profile_id,
                            error = %err,
                            "opencode models parse failed; falling back to opencode acp"
                        );
                        CapabilityProbeError::ParseError {
                            source_name: "opencode models",
                            message: redact_for_request(&err.to_string(), request),
                        }
                    }
                }
            }
            Err(err) => {
                tracing::debug!(
                    profile_id = %request.profile_id,
                    error = %err,
                    "opencode models failed; falling back to opencode acp"
                );
                err
            }
        };

        // Step 2: `opencode acp` ACP probe-only session.
        let acp_argv = vec![bin_str, "acp".to_owned()];
        match self.run_acp_step(request, env, acp_argv).await {
            Ok(outcome) if has_acp_signal(&outcome) => Ok(outcome),
            Ok(_) => Err(last_error),
            Err(err) => Err(err),
        }
    }

    /// Runs a single bounded CLI helper inside a fresh `0700` scratch directory and removes the
    /// scratch directory immediately after teardown.
    async fn run_cli_step(
        &self,
        request: &CapabilityProbeRequest,
        env: &BTreeMap<String, String>,
        argv: Vec<String>,
        command_label: &str,
    ) -> Result<Vec<u8>, CapabilityProbeError> {
        let scratch = ProbeScratchDir::create(&request.data_dir).await?;
        let spec = SpawnSpec {
            argv,
            cwd: scratch.path().to_path_buf(),
            env: env.clone(),
            transport: AgentTransport::AGENT_TRANSPORT_ACP,
            pty_size: (80, 24),
        };
        let run_res = self
            .driver
            .run_helper_bounded(spec, self.cli_timeout, self.max_output_bytes)
            .await;
        scratch.cleanup().await;

        let out = run_res.map_err(|err| map_runtime_error(err, request))?;
        if out.exit_code != 0 {
            let stderr_raw = String::from_utf8_lossy(&out.stderr);
            let stderr = redact_for_request(stderr_raw.trim(), request);
            return Err(CapabilityProbeError::CommandFailed {
                command: command_label.to_owned(),
                exit_code: Some(out.exit_code),
                stderr,
            });
        }
        Ok(out.stdout)
    }

    /// Runs a single probe-only ACP session inside a fresh `0700` scratch directory, tears down
    /// the child process, and removes the scratch directory immediately after teardown.
    async fn run_acp_step(
        &self,
        request: &CapabilityProbeRequest,
        env: &BTreeMap<String, String>,
        argv: Vec<String>,
    ) -> Result<CapabilityProbeOutcome, CapabilityProbeError> {
        let scratch = ProbeScratchDir::create(&request.data_dir).await?;
        let spec = SpawnSpec {
            argv,
            cwd: scratch.path().to_path_buf(),
            env: env.clone(),
            transport: AgentTransport::AGENT_TRANSPORT_ACP,
            pty_size: (80, 24),
        };

        let spawned = self.driver.spawn_agent(spec).await;
        let mut piped = match spawned {
            Ok(HostProcess::Acp(piped)) => piped,
            Ok(other) => {
                let _ = self.driver.teardown(other).await;
                scratch.cleanup().await;
                return Err(CapabilityProbeError::Runtime(RuntimeError::InvalidSpec(
                    "expected ACP piped process for capability probe".to_owned(),
                )));
            }
            Err(err) => {
                scratch.cleanup().await;
                return Err(map_runtime_error(err, request));
            }
        };

        let Some(stdin) = piped.stdin.take() else {
            let _ = self.driver.teardown(HostProcess::Acp(piped)).await;
            scratch.cleanup().await;
            return Err(CapabilityProbeError::Runtime(RuntimeError::InvalidSpec(
                "ACP probe process missing stdin pipe".to_owned(),
            )));
        };
        let Some(stdout) = piped.stdout.take() else {
            drop(stdin);
            let _ = self.driver.teardown(HostProcess::Acp(piped)).await;
            scratch.cleanup().await;
            return Err(CapabilityProbeError::Runtime(RuntimeError::InvalidSpec(
                "ACP probe process missing stdout pipe".to_owned(),
            )));
        };
        // Drain stderr so the child can never deadlock on a full pipe; never scrape it for auth.
        let stderr_drain = tokio::spawn(read_capped(piped.stderr.take(), ACP_STDERR_DRAIN_CAP));

        let probe_res = tokio::time::timeout(
            self.acp_timeout,
            AcpSessionHandle::probe(stdin, stdout, scratch.path().to_path_buf()),
        )
        .await;

        // Always kill/reap the child process and wait briefly for stderr drain before removing cwd.
        if let Err(err) = self.driver.teardown(HostProcess::Acp(piped)).await {
            tracing::debug!(error = %err, "ACP probe process teardown failed");
        }
        stderr_drain.abort();
        scratch.cleanup().await;

        let report = match probe_res {
            Ok(Ok(report)) => report,
            Ok(Err(err)) => return Err(map_runtime_error(err, request)),
            Err(_) => return Err(CapabilityProbeError::Timeout(self.acp_timeout)),
        };

        Ok(acp_report_to_outcome(&report, request))
    }
}

impl CapabilityProbe for HostCapabilityProbe {
    fn probe(&self, request: CapabilityProbeRequest) -> ProbeFuture<'_> {
        Box::pin(self.probe_host(request))
    }
}

/// Validates a parsed Codex `models_cache.json` against an optional known binary version and
/// a freshness TTL window (spec §3.2).
///
/// - When `known_binary_version` is `Some(ver)` and `cache.client_version` is `Some(cached_ver)`,
///   they must match; when `known_binary_version` is `None`, version validation is skipped.
/// - `cache.fetched_at` must be a valid RFC 3339 timestamp within `ttl_ms` of `now_unix_ms`
///   (allowing up to 60 s of future clock skew).
#[must_use]
pub fn is_codex_cache_valid(
    cache: &CodexModelsCache,
    known_binary_version: Option<&str>,
    now_unix_ms: i64,
    ttl_ms: i64,
) -> bool {
    if let (Some(expected), Some(actual)) = (known_binary_version, cache.client_version.as_deref())
        && expected != actual
    {
        return false;
    }

    let Some(fetched_at) = cache.fetched_at.as_deref() else {
        return false;
    };
    let Ok(ts) = fetched_at.parse::<jiff::Timestamp>() else {
        return false;
    };
    let fetched_ms = ts.as_millisecond();
    if fetched_ms > now_unix_ms.saturating_add(CACHE_FUTURE_SKEW_MS) {
        return false;
    }
    now_unix_ms.saturating_sub(fetched_ms) < ttl_ms
}

fn has_acp_signal(outcome: &CapabilityProbeOutcome) -> bool {
    outcome.auth_required || !outcome.models.is_empty() || !outcome.efforts.is_empty()
}

fn acp_report_to_outcome(
    report: &AcpProbeResult,
    request: &CapabilityProbeRequest,
) -> CapabilityProbeOutcome {
    if report.auth_required {
        let raw_msg = format_acp_auth_message(report);
        return CapabilityProbeOutcome {
            source: CapabilitySource::CAPABILITY_SOURCE_NONE,
            auth_required: true,
            error_message: redact_for_request(&raw_msg, request),
            ..Default::default()
        };
    }

    if let Some(info) = &report.init_info
        && let Some(outcome) = config_options_to_probe_outcome(
            &info.config_options,
            CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE,
        )
    {
        return outcome;
    }

    CapabilityProbeOutcome {
        source: CapabilitySource::CAPABILITY_SOURCE_NONE,
        ..Default::default()
    }
}

fn format_acp_auth_message(report: &AcpProbeResult) -> String {
    let base = report
        .auth_error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let methods = report.auth_method_names();
    match (base, methods.is_empty()) {
        (Some(msg), true) => msg.to_owned(),
        (Some(msg), false) => format!("{msg} (auth methods: {})", methods.join(", ")),
        (None, true) => "authentication required".to_owned(),
        (None, false) => format!(
            "authentication required (auth methods: {})",
            methods.join(", ")
        ),
    }
}

fn resolve_binary(program: &str, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let path = env.get("PATH")?;
    let pathext = env.get("PATHEXT").map(OsStr::new);
    find_on_path(program, OsStr::new(path), pathext)
}

fn redact_for_request(text: &str, request: &CapabilityProbeRequest) -> String {
    let extra_values: Vec<&str> = request.extra_env.values().map(String::as_str).collect();
    let redacted = redact_secrets(text, &extra_values);
    truncate_error_message(&redacted)
}

fn map_runtime_error(err: RuntimeError, request: &CapabilityProbeRequest) -> CapabilityProbeError {
    match err {
        RuntimeError::Timeout(duration) => CapabilityProbeError::Timeout(duration),
        RuntimeError::AcpAuthRequired(msg) => {
            CapabilityProbeError::AuthRequired(redact_for_request(&msg, request))
        }
        RuntimeError::Acp { code, message } => CapabilityProbeError::Runtime(RuntimeError::Acp {
            code,
            message: redact_for_request(&message, request),
        }),
        RuntimeError::InvalidSpec(msg) => CapabilityProbeError::Runtime(RuntimeError::InvalidSpec(
            redact_for_request(&msg, request),
        )),
        other => CapabilityProbeError::Runtime(other),
    }
}

/// RAII guard for a per-probe `0700` scratch directory under `<data_dir>/probe/<uuidv7>`
/// (spec §7.2). Always removes the directory on [`Self::cleanup`] or [`Drop`].
#[derive(Debug)]
struct ProbeScratchDir {
    path: PathBuf,
    cleaned: bool,
}

impl ProbeScratchDir {
    async fn create(data_dir: &Path) -> Result<Self, CapabilityProbeError> {
        let probe_root = data_dir.join("probe");
        let leaf = probe_root.join(uuid::Uuid::now_v7().hyphenated().to_string());
        let create_path = leaf.clone();
        let create_root = probe_root.clone();
        tokio::task::spawn_blocking(move || create_scratch_dir_sync(&create_root, &create_path))
            .await
            .map_err(|err| {
                CapabilityProbeError::io("creating probe scratch dir", std::io::Error::other(err))
            })?
            .map_err(|err| {
                CapabilityProbeError::io(
                    format!("creating probe scratch dir `{}`", leaf.display()),
                    err,
                )
            })?;
        Ok(Self {
            path: leaf,
            cleaned: false,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    async fn cleanup(mut self) {
        self.cleaned = true;
        if let Err(err) = tokio::fs::remove_dir_all(&self.path).await
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(
                path = %self.path.display(),
                error = %err,
                "failed to remove probe scratch dir"
            );
        }
    }
}

impl Drop for ProbeScratchDir {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

fn create_scratch_dir_sync(root: &Path, leaf: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(root)?;
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(leaf)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(leaf, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::parsers::ParsedCatalog;

    fn sample_cache(client_version: Option<&str>, fetched_at: Option<&str>) -> CodexModelsCache {
        CodexModelsCache {
            catalog: ParsedCatalog::default(),
            client_version: client_version.map(str::to_owned),
            fetched_at: fetched_at.map(str::to_owned),
            identity: None,
        }
    }

    #[test]
    fn codex_cache_validation_checks_ttl_and_optional_binary_version() {
        let now = "2026-12-02T20:00:00Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_millisecond();
        let fresh = sample_cache(Some("0.172.0"), Some("2026-12-02T19:30:00Z"));
        let stale = sample_cache(Some("0.172.0"), Some("2026-12-02T18:59:59Z"));
        let future = sample_cache(Some("0.172.0"), Some("2026-12-02T20:05:00Z"));
        let no_ts = sample_cache(Some("0.172.0"), None);

        // Unknown binary version -> skips version check, validates TTL.
        assert!(is_codex_cache_valid(
            &fresh,
            None,
            now,
            CAPABILITY_PROBE_SOFT_TTL_MS
        ));
        assert!(!is_codex_cache_valid(
            &stale,
            None,
            now,
            CAPABILITY_PROBE_SOFT_TTL_MS
        ));
        assert!(!is_codex_cache_valid(
            &future,
            None,
            now,
            CAPABILITY_PROBE_SOFT_TTL_MS
        ));
        assert!(!is_codex_cache_valid(
            &no_ts,
            None,
            now,
            CAPABILITY_PROBE_SOFT_TTL_MS
        ));

        // Known binary version -> must match when both are present.
        assert!(is_codex_cache_valid(
            &fresh,
            Some("0.172.0"),
            now,
            CAPABILITY_PROBE_SOFT_TTL_MS
        ));
        assert!(!is_codex_cache_valid(
            &fresh,
            Some("0.173.0"),
            now,
            CAPABILITY_PROBE_SOFT_TTL_MS
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scratch_dir_has_0700_permissions_and_cleans_up_on_drop_and_cleanup() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let scratch = ProbeScratchDir::create(tmp.path()).await.unwrap();
        let path = scratch.path().to_path_buf();
        assert!(path.starts_with(tmp.path().join("probe")));
        assert!(path.is_dir());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        scratch.cleanup().await;
        assert!(!path.exists());

        // Drop cleanup path (e.g. cancelled future or early error).
        let scratch2 = ProbeScratchDir::create(tmp.path()).await.unwrap();
        let path2 = scratch2.path().to_path_buf();
        assert!(path2.is_dir());
        drop(scratch2);
        assert!(!path2.exists());
    }
}
