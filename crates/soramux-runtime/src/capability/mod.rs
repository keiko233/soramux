//! Dynamic agent capability probing abstraction
//! (docs/architecture/agent-capability-discovery.md, ADR 0009).
//!
//! Defines the object-safe async [`CapabilityProbe`] trait, its owned request type
//! [`CapabilityProbeRequest`], and its structured error type [`CapabilityProbeError`].
//! Concrete probe implementations (such as `HostCapabilityProbe`) and per-provider
//! output parsers live alongside this module.

pub mod host;
pub mod parsers;

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use soramux_core::agent::{ProviderId, ResolvedAcpEntrypoint, builtin_provider_id};
use soramux_core::capability::CapabilityProbeOutcome;
use soramux_core::proto::{AgentProvider, RuntimeKind};
use soramux_core::runtime::{AccountEnvSpec, EMPTY_ENV};

pub use host::{
    ACP_PROBE_TIMEOUT, CLI_PROBE_MAX_OUTPUT_BYTES, CLI_PROBE_TIMEOUT, HostCapabilityProbe,
    antigravity_cli_probe_argv, antigravity_cli_probe_env, is_codex_cache_valid,
};
pub use parsers::{
    ParseError, ParsedCatalog, ParsedEffort, ParsedModel, antigravity, codex, opencode, redact,
};

use crate::RuntimeError;

/// Boxed future returned by the object-safe [`CapabilityProbe::probe`] method.
pub type ProbeFuture<'a> =
    Pin<Box<dyn Future<Output = Result<CapabilityProbeOutcome, CapabilityProbeError>> + Send + 'a>>;

/// Owned inputs for a single capability probe run.
///
/// Designed to be `'static + Send + Sync` so callers (e.g., `CapabilityRegistryActor`) can move
/// requests directly into background probe tasks and test doubles can easily inspect them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityProbeRequest {
    /// Agent provider being probed.
    pub provider: AgentProvider,
    /// Canonical provider id (`"claude_code"`, `"codex"`, `"registry:<id>"`, `"custom:<slug>"`).
    /// Empty defaults to the canonical id of `provider` for built-ins (ADR 0010 §3.6.2).
    pub provider_id: String,
    /// Resolved `ProfileId` UUID (never the literal `"default"`).
    pub profile_id: String,
    /// Isolated per-profile configuration directory (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
    /// `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `agy` isolation dirs, …).
    pub isolated_config_dir: PathBuf,
    /// Explicit per-profile environment overrides (layer 5 of ADR 0010 §3.3.5).
    pub extra_env: BTreeMap<String, String>,
    /// Target runtime kind (`RUNTIME_KIND_HOST`, `RUNTIME_KIND_PODMAN`, …).
    pub runtime_kind: RuntimeKind,
    /// `true` when triggered by `RefreshAgentCapabilities(force = true)` (e.g. passes
    /// `--refresh` to `opencode models` and bypasses soft local-cache TTLs).
    pub force: bool,
    /// Daemon data directory; probes create a fresh `0700` scratch cwd under
    /// `<data_dir>/probe/<uuidv7>` and remove it on teardown (spec §7.2).
    pub data_dir: PathBuf,
    /// Resolved ACP entrypoint to launch for ACP probe steps (ADR 0010 §3.6.2).
    /// `None` skips ACP probe steps (Tier 4 `RUNNER` entrypoints are also never probed).
    pub acp_entrypoint: Option<ResolvedAcpEntrypoint>,
    /// Tier 1 override env used when `acp_entrypoint` is `None` or has no `override_env` (layer 4).
    pub override_env: BTreeMap<String, String>,
    /// Optional Node bin directory prepended to child `PATH` in layer 1 (overridden by
    /// `acp_entrypoint.node_bin_dir` when set).
    pub node_bin_dir: Option<PathBuf>,
    /// Validated `provider_slug` for non-built-in agents (`registry-*` / `custom-*`, §3.4.2).
    pub provider_slug: Option<String>,
    /// Optional custom config-dir env var name for non-built-in agents (overridden by
    /// `acp_entrypoint.config_dir_env` when set, §3.4.2).
    pub config_dir_env: Option<String>,
}

impl CapabilityProbeRequest {
    /// Returns the effective canonical `provider_id`, falling back to [`builtin_provider_id`]
    /// when [`Self::provider_id`] is empty.
    #[must_use]
    pub fn effective_provider_id(&self) -> Option<&str> {
        let trimmed = self.provider_id.trim();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
        builtin_provider_id(self.provider)
    }

    /// Computes the per-agent isolation slug for non-built-in (`registry:*` / `custom:*`) agents,
    /// using [`Self::provider_slug`] when set or deriving it from [`Self::provider_id`].
    #[must_use]
    pub fn effective_provider_slug(&self) -> Option<String> {
        if let Some(slug) = self.provider_slug.as_deref().filter(|s| !s.is_empty()) {
            return Some(slug.to_owned());
        }
        let parsed = ProviderId::parse(self.provider_id.trim()).ok()?;
        match parsed {
            ProviderId::Registry(_) | ProviderId::Custom(_) => Some(parsed.provider_slug()),
            ProviderId::Builtin(_) | ProviderId::Terminal => None,
        }
    }

    /// Borrows this request's 6-layer isolation fields as an [`AccountEnvSpec`] with
    /// `soramux_env: None` (probes never receive `SORAMUX_SESSION_TOKEN`, spec §3.2, ADR 0010
    /// §3.3.5).
    #[must_use]
    pub fn account_env_spec(&self, is_macos: bool) -> AccountEnvSpec<'_> {
        self.account_env_spec_with_slug(self.provider_slug.as_deref(), is_macos)
    }

    /// Like [`Self::account_env_spec`], allowing the caller to supply a derived `provider_slug`
    /// without mutating the request.
    #[must_use]
    pub fn account_env_spec_with_slug<'a>(
        &'a self,
        provider_slug: Option<&'a str>,
        is_macos: bool,
    ) -> AccountEnvSpec<'a> {
        let runner_env = self
            .acp_entrypoint
            .as_ref()
            .map_or(&EMPTY_ENV, |ep| &ep.env);
        let override_env = self
            .acp_entrypoint
            .as_ref()
            .filter(|ep| !ep.override_env.is_empty())
            .map_or(&self.override_env, |ep| &ep.override_env);
        let node_bin_dir = self
            .acp_entrypoint
            .as_ref()
            .and_then(|ep| ep.node_bin_dir.as_deref())
            .or(self.node_bin_dir.as_deref());
        let config_dir_env = self
            .acp_entrypoint
            .as_ref()
            .and_then(|ep| ep.config_dir_env.as_deref())
            .or(self.config_dir_env.as_deref());

        AccountEnvSpec {
            provider: self.provider,
            isolated_config_dir: Some(&self.isolated_config_dir),
            runner_env,
            override_env,
            extra_env: &self.extra_env,
            soramux_env: None,
            node_bin_dir,
            soramux_bin_dir: None,
            provider_slug,
            config_dir_env,
            is_macos,
        }
    }
}

/// Structured errors returned by [`CapabilityProbe::probe`].
#[derive(Debug, thiserror::Error)]
pub enum CapabilityProbeError {
    /// The provider does not support capability probing (e.g., `CUSTOM`, `UNSPECIFIED`, or a
    /// provider whose CLI/ACP isolation has not yet been verified).
    #[error("capability probing is not supported for provider {0:?}")]
    UnsupportedProvider(AgentProvider),

    /// This probe driver does not support the requested runtime kind.
    #[error("capability probing is not supported for runtime {0:?}")]
    UnsupportedRuntime(RuntimeKind),

    /// Neither an ACP entrypoint nor a supported CLI binary was found for this provider.
    #[error("provider {provider:?} is not installed: {detail}")]
    NotInstalled {
        /// Provider whose binary was missing.
        provider: AgentProvider,
        /// Short human-readable diagnostic.
        detail: String,
    },

    /// Probing failed because profile credentials are missing, invalid, or expired.
    ///
    /// Contains an already-redacted message suitable for surfacing in `AgentCapability.error_message`.
    #[error("authentication required: {0}")]
    AuthRequired(String),

    /// A CLI or ACP probe exceeded its bounded deadline.
    #[error("capability probe timed out after {0:?}")]
    Timeout(Duration),

    /// A single-shot CLI catalog command exited with a non-zero status.
    #[error("probe command `{command}` failed (exit {exit_code:?}): {stderr}")]
    CommandFailed {
        /// Command name/summary (never containing secret values).
        command: String,
        /// Process exit code, if exited normally.
        exit_code: Option<i32>,
        /// Sanitized standard error output.
        stderr: String,
    },

    /// Local cache or CLI stdout could not be parsed.
    #[error("failed to parse {source_name} capability output: {message}")]
    ParseError {
        /// Static label for the parser/source (e.g., `"codex models_cache.json"`).
        source_name: &'static str,
        /// Sanitized parse failure detail.
        message: String,
    },

    /// Underlying runtime error (ACP handshake, bounded helper execution, etc.).
    #[error(transparent)]
    Runtime(#[from] RuntimeError),

    /// Filesystem I/O failure (e.g., scratch directory creation/cleanup or local cache read).
    #[error("{context}: {source}")]
    Io {
        /// Short description of the attempted operation.
        context: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}

impl CapabilityProbeError {
    /// Wraps an [`std::io::Error`] with a short description of the attempted probe operation.
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}

/// Asynchronous capability probe interface implemented by runtime probe drivers and test doubles.
///
/// Object-safe (`Send + Sync + Debug`) so callers such as `CapabilityRegistryActor` can hold
/// `Arc<dyn CapabilityProbe>` without generic type parameters.
pub trait CapabilityProbe: Send + Sync + fmt::Debug {
    /// Probes available models, per-model reasoning efforts, and defaults for the provider and
    /// profile described in `request`.
    fn probe(&self, request: CapabilityProbeRequest) -> ProbeFuture<'_>;
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use soramux_core::proto::{CapabilitySource, EffortOption, ModelOption};

    use super::*;

    #[derive(Debug)]
    struct MockCapabilityProbe {
        recorded: Mutex<Vec<CapabilityProbeRequest>>,
        response: CapabilityProbeOutcome,
    }

    impl CapabilityProbe for MockCapabilityProbe {
        fn probe(&self, request: CapabilityProbeRequest) -> ProbeFuture<'_> {
            Box::pin(async move {
                self.recorded.lock().unwrap().push(request);
                Ok(self.response.clone())
            })
        }
    }

    #[tokio::test]
    async fn trait_is_object_safe_behind_arc_dyn() {
        let mock = Arc::new(MockCapabilityProbe {
            recorded: Mutex::new(Vec::new()),
            response: CapabilityProbeOutcome {
                models: vec![ModelOption {
                    id: "gpt-5.3-codex".to_owned(),
                    name: "GPT-5.3 Codex".to_owned(),
                    supported_efforts: vec![EffortOption {
                        id: "high".to_owned(),
                        name: "High".to_owned(),
                        ..Default::default()
                    }],
                    default_effort: "high".to_owned(),
                    ..Default::default()
                }],
                default_model_id: "gpt-5.3-codex".to_owned(),
                source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
                ..Default::default()
            },
        });
        let probe: Arc<dyn CapabilityProbe> = mock.clone();

        let mut extra_env = BTreeMap::new();
        extra_env.insert(
            "OPENAI_BASE_URL".to_owned(),
            "https://proxy.local".to_owned(),
        );
        let request = CapabilityProbeRequest {
            provider: AgentProvider::AGENT_PROVIDER_CODEX,
            provider_id: "codex".to_owned(),
            profile_id: "01950000-0000-7000-8000-000000000001".to_owned(),
            isolated_config_dir: PathBuf::from("/data/profiles/codex-work"),
            extra_env,
            runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
            force: true,
            data_dir: PathBuf::from("/data"),
            acp_entrypoint: None,
            override_env: BTreeMap::new(),
            node_bin_dir: None,
            provider_slug: None,
            config_dir_env: None,
        };

        let env_spec = request.account_env_spec(false);
        assert_eq!(env_spec.provider, AgentProvider::AGENT_PROVIDER_CODEX);
        assert_eq!(
            env_spec.isolated_config_dir,
            Some(PathBuf::from("/data/profiles/codex-work").as_path())
        );
        assert!(env_spec.soramux_env.is_none());

        let outcome = probe.probe(request.clone()).await.unwrap();
        assert_eq!(outcome.default_model_id, "gpt-5.3-codex");
        assert_eq!(
            outcome.source,
            CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE
        );
        assert_eq!(mock.recorded.lock().unwrap().as_slice(), &[request]);
    }

    #[test]
    fn probe_error_wraps_runtime_and_io_errors() {
        let rt_err: CapabilityProbeError = RuntimeError::Timeout(Duration::from_secs(10)).into();
        assert!(rt_err.to_string().contains("timed out"));

        let io_err = CapabilityProbeError::io(
            "creating probe scratch dir",
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        );
        assert!(io_err.to_string().contains("creating probe scratch dir"));
    }
}
