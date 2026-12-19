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

use soramux_core::agent::{AcpTransportFlavor, ProviderId, ResolvedAcpEntrypoint};
use soramux_core::capability::{
    CAPABILITY_PROBE_SOFT_TTL_MS, CachedCapabilityEnvelopeV1, CapabilityMergeContext,
    CapabilityProbeOutcome, merge_capability_outcome, truncate_error_message,
};
use soramux_core::proto::{
    AgentProvider, AgentTransport, CapabilitySource, ResolutionSource, RuntimeKind,
};
use soramux_core::runtime::{
    RuntimeDriver as _, SpawnSpec, antigravity_home_dir, antigravity_isolation_args,
    build_sanitized_env,
};

use crate::RuntimeError;
use crate::acp::{AcpProbeResult, AcpSessionHandle, config_options_to_probe_outcome};
use crate::capability::parsers::{
    antigravity::{self, AntigravityModels},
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

/// Maximum stdout / stderr bytes captured by CLI capability probes (ADR 0011 §2.2: 4 MiB).
///
/// `codex debug models` already emits ~920 KiB because every model embeds its
/// `model_messages.instructions_template`, so the former 1 MiB cap was too close to truncating
/// real catalogs.
pub const CLI_PROBE_MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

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
        let derived_slug = request.effective_provider_slug();
        let spec =
            request.account_env_spec_with_slug(derived_slug.as_deref(), cfg!(target_os = "macos"));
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
            AgentProvider::AGENT_PROVIDER_CUSTOM => {
                if is_probable_custom_provider_id(&request.provider_id) {
                    self.probe_custom(&request, &env).await
                } else {
                    Err(CapabilityProbeError::UnsupportedProvider(request.provider))
                }
            }
            // Spec §3.2: Cursor probing stays disabled until profile isolation, `cursor-agent models`,
            // and `cursor-agent acp` stability are empirically verified.
            AgentProvider::AGENT_PROVIDER_CURSOR | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => {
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

        // Step 3: resolved ACP entrypoint probe-only session (skipped when `None` or `RUNNER`).
        if let Some(ep) = effective_acp_entrypoint(request) {
            return match self
                .run_acp_step(request, env, ep.argv.clone(), ep.flavor)
                .await
            {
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
                detail: "neither `codex` CLI nor a probeable ACP entrypoint is available"
                    .to_owned(),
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

    /// Claude Code chain (spec §3.2, ADR 0010 §3.6.2):
    /// ACP probe via the resolved entrypoint only. When `acp_entrypoint` is `None` (or a Tier 4
    /// `RUNNER`), returns `CAPABILITY_SOURCE_NONE` (not an error). Never invokes `claude --bare`
    /// or undocumented `stream-json`.
    async fn probe_claude(
        &self,
        request: &CapabilityProbeRequest,
        env: &BTreeMap<String, String>,
    ) -> Result<CapabilityProbeOutcome, CapabilityProbeError> {
        let Some(ep) = effective_acp_entrypoint(request) else {
            return Ok(CapabilityProbeOutcome {
                source: CapabilitySource::CAPABILITY_SOURCE_NONE,
                ..Default::default()
            });
        };
        self.run_acp_step(request, env, ep.argv.clone(), ep.flavor)
            .await
    }

    /// Antigravity chain (ADR 0011 §2.1, ADR 0010 §3.6.2):
    /// 1. `agy --output-format json models` with `HOME` pinned to
    ///    `request.isolated_config_dir`, which places `$HOME/.gemini` at the same path
    ///    [`antigravity_isolation_args`] passes to `agy acp` as `--gemini-dir`.
    /// 2. Resolved ACP entrypoint with [`antigravity_isolation_args`] appended when the CLI is
    ///    absent/failed, returned no models, or returned models without efforts; the two
    ///    outcomes are merged field-by-field with the ADR 0009 merge machinery.
    #[expect(
        clippy::too_many_lines,
        reason = "the dual-track CLI/ACP chain reads best as one linear sequence of step checks"
    )]
    async fn probe_antigravity(
        &self,
        request: &CapabilityProbeRequest,
        env: &BTreeMap<String, String>,
    ) -> Result<CapabilityProbeOutcome, CapabilityProbeError> {
        let mut last_error: Option<CapabilityProbeError> = None;
        let mut cli_outcome: Option<CapabilityProbeOutcome> = None;

        // Step 1: `agy --output-format json models` (top-level flag before the subcommand).
        if let Some(agy_bin) = resolve_binary("agy", env) {
            let argv = antigravity_cli_probe_argv(&agy_bin);
            let cli_env = antigravity_cli_probe_env(env, &request.isolated_config_dir);
            match self
                .run_cli_step(request, &cli_env, argv, "agy --output-format json models")
                .await
            {
                Ok(stdout) => match antigravity::parse_models(&stdout) {
                    Ok(AntigravityModels::Catalog(catalog)) if !catalog.models.is_empty() => {
                        let outcome = catalog
                            .into_probe_outcome(CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE);
                        if models_have_efforts(&outcome.models) {
                            return Ok(outcome);
                        }
                        cli_outcome = Some(outcome);
                    }
                    Ok(AntigravityModels::Catalog(_)) => {
                        tracing::debug!(
                            profile_id = %request.profile_id,
                            "agy models returned no models; falling back to agy acp"
                        );
                    }
                    Ok(AntigravityModels::AuthRequired { message }) => {
                        return Ok(CapabilityProbeOutcome {
                            source: CapabilitySource::CAPABILITY_SOURCE_NONE,
                            auth_required: true,
                            error_message: redact_for_request(&message, request),
                            ..Default::default()
                        });
                    }
                    Err(err) => {
                        tracing::debug!(
                            profile_id = %request.profile_id,
                            error = %err,
                            "agy models parse failed; falling back to agy acp"
                        );
                        last_error = Some(CapabilityProbeError::ParseError {
                            source_name: "agy models",
                            message: redact_for_request(&err.to_string(), request),
                        });
                    }
                },
                Err(err) => {
                    tracing::debug!(
                        profile_id = %request.profile_id,
                        error = %err,
                        "agy models failed; falling back to agy acp"
                    );
                    last_error = Some(err);
                }
            }
        }

        // Step 2: resolved ACP entrypoint with Antigravity isolation flags.
        let Some(ep) = effective_acp_entrypoint(request) else {
            if let Some(outcome) = cli_outcome {
                return Ok(outcome);
            }
            if is_runner_entrypoint(request) {
                return Ok(CapabilityProbeOutcome {
                    source: CapabilitySource::CAPABILITY_SOURCE_NONE,
                    ..Default::default()
                });
            }
            return match last_error {
                Some(err) => Err(err),
                None => Err(CapabilityProbeError::NotInstalled {
                    provider: AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
                    detail: "neither the `agy` CLI nor a probeable ACP entrypoint is available"
                        .to_owned(),
                }),
            };
        };
        let mut argv = ep.argv.clone();
        argv.extend(antigravity_isolation_args(&request.isolated_config_dir));

        match self.run_acp_step(request, env, argv, ep.flavor).await {
            Ok(acp_outcome) => {
                if let Some(cli_outcome) = cli_outcome {
                    Ok(merge_antigravity_outcomes(
                        request,
                        &cli_outcome,
                        &acp_outcome,
                    ))
                } else if has_acp_signal(&acp_outcome) {
                    Ok(acp_outcome)
                } else {
                    match last_error {
                        Some(err) => Err(err),
                        None => Ok(acp_outcome),
                    }
                }
            }
            Err(err) => match cli_outcome {
                Some(outcome) => Ok(outcome),
                None => Err(match last_error {
                    Some(cli_err) => cli_err,
                    None => err,
                }),
            },
        }
    }

    /// `OpenCode` chain (spec §3.2, ADR 0010 §3.6.2):
    /// 1. `opencode models` (with `--refresh` when `request.force == true`), skipped when the
    ///    `opencode` CLI is absent from `PATH` (not fatal if an ACP entrypoint is present).
    /// 2. Resolved ACP entrypoint probe-only session.
    async fn probe_opencode(
        &self,
        request: &CapabilityProbeRequest,
        env: &BTreeMap<String, String>,
    ) -> Result<CapabilityProbeOutcome, CapabilityProbeError> {
        let mut last_error: Option<CapabilityProbeError> = None;

        // Step 1: `opencode models [--refresh]` (when the `opencode` CLI is present on PATH).
        if let Some(opencode_bin) = resolve_binary("opencode", env) {
            let mut cli_argv = vec![
                opencode_bin.to_string_lossy().into_owned(),
                "models".to_owned(),
            ];
            let cmd_label = if request.force {
                cli_argv.push("--refresh".to_owned());
                "opencode models --refresh"
            } else {
                "opencode models"
            };

            match self.run_cli_step(request, env, cli_argv, cmd_label).await {
                Ok(stdout) => {
                    let text = String::from_utf8_lossy(&stdout);
                    match opencode::parse_models(&text) {
                        Ok(catalog) => {
                            return Ok(catalog.into_probe_outcome(
                                CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
                            ));
                        }
                        Err(err) => {
                            tracing::debug!(
                                profile_id = %request.profile_id,
                                error = %err,
                                "opencode models parse failed; falling back to ACP entrypoint"
                            );
                            last_error = Some(CapabilityProbeError::ParseError {
                                source_name: "opencode models",
                                message: redact_for_request(&err.to_string(), request),
                            });
                        }
                    }
                }
                Err(err) => {
                    tracing::debug!(
                        profile_id = %request.profile_id,
                        error = %err,
                        "opencode models failed; falling back to ACP entrypoint"
                    );
                    last_error = Some(err);
                }
            }
        }

        // Step 2: resolved ACP entrypoint probe-only session (skipped when `None` or `RUNNER`).
        if let Some(ep) = effective_acp_entrypoint(request) {
            return match self
                .run_acp_step(request, env, ep.argv.clone(), ep.flavor)
                .await
            {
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
                provider: AgentProvider::AGENT_PROVIDER_OPENCODE,
                detail: "neither `opencode` CLI nor a probeable ACP entrypoint is available"
                    .to_owned(),
            }),
        }
    }

    /// Generic ACP-only probe chain for `registry:*` and `custom:*` catalog entries
    /// (ADR 0010 §3.6.2).
    async fn probe_custom(
        &self,
        request: &CapabilityProbeRequest,
        env: &BTreeMap<String, String>,
    ) -> Result<CapabilityProbeOutcome, CapabilityProbeError> {
        let Some(ep) = effective_acp_entrypoint(request) else {
            return Ok(CapabilityProbeOutcome {
                source: CapabilitySource::CAPABILITY_SOURCE_NONE,
                ..Default::default()
            });
        };
        self.run_acp_step(request, env, ep.argv.clone(), ep.flavor)
            .await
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
        flavor: AcpTransportFlavor,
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
            AcpSessionHandle::probe_with_flavor(
                stdin,
                stdout,
                scratch.path().to_path_buf(),
                flavor,
            ),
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

/// Builds the argv for the Antigravity CLI catalog probe.
///
/// `--output-format json` is a **top-level** `agy` flag and must precede the `models`
/// subcommand; `agy models` rejects `--gemini-dir` / `--app-data-dir`, which is why profile
/// isolation for this step is environment-based (see [`antigravity_cli_probe_env`]).
#[must_use]
pub fn antigravity_cli_probe_argv(agy_bin: &Path) -> Vec<String> {
    vec![
        agy_bin.to_string_lossy().into_owned(),
        "--output-format".to_owned(),
        "json".to_owned(),
        "models".to_owned(),
    ]
}

/// Returns the sanitized CLI environment with `HOME` pinned to the profile directory.
///
/// `agy models` reads `$HOME/.gemini` and does not accept the `agy acp` isolation flags, so
/// setting `HOME=<profile.isolated_config_dir>` makes `<HOME>/.gemini` identical to the
/// `--gemini-dir` value produced by [`antigravity_isolation_args`]. Ambient `~/.gemini`
/// credentials are therefore never read, and CLI/ACP probes share one profile layout.
#[must_use]
pub fn antigravity_cli_probe_env(
    env: &BTreeMap<String, String>,
    isolated_config_dir: &Path,
) -> BTreeMap<String, String> {
    let mut env = env.clone();
    env.insert(
        "HOME".to_owned(),
        antigravity_home_dir(isolated_config_dir)
            .to_string_lossy()
            .into_owned(),
    );
    env
}

/// Returns `true` when every CLI-discovered model already advertises reasoning efforts, in which
/// case the (much slower) ACP probe can be skipped entirely.
fn models_have_efforts(models: &[soramux_core::proto::ModelOption]) -> bool {
    models
        .iter()
        .all(|model| !model.supported_efforts.is_empty())
}

/// Merges a CLI model catalog with an ACP probe outcome using ADR 0009 field-level merge rules.
///
/// The merged result keeps the CLI model list as the catalog (`models_source = cli_probe`, so a
/// future CLI probe can still refresh it) and only takes ACP's per-model efforts, default model,
/// and live-switch capability. The ACP outcome is reduced to its efforts-only shape before
/// merging, which is exactly the spec §3.1 "contribute `supported_efforts` for known models"
/// path. The synthetic envelope is scratch-scoped, so no persisted state is touched.
fn merge_antigravity_outcomes(
    _request: &CapabilityProbeRequest,
    cli_outcome: &CapabilityProbeOutcome,
    acp_outcome: &CapabilityProbeOutcome,
) -> CapabilityProbeOutcome {
    let existing = CachedCapabilityEnvelopeV1::new_for_provider_id(
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
        "antigravity",
        "",
        RuntimeKind::RUNTIME_KIND_HOST,
    );
    let merge_ctx = CapabilityMergeContext {
        now_unix_ms: 0,
        binary_fingerprint: String::new(),
        auth_fingerprint: String::new(),
        initial_handshake: true,
        is_scratch: true,
        force_replace: false,
    };
    let cli_envelope = merge_capability_outcome(&existing, cli_outcome, &merge_ctx).envelope;
    let efforts_only = CapabilityProbeOutcome {
        models: Vec::new(),
        default_model_id: acp_outcome.default_model_id.clone(),
        efforts: acp_outcome.efforts.clone(),
        default_reasoning_effort: acp_outcome.default_reasoning_effort.clone(),
        active_model_id: acp_outcome.active_model_id.clone().or_else(|| {
            (!acp_outcome.default_model_id.is_empty()).then(|| acp_outcome.default_model_id.clone())
        }),
        supports_live_model_switch: acp_outcome.supports_live_model_switch,
        source: acp_outcome.source,
        auth_required: false,
        error_message: String::new(),
    };
    let merged = merge_capability_outcome(&cli_envelope, &efforts_only, &merge_ctx).envelope;
    CapabilityProbeOutcome {
        models: merged.models,
        default_model_id: merged.default_model_id,
        efforts: merged.efforts,
        default_reasoning_effort: merged.default_reasoning_effort,
        active_model_id: efforts_only.active_model_id,
        supports_live_model_switch: merged.supports_live_model_switch,
        source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
        auth_required: false,
        error_message: String::new(),
    }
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

fn is_probable_custom_provider_id(provider_id: &str) -> bool {
    matches!(
        ProviderId::parse(provider_id.trim()),
        Ok(ProviderId::Registry(_) | ProviderId::Custom(_))
    )
}

fn is_runner_entrypoint(request: &CapabilityProbeRequest) -> bool {
    request
        .acp_entrypoint
        .as_ref()
        .is_some_and(|ep| ep.source == ResolutionSource::RESOLUTION_SOURCE_RUNNER)
}

fn effective_acp_entrypoint(request: &CapabilityProbeRequest) -> Option<&ResolvedAcpEntrypoint> {
    let ep = request.acp_entrypoint.as_ref()?;
    if ep.source == ResolutionSource::RESOLUTION_SOURCE_RUNNER {
        tracing::debug!(
            provider_id = %request.provider_id,
            profile_id = %request.profile_id,
            "skipping ACP probe for Tier 4 runner entrypoint (ADR 0010 §3.6.3)"
        );
        return None;
    }
    if ep.flavor == AcpTransportFlavor::ClaudeStreamJson {
        tracing::debug!(
            provider_id = %request.provider_id,
            profile_id = %request.profile_id,
            "skipping cold ACP probe for direct Claude stream-json bridge (ADR 0022 §3)"
        );
        return None;
    }
    if ep.argv.first().is_none_or(String::is_empty) {
        return None;
    }
    Some(ep)
}

fn resolve_binary(program: &str, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let path = env.get("PATH")?;
    let pathext = env.get("PATHEXT").map(OsStr::new);
    find_on_path(program, OsStr::new(path), pathext)
}

fn redact_for_request(text: &str, request: &CapabilityProbeRequest) -> String {
    let mut secret_values: Vec<&str> = request
        .extra_env
        .values()
        .chain(request.override_env.values())
        .map(String::as_str)
        .collect();
    if let Some(ep) = &request.acp_entrypoint {
        secret_values.extend(ep.env.values().map(String::as_str));
        secret_values.extend(ep.override_env.values().map(String::as_str));
    }
    let redacted = redact_secrets(text, &secret_values);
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().mode(0o700).create(leaf)?;
    }
    #[cfg(not(unix))]
    std::fs::DirBuilder::new().create(leaf)?;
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

    #[test]
    fn antigravity_cli_probe_uses_top_level_output_flag_and_home_isolation() {
        let argv = antigravity_cli_probe_argv(Path::new("/opt/agy"));
        assert_eq!(
            argv,
            vec![
                "/opt/agy".to_owned(),
                "--output-format".to_owned(),
                "json".to_owned(),
                "models".to_owned(),
            ]
        );

        let mut env = BTreeMap::new();
        env.insert("HOME".to_owned(), "/home/ambient".to_owned());
        env.insert("PATH".to_owned(), "/usr/bin".to_owned());
        let isolated = antigravity_cli_probe_env(&env, Path::new("/data/profiles/agy-1"));
        assert_eq!(
            isolated.get("HOME").map(String::as_str),
            Some("/data/profiles/agy-1")
        );
        assert_eq!(isolated.get("PATH").map(String::as_str), Some("/usr/bin"));
        // `agy models` does not accept `--gemini-dir`; HOME/.gemini must line up with the path
        // `agy acp` receives from `antigravity_isolation_args`.
        let isolation_args = antigravity_isolation_args(Path::new("/data/profiles/agy-1"));
        assert_eq!(
            Path::new(isolated.get("HOME").expect("HOME is set")).join(".gemini"),
            PathBuf::from(&isolation_args[1])
        );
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
