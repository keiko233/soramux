//! `CapabilityRegistryActor`: profile-, runtime-, and `provider_id`-scoped dynamic agent
//! capability cache, background probing, single-flight coalescing, CAS merging, and change-only
//! event publishing (docs/architecture/agent-capability-discovery.md §4–§5, ADR 0009, ADR 0010
//! §3.6).
//!
//! Read operations (`List`, `Get`) never spawn subprocesses; `Refresh` enqueues background probes
//! and returns immediately with `in_flight = true` for queued entries. Completion updates `redb`
//! (`capabilities_cache_v1`) and broadcasts `DaemonEvent.capability_updated` via `EventBusActor`.
//!
//! Detection, host `binary_fingerprint`, and probe `acp_entrypoint` all flow from the shared
//! `AgentCatalog` snapshot and `soramux_runtime::resolver` so sessions and probes never disagree.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::agent::{
    AcpResolution, AgentCatalog, AgentCatalogEntry, DEFAULT_AGENTS, ProviderId,
    builtin_provider_id, default_spec,
};
use soramux_core::capability::{
    CachedCapabilityEnvelopeV1, CapabilityCacheStore, CapabilityMergeContext,
    CapabilityProbeOutcome, CasMergeResult, is_in_backoff, is_stale, is_within_refresh_floor,
    merge_capability_outcome, merge_capability_outcome_cas, normalize_model_short_names,
    source_legacy_str,
};
use soramux_core::proto::{
    AccountProfile, AgentCapability, AgentProvider, AgentTransport, CapabilitySource,
    DetectedAgent, ResolutionSource, RuntimeKind,
};
use soramux_core::storage::AccountStore as _;
use soramux_runtime::capability::{CapabilityProbe, CapabilityProbeError, CapabilityProbeRequest};
use soramux_runtime::host::detect_agents_and_resolutions;
use soramux_runtime::resolver::{
    ResolverEnv, compute_entry_binary_fingerprint, probe_entrypoint_for_resolution,
    resolve_acp_entrypoint,
};
use soramux_storage::StorageError;
use tokio::sync::Semaphore;

use crate::actors::account::{AccountQuotaMsg, CREDENTIAL_ENV_KEYS};
use crate::context::{SharedCtx, call, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Maximum number of concurrent background capability probes (spec §4.2).
pub const MAX_CONCURRENT_CAPABILITY_PROBES: usize = 2;

/// Maximum depth when walking `<isolated_config_dir>/agents/<provider_slug>/` for custom/registry
/// auth artifacts (ADR 0010 §3.6.7a).
const MAX_CUSTOM_AUTH_WALK_DEPTH: usize = 3;
/// Maximum file count inspected when walking a custom/registry agent's config root.
const MAX_CUSTOM_AUTH_FILES: usize = 256;

/// Composite in-memory key for capability envelopes, single-flight probes, and unsupported keys
/// (ADR 0010 §3.6.5): `(profile_id, runtime_kind, provider_id)`.
type CacheKey = (String, RuntimeKind, String);

/// Return bundle of [`CapabilityHostEnv::detect_agents_and_fingerprints`]:
/// `(detected_agents, resolutions_by_provider_id, binary_fingerprints_by_provider_id)`.
pub type DetectionBundle = (
    Vec<DetectedAgent>,
    HashMap<String, AcpResolution>,
    HashMap<String, String>,
);

/// Object-safe adapter over [`CapabilityCacheStore`] (which uses RPITIT) so
/// [`CapabilityRegistryActor`] stays non-generic while remaining testable with any store.
pub trait DynCapabilityCacheStore: Send + Sync + fmt::Debug {
    /// Lists all persisted capability envelopes.
    fn list_all(
        &self,
    ) -> Pin<
        Box<dyn Future<Output = Result<Vec<CachedCapabilityEnvelopeV1>, StorageError>> + Send + '_>,
    >;

    /// Persists a single capability envelope.
    fn put<'a>(
        &'a self,
        entry: &'a CachedCapabilityEnvelopeV1,
    ) -> Pin<Box<dyn Future<Output = Result<(), StorageError>> + Send + 'a>>;
}

impl<T> DynCapabilityCacheStore for T
where
    T: CapabilityCacheStore<Error = StorageError> + fmt::Debug + Send + Sync + 'static,
{
    fn list_all(
        &self,
    ) -> Pin<
        Box<dyn Future<Output = Result<Vec<CachedCapabilityEnvelopeV1>, StorageError>> + Send + '_>,
    > {
        Box::pin(self.list_capability_cache())
    }

    fn put<'a>(
        &'a self,
        entry: &'a CachedCapabilityEnvelopeV1,
    ) -> Pin<Box<dyn Future<Output = Result<(), StorageError>> + Send + 'a>> {
        Box::pin(self.put_capability_cache(entry))
    }
}

/// Injectable host environment for wall-clock time, catalog-driven detection, and fingerprinting
/// (ADR 0010 §3.6.4, §3.6.7a).
///
/// Production uses [`SystemCapabilityHostEnv`]; unit tests inject a deterministic fake clock,
/// resolutions, and fingerprints without sleeping or mutating `PATH`.
pub trait CapabilityHostEnv: Send + Sync + fmt::Debug {
    /// Current Unix timestamp in milliseconds.
    fn now_ms(&self) -> i64;

    /// Detects every entry in `catalog` (stat-only, zero subprocesses) and computes their
    /// resolutions and host binary fingerprints keyed by `provider_id`.
    fn detect_agents_and_fingerprints(&self, catalog: &AgentCatalog) -> DetectionBundle;

    /// Computes the current host binary fingerprint for `provider_id` against `catalog`.
    fn binary_fingerprint(&self, catalog: &AgentCatalog, provider_id: &str) -> String;

    /// Computes the profile auth fingerprint for `(profile, provider_id)`.
    fn auth_fingerprint(&self, profile: &AccountProfile, provider_id: &str) -> String;
}

/// Production [`CapabilityHostEnv`] backed by `jiff`, `soramux_runtime::resolver`, and filesystem
/// `stat`.
#[derive(Debug)]
pub struct SystemCapabilityHostEnv {
    data_dir: PathBuf,
}

impl SystemCapabilityHostEnv {
    /// Creates a new system host environment anchored at `data_dir`.
    #[must_use]
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    fn resolver_env(&self, catalog: &AgentCatalog) -> ResolverEnv {
        ResolverEnv::from_system(self.data_dir.clone())
            .with_verified_tier2(catalog.verified_tier2_binaries.clone())
    }
}

impl CapabilityHostEnv for SystemCapabilityHostEnv {
    fn now_ms(&self) -> i64 {
        now_ms()
    }

    fn detect_agents_and_fingerprints(&self, catalog: &AgentCatalog) -> DetectionBundle {
        let env = self.resolver_env(catalog);
        let pairs = detect_agents_and_resolutions(catalog, RuntimeKind::RUNTIME_KIND_HOST, &env);
        let mut detected = Vec::with_capacity(pairs.len());
        let mut resolutions = HashMap::with_capacity(pairs.len());
        let mut fingerprints = HashMap::with_capacity(pairs.len());

        for (agent, resolution) in pairs {
            let pid = agent.provider_id.clone();
            let fp = catalog.get(&pid).map_or_else(String::new, |entry| {
                compute_entry_binary_fingerprint(entry, &resolution, &catalog.acp, &env)
            });
            resolutions.insert(pid.clone(), resolution);
            fingerprints.insert(pid, fp);
            detected.push(agent);
        }

        (detected, resolutions, fingerprints)
    }

    fn binary_fingerprint(&self, catalog: &AgentCatalog, provider_id: &str) -> String {
        let Some(entry) = catalog.get(provider_id) else {
            return String::new();
        };
        let env = self.resolver_env(catalog);
        let resolution =
            resolve_acp_entrypoint(entry, &catalog.acp, RuntimeKind::RUNTIME_KIND_HOST, &env);
        compute_entry_binary_fingerprint(entry, &resolution, &catalog.acp, &env)
    }

    fn auth_fingerprint(&self, profile: &AccountProfile, provider_id: &str) -> String {
        compute_auth_fingerprint(profile, provider_id)
    }
}

/// Known authentication artifact relative paths inside `profile.isolated_config_dir`.
///
/// Deliberately omits non-auth `config.toml` so `create_profile`'s initial Codex `config.toml`
/// does not falsely look authenticated (spec §4.2).
fn auth_artifact_paths(provider: AgentProvider) -> &'static [&'static str] {
    match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => &[".credentials.json", ".claude.json"],
        AgentProvider::AGENT_PROVIDER_CODEX => &["auth.json"],
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => &[
            ".gemini/oauth_creds.json",
            ".gemini/google_accounts.json",
            "antigravity-cli/auth.json",
            "antigravity-cli/credentials.json",
        ],
        AgentProvider::AGENT_PROVIDER_OPENCODE => &[
            "auth.json",
            "opencode/auth.json",
            "opencode/antigravity-accounts.json",
        ],
        AgentProvider::AGENT_PROVIDER_CURSOR => &["auth.json", ".cursor/auth.json"],
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => {
            &[".credentials.json", "auth.json"]
        }
    }
}

/// Walks `<isolated_config_dir>/agents/<provider_slug>/` (including its `data/` and `home/`
/// subtrees, skipping transient `cache/` and `state/` subtrees) so any auth artifact created by
/// a `registry:*` or `custom:*` agent invalidates `auth_fingerprint` (ADR 0010 §3.6.7a).
fn collect_custom_agent_auth_artifacts(agent_root: &Path, prefix: &str, parts: &mut Vec<String>) {
    if !agent_root.is_dir() {
        return;
    }
    let mut stack: Vec<(PathBuf, usize)> = vec![(agent_root.to_path_buf(), 0)];
    let mut seen = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_CUSTOM_AUTH_WALK_DEPTH || seen >= MAX_CUSTOM_AUTH_FILES {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if seen >= MAX_CUSTOM_AUTH_FILES {
                break;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                // At depth 0, skip transient `cache` and `state` XDG dirs; inspect `data`,
                // `home`, and any config subdirectories.
                if depth == 0
                    && entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| matches!(name, "cache" | "state"))
                {
                    continue;
                }
                stack.push((path, depth + 1));
            } else if meta.is_file() {
                seen += 1;
                let rel = path
                    .strip_prefix(agent_root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let mtime_ns = meta
                    .modified()
                    .ok()
                    .and_then(|t| jiff::Timestamp::try_from(t).ok())
                    .map_or(0, jiff::Timestamp::as_nanosecond);
                parts.push(format!("{prefix}/{rel}:{}:{mtime_ns}", meta.len()));
            }
        }
    }
}

/// Computes a deterministic auth fingerprint from known auth files, per-agent isolated config
/// roots (`<isolated_config_dir>/agents/<provider_slug>/` for non-built-ins), and `extra_env`
/// without ever exposing raw secret values (ADR 0009 §4.2, ADR 0010 §3.6.7a).
#[must_use]
pub fn compute_auth_fingerprint(profile: &AccountProfile, provider_id: &str) -> String {
    let provider = profile
        .provider
        .as_known()
        .unwrap_or(AgentProvider::AGENT_PROVIDER_UNSPECIFIED);
    let dir = Path::new(&profile.isolated_config_dir);
    let mut parts = Vec::new();

    for rel in auth_artifact_paths(provider) {
        let Ok(meta) = std::fs::metadata(dir.join(rel)) else {
            continue;
        };
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| jiff::Timestamp::try_from(t).ok())
            .map_or(0, jiff::Timestamp::as_nanosecond);
        parts.push(format!("{rel}:{}:{mtime_ns}", meta.len()));
    }

    if let Ok(parsed) = ProviderId::parse(provider_id.trim())
        && (parsed.is_registry() || parsed.is_custom())
    {
        let slug = parsed.provider_slug();
        let agent_root = dir.join("agents").join(&slug);
        collect_custom_agent_auth_artifacts(&agent_root, &format!("agents/{slug}"), &mut parts);
    }

    parts.sort();

    // Hash all non-empty extra_env entries (sorted) so API key rotation or custom base-URL
    // changes invalidate the fingerprint without ever storing secret values.
    let mut sorted_env: BTreeMap<&str, &str> = BTreeMap::new();
    let mut cred_keys: Vec<&str> = Vec::new();
    for (k, v) in &profile.extra_env {
        if v.trim().is_empty() {
            continue;
        }
        sorted_env.insert(k.as_str(), v.as_str());
        if CREDENTIAL_ENV_KEYS
            .iter()
            .any(|candidate| k.eq_ignore_ascii_case(candidate))
        {
            cred_keys.push(k.as_str());
        }
    }
    cred_keys.sort_unstable();
    if !sorted_env.is_empty() {
        let hash = fnv1a_env_map(&sorted_env);
        parts.push(format!(
            "env_keys={};env_hash={hash:016x}",
            cred_keys.join(",")
        ));
    }

    parts.join("|")
}

fn fnv1a_env_map(entries: &BTreeMap<&str, &str>) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    let mut update = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(PRIME);
        }
    };
    for (k, v) in entries {
        update(k.as_bytes());
        update(&[0]);
        update(v.as_bytes());
        update(&[0xff]);
    }
    hash
}

/// Messages accepted by [`CapabilityRegistryActor`].
#[derive(Debug)]
pub enum CapabilityRegistryMsg {
    /// Lists capabilities for every catalog entry (built-ins + each `registry:*` / `custom:*`
    /// entry) using existing default profiles. Never spawns subprocesses synchronously.
    List {
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<AgentCapability>>>,
    },
    /// Returns cached capabilities filtered by optional `provider_id` (takes precedence over
    /// `provider`), `provider`, and/or `profile_id` (empty `profile_id` resolves the existing
    /// `"default"` profile without creating one).
    Get {
        /// Optional provider filter (`None` or `UNSPECIFIED` = all providers).
        provider: Option<AgentProvider>,
        /// Optional canonical `provider_id` filter (takes precedence over `provider`).
        provider_id: Option<String>,
        /// Optional profile UUID (`None` or empty = existing default profile).
        profile_id: Option<String>,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<AgentCapability>>>,
    },
    /// Enqueues background capability probes for matching installed providers/profiles and
    /// immediately returns current entries with `in_flight = true` for queued ones.
    Refresh {
        /// Optional provider filter (`None` or `UNSPECIFIED` = all installed providers).
        provider: Option<AgentProvider>,
        /// Optional canonical `provider_id` filter (takes precedence over `provider`).
        provider_id: Option<String>,
        /// Optional profile UUID (`None` or empty = existing default profile).
        profile_id: Option<String>,
        /// Bypass soft TTL (subject to the 15 s floor and failure backoff unless fingerprints
        /// changed).
        force: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<AgentCapability>>>,
    },
    /// Records live capabilities observed on a running ACP `SessionActor` (ADR 0009 §3.1,
    /// ADR 0010 §3.6.6).
    RecordLiveCapabilities {
        /// Resolved profile UUID.
        profile_id: String,
        /// Session provider (`AGENT_PROVIDER_CUSTOM` for `registry:*` / `custom:*`).
        provider: AgentProvider,
        /// Canonical `provider_id` (`"claude_code"`, `"registry:<id>"`, `"custom:<slug>"`).
        provider_id: String,
        /// Session runtime kind (`HOST`, `PODMAN`, `DOCKER`, `WSL`, …).
        runtime_kind: RuntimeKind,
        /// `true` when the session runs in an isolated scratch cwd rather than a registered
        /// project directory.
        is_scratch: bool,
        /// `true` only for the initial `session/new` response before soramux applies any
        /// `SetSessionModel` or `apply_initial_model_effort` override.
        initial_handshake: bool,
        /// Live ACP observation extracted from `configOptions`.
        outcome: CapabilityProbeOutcome,
    },
    /// Notification from the `AgentCatalog` `watch::Receiver` listener that a new catalog
    /// snapshot was published (ADR 0010 §3.2, §4.2).
    CatalogChanged {
        /// Monotonic `AgentCatalog.catalog_generation`.
        generation: u64,
    },
    /// Synchronizes detection and fingerprints against the latest `ctx.catalog()` before
    /// replying (used by management RPCs such as `ReloadAgentConfig` / `UpsertCustomAgent`).
    SyncCatalog {
        /// Reply port.
        reply: RpcReplyPort<()>,
    },
    /// Internal: runs bounded startup warm-up over existing profiles without blocking `pre_start`.
    RunStartupWarmup,
    /// Internal: applies the result of a completed background probe with generation CAS.
    ProbeCompleted {
        /// Resolved profile UUID.
        profile_id: String,
        /// Probed provider.
        provider: AgentProvider,
        /// Canonical `provider_id`.
        provider_id: String,
        /// Probed runtime kind.
        runtime_kind: RuntimeKind,
        /// Generation captured before the probe started.
        expected_generation: u64,
        /// Host binary fingerprint captured before the probe started.
        binary_fingerprint: String,
        /// Profile auth fingerprint captured before the probe started.
        auth_fingerprint: String,
        /// Whether this probe may replace an existing higher-ranked catalog (`force` or
        /// fingerprint invalidation).
        force_replace: bool,
        /// Probe outcome or structured error.
        result: Result<CapabilityProbeOutcome, CapabilityProbeError>,
    },
}

/// Arguments passed when spawning [`CapabilityRegistryActor`].
#[derive(Debug)]
pub struct CapabilityRegistryArgs {
    /// Shared daemon context.
    pub ctx: SharedCtx,
    /// Capability cache store (typically `Arc::new(ctx.hot.clone())`).
    pub cache: Arc<dyn DynCapabilityCacheStore>,
    /// Injectable capability probe implementation.
    pub probe: Arc<dyn CapabilityProbe>,
    /// Injectable clock, catalog detector, and fingerprinter.
    pub env: Arc<dyn CapabilityHostEnv>,
    /// Whether `pre_start` should schedule automatic startup warm-up over existing profiles.
    pub warmup_on_start: bool,
}

impl CapabilityRegistryArgs {
    /// Builds production arguments backed by `ctx.hot` and [`SystemCapabilityHostEnv`].
    #[must_use]
    pub fn production(ctx: SharedCtx, probe: Arc<dyn CapabilityProbe>) -> Self {
        let cache: Arc<dyn DynCapabilityCacheStore> = Arc::new(ctx.hot.clone());
        let env: Arc<dyn CapabilityHostEnv> =
            Arc::new(SystemCapabilityHostEnv::new(ctx.data_dir.clone()));
        Self {
            ctx,
            cache,
            probe,
            env,
            warmup_on_start: true,
        }
    }
}

/// The capability registry actor.
#[derive(Debug, Default)]
pub struct CapabilityRegistryActor;

/// Mutable state owned exclusively by [`CapabilityRegistryActor`].
pub struct CapabilityRegistryState {
    ctx: SharedCtx,
    cache: Arc<dyn DynCapabilityCacheStore>,
    probe: Arc<dyn CapabilityProbe>,
    env: Arc<dyn CapabilityHostEnv>,
    entries: HashMap<CacheKey, CachedCapabilityEnvelopeV1>,
    detected_agents: Vec<DetectedAgent>,
    resolutions: HashMap<String, AcpResolution>,
    binary_fingerprints: HashMap<String, String>,
    /// Active single-flight probes keyed by `(profile_id, runtime_kind, provider_id)`.
    /// Value is `true` once any client has observed `in_flight = true` for this probe.
    in_flight: HashMap<CacheKey, bool>,
    /// Keys whose probe returned `UnsupportedProvider` / `UnsupportedRuntime` / `NotInstalled`;
    /// suppresses repeated automatic probes until fingerprints change or a forced refresh runs.
    unsupported_keys: HashSet<CacheKey>,
    probe_semaphore: Arc<Semaphore>,
}

impl fmt::Debug for CapabilityRegistryState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapabilityRegistryState")
            .field("entries", &self.entries.len())
            .field("in_flight", &self.in_flight.len())
            .finish_non_exhaustive()
    }
}

fn normalize_provider(provider: Option<AgentProvider>) -> Option<AgentProvider> {
    provider.filter(|p| *p != AgentProvider::AGENT_PROVIDER_UNSPECIFIED)
}

fn normalize_non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

/// Returns `true` for providers that have a local-cache or CLI catalog probe step independent of
/// an ACP entrypoint (`codex` and `opencode`; ADR 0010 §3.6.3).
fn provider_has_cli_or_cache_step(provider_id: &str) -> bool {
    matches!(provider_id, "codex" | "opencode")
}

/// Returns all catalog entries in deterministic display order: built-ins in `DEFAULT_AGENTS`
/// order, followed by `registry:*` and `custom:*` entries sorted by `provider_id`.
fn ordered_catalog_entries(catalog: &AgentCatalog) -> Vec<&AgentCatalogEntry> {
    let mut out = Vec::with_capacity(catalog.entries.len());
    for spec in DEFAULT_AGENTS {
        if let Some(pid) = builtin_provider_id(spec.provider)
            && let Some(entry) = catalog.entries.get(pid)
        {
            out.push(entry);
        }
    }
    for entry in catalog.entries.values() {
        if entry.provider == AgentProvider::AGENT_PROVIDER_CUSTOM {
            out.push(entry);
        }
    }
    out
}

#[allow(
    clippy::too_many_arguments,
    reason = "projection combines catalog entry, detection metadata, cached envelope, and in_flight flag"
)]
fn project_capability(
    provider: AgentProvider,
    provider_id: &str,
    entry: Option<&AgentCatalogEntry>,
    detected: Option<&DetectedAgent>,
    profile_id: Option<&str>,
    envelope: Option<&CachedCapabilityEnvelopeV1>,
    in_flight: bool,
) -> AgentCapability {
    let display_name = detected
        .map(|d| d.display_name.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            entry
                .map(|e| e.display_name.as_str())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| default_spec(provider).map(|s| s.display_name))
        .unwrap_or(provider_id)
        .to_owned();
    let acp_available = detected.is_some_and(|d| d.acp_available);
    let pty_available = detected.is_some_and(|d| d.pty_available);
    let acp_command = detected.map_or_else(String::new, |d| d.acp_command.clone());
    let version = detected.map_or_else(String::new, |d| d.version.clone());
    let resolution_source = detected.map_or_else(
        || ResolutionSource::RESOLUTION_SOURCE_UNAVAILABLE.into(),
        |d| d.resolution_source,
    );
    let cli_installed = detected.is_some_and(|d| d.cli_installed);
    let runner_available = detected.is_some_and(|d| d.runner_available);
    let install_hint = detected.map_or_else(String::new, |d| d.install_hint.clone());
    let registry_version = detected.map_or_else(String::new, |d| d.registry_version.clone());
    let default_transport = detected.map_or_else(
        || AgentTransport::AGENT_TRANSPORT_UNSPECIFIED.into(),
        |d| d.default_transport,
    );

    if let Some(env) = envelope {
        let mut models = env.models.clone();
        normalize_model_short_names(&mut models);
        let source_kind = env.effective_source();
        let supports_live_model_switch = if source_kind == CapabilitySource::CAPABILITY_SOURCE_NONE
        {
            acp_available
        } else {
            acp_available && env.supports_live_model_switch
        };
        AgentCapability {
            provider: provider.into(),
            display_name,
            acp_available,
            pty_available,
            acp_command,
            version,
            models,
            default_model_id: env.default_model_id.clone(),
            efforts: env.efforts.clone(),
            default_reasoning_effort: env.default_reasoning_effort.clone(),
            supports_live_model_switch,
            source: source_legacy_str(source_kind).to_owned(),
            profile_id: env.profile_id.clone(),
            fetched_unix_ms: env.fetched_unix_ms,
            auth_required: env.auth_required,
            error_message: env.error_message.clone(),
            source_kind: source_kind.into(),
            in_flight,
            provider_id: provider_id.to_owned(),
            resolution_source,
            cli_installed,
            runner_available,
            install_hint,
            registry_version,
            default_transport,
            ..Default::default()
        }
    } else {
        AgentCapability {
            provider: provider.into(),
            display_name,
            acp_available,
            pty_available,
            acp_command,
            version,
            supports_live_model_switch: acp_available,
            source: source_legacy_str(CapabilitySource::CAPABILITY_SOURCE_NONE).to_owned(),
            profile_id: profile_id.unwrap_or_default().to_owned(),
            source_kind: CapabilitySource::CAPABILITY_SOURCE_NONE.into(),
            in_flight,
            provider_id: provider_id.to_owned(),
            resolution_source,
            cli_installed,
            runner_available,
            install_hint,
            registry_version,
            default_transport,
            ..Default::default()
        }
    }
}

fn fingerprints_changed(
    envelope: &CachedCapabilityEnvelopeV1,
    current_binary_fp: &str,
    current_auth_fp: &str,
) -> bool {
    let bin_changed = envelope.runtime_kind == RuntimeKind::RUNTIME_KIND_HOST
        && envelope.binary_fingerprint != current_binary_fp;
    let auth_changed = envelope.auth_fingerprint != current_auth_fp;
    bin_changed || auth_changed
}

impl CapabilityRegistryState {
    fn detected_for(&self, provider_id: &str) -> Option<&DetectedAgent> {
        self.detected_agents
            .iter()
            .find(|d| d.provider_id == provider_id)
    }

    fn is_installed(&self, provider_id: &str) -> bool {
        self.detected_for(provider_id)
            .is_some_and(|d| d.acp_available || d.pty_available)
    }

    async fn refresh_detection(&mut self) {
        let env = Arc::clone(&self.env);
        let catalog = self.ctx.catalog();
        match tokio::task::spawn_blocking(move || env.detect_agents_and_fingerprints(&catalog))
            .await
        {
            Ok((detected, resolutions, fingerprints)) => {
                self.detected_agents = detected;
                self.resolutions = resolutions;
                self.binary_fingerprints = fingerprints;
            }
            Err(error) => {
                tracing::warn!(%error, "capability agent detection task failed");
            }
        }
    }

    async fn current_fingerprints(
        &mut self,
        profile: &AccountProfile,
        provider_id: &str,
    ) -> (String, String) {
        let env = Arc::clone(&self.env);
        let catalog = self.ctx.catalog();
        let profile_clone = profile.clone();
        let pid = provider_id.to_owned();
        match tokio::task::spawn_blocking(move || {
            (
                env.binary_fingerprint(&catalog, &pid),
                env.auth_fingerprint(&profile_clone, &pid),
            )
        })
        .await
        {
            Ok((bin_fp, auth_fp)) => {
                self.binary_fingerprints
                    .insert(provider_id.to_owned(), bin_fp.clone());
                (bin_fp, auth_fp)
            }
            Err(error) => {
                tracing::warn!(%error, %provider_id, "fingerprint task failed");
                (
                    self.binary_fingerprints
                        .get(provider_id)
                        .cloned()
                        .unwrap_or_default(),
                    String::new(),
                )
            }
        }
    }

    async fn find_default_profile(
        &self,
        provider: AgentProvider,
    ) -> DaemonResult<Option<AccountProfile>> {
        let accounts = self.ctx.accounts()?;
        call(
            &accounts,
            |r| AccountQuotaMsg::FindDefaultProfile { provider, reply: r },
            None,
        )
        .await
    }

    async fn resolve_targets(
        &self,
        provider: Option<AgentProvider>,
        provider_id: Option<String>,
        profile_id: Option<String>,
    ) -> DaemonResult<Vec<(AgentProvider, String, Option<AccountProfile>)>> {
        let catalog = self.ctx.catalog();
        let provider = normalize_provider(provider);
        let provider_id = normalize_non_empty(provider_id);
        let profile_id = normalize_non_empty(profile_id);

        // `provider_id` takes precedence over `provider` (ADR 0010 §3.6.8).
        if let Some(raw_pid) = provider_id {
            let parsed = ProviderId::parse(&raw_pid)?;
            if parsed.is_terminal() {
                return Err(DaemonError::invalid(
                    "terminal provider does not expose agent capabilities",
                ));
            }
            let canonical = parsed.as_canonical();
            let entry = catalog.get(&canonical).ok_or_else(|| {
                DaemonError::not_found(format!(
                    "agent `{canonical}` is not registered in the agent catalog"
                ))
            })?;
            let target_provider = entry.provider;
            let opt_profile = if let Some(pid) = profile_id {
                let profile =
                    self.ctx.sqlite.get_profile(&pid).await?.ok_or_else(|| {
                        DaemonError::not_found(format!("profile `{pid}` not found"))
                    })?;
                let prof_provider = profile
                    .provider
                    .as_known()
                    .unwrap_or(AgentProvider::AGENT_PROVIDER_UNSPECIFIED);
                if prof_provider != target_provider {
                    return Err(DaemonError::invalid(format!(
                        "profile `{pid}` belongs to provider {prof_provider:?}, not {target_provider:?}"
                    )));
                }
                Some(profile)
            } else {
                self.find_default_profile(target_provider).await?
            };
            return Ok(vec![(target_provider, canonical, opt_profile)]);
        }

        if let Some(pid) = profile_id {
            let profile = self
                .ctx
                .sqlite
                .get_profile(&pid)
                .await?
                .ok_or_else(|| DaemonError::not_found(format!("profile `{pid}` not found")))?;
            let prof_provider = profile
                .provider
                .as_known()
                .unwrap_or(AgentProvider::AGENT_PROVIDER_UNSPECIFIED);
            if let Some(req_provider) = provider
                && prof_provider != req_provider
            {
                return Err(DaemonError::invalid(format!(
                    "profile `{pid}` belongs to provider {prof_provider:?}, not {req_provider:?}"
                )));
            }
            if prof_provider == AgentProvider::AGENT_PROVIDER_CUSTOM {
                // Fan out over all `registry:*` and `custom:*` catalog entries (ADR 0010 §3.6.7).
                let targets = ordered_catalog_entries(&catalog)
                    .into_iter()
                    .filter(|e| e.provider == AgentProvider::AGENT_PROVIDER_CUSTOM)
                    .map(|e| (e.provider, e.provider_id.clone(), Some(profile.clone())))
                    .collect();
                return Ok(targets);
            }
            let pid_str = builtin_provider_id(prof_provider)
                .unwrap_or_default()
                .to_owned();
            return Ok(vec![(prof_provider, pid_str, Some(profile))]);
        }

        if let Some(req_provider) = provider {
            let profile = self.find_default_profile(req_provider).await?;
            if req_provider == AgentProvider::AGENT_PROVIDER_CUSTOM {
                let targets = ordered_catalog_entries(&catalog)
                    .into_iter()
                    .filter(|e| e.provider == AgentProvider::AGENT_PROVIDER_CUSTOM)
                    .map(|e| (e.provider, e.provider_id.clone(), profile.clone()))
                    .collect();
                return Ok(targets);
            }
            let pid_str = builtin_provider_id(req_provider)
                .unwrap_or_default()
                .to_owned();
            return Ok(vec![(req_provider, pid_str, profile)]);
        }

        // Unfiltered: one row per catalog entry (no synthetic `custom_capability`, ADR 0010 §3.6.8).
        let entries = ordered_catalog_entries(&catalog);
        let mut default_profiles: HashMap<AgentProvider, Option<AccountProfile>> = HashMap::new();
        let mut targets = Vec::with_capacity(entries.len());
        for entry in entries {
            let profile = if let Some(cached) = default_profiles.get(&entry.provider) {
                cached.clone()
            } else {
                let fetched = self.find_default_profile(entry.provider).await?;
                default_profiles.insert(entry.provider, fetched.clone());
                fetched
            };
            targets.push((entry.provider, entry.provider_id.clone(), profile));
        }
        Ok(targets)
    }

    /// Evaluates whether a probe should be spawned for `(profile, HOST, provider_id)` and enqueues
    /// it without waiting. Returns whether the key is currently in flight after the check.
    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "probe scheduling inputs and single-flight/runner/cache decision checks are explicit and kept together"
    )]
    fn maybe_enqueue_probe(
        &mut self,
        myself: &ActorRef<CapabilityRegistryMsg>,
        profile: &AccountProfile,
        provider: AgentProvider,
        provider_id: &str,
        cur_bin_fp: String,
        cur_auth_fp: String,
        force: bool,
        observed_by_client: bool,
        allow_auto_probe_on_miss: bool,
    ) -> bool {
        if provider == AgentProvider::AGENT_PROVIDER_UNSPECIFIED
            || provider_id.is_empty()
            || !self.is_installed(provider_id)
            || self.ctx.shutdown.is_cancelled()
        {
            return false;
        }

        let catalog = self.ctx.catalog();
        let Some(entry) = catalog.get(provider_id) else {
            return false;
        };
        if entry.transport == AgentTransport::AGENT_TRANSPORT_TERMINAL {
            return false;
        }

        // Tier 4 `RUNNER` entrypoints are never probed (background, warm-up, or forced).
        // Do not enqueue no-op probes for ACP-only providers when resolved via RUNNER (ADR 0010 §3.6.3).
        let resolution = self.resolutions.get(provider_id);
        let is_runner = matches!(
            resolution,
            Some(AcpResolution::Resolved(ep))
                if ep.source == ResolutionSource::RESOLUTION_SOURCE_RUNNER
        );
        let acp_entrypoint = resolution.and_then(probe_entrypoint_for_resolution);
        let cli_installed = self
            .detected_for(provider_id)
            .is_some_and(|d| d.cli_installed);
        if is_runner && (!provider_has_cli_or_cache_step(provider_id) || !cli_installed) {
            return false;
        }
        // Custom/registry entries have no CLI step: require a probeable ACP entrypoint.
        if provider == AgentProvider::AGENT_PROVIDER_CUSTOM && acp_entrypoint.is_none() {
            return false;
        }

        let key = (
            profile.profile_id.clone(),
            RuntimeKind::RUNTIME_KIND_HOST,
            provider_id.to_owned(),
        );
        if let Some(observed) = self.in_flight.get_mut(&key) {
            if observed_by_client {
                *observed = true;
            }
            return true;
        }

        let now = self.env.now_ms();
        let existing = self.entries.get(&key);
        let fp_changed =
            existing.is_some_and(|e| fingerprints_changed(e, &cur_bin_fp, &cur_auth_fp));

        if fp_changed || force {
            self.unsupported_keys.remove(&key);
        }

        let should_probe = if force {
            fp_changed
                || existing
                    .is_none_or(|e| !is_within_refresh_floor(e, now) && !is_in_backoff(e, now))
        } else if self.unsupported_keys.contains(&key) {
            false
        } else {
            match existing {
                None => allow_auto_probe_on_miss,
                Some(env) => {
                    is_stale(env, now, &cur_bin_fp, &cur_auth_fp)
                        && (fp_changed || !is_in_backoff(env, now))
                }
            }
        };

        if !should_probe {
            return false;
        }

        let expected_generation = existing.map_or(0, |e| e.generation);
        let force_replace = force || fp_changed;
        self.in_flight.insert(key, observed_by_client);

        let provider_slug = ProviderId::parse(provider_id)
            .ok()
            .filter(|p| p.is_registry() || p.is_custom())
            .map(|p| p.provider_slug());

        let request = CapabilityProbeRequest {
            provider,
            provider_id: provider_id.to_owned(),
            profile_id: profile.profile_id.clone(),
            isolated_config_dir: PathBuf::from(&profile.isolated_config_dir),
            extra_env: profile
                .extra_env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
            force,
            data_dir: self.ctx.data_dir.clone(),
            acp_entrypoint,
            override_env: entry.override_env.clone(),
            node_bin_dir: catalog.acp.node_bin_dir.clone(),
            provider_slug,
            config_dir_env: entry.config_dir_env.clone(),
        };
        let probe = Arc::clone(&self.probe);
        let semaphore = Arc::clone(&self.probe_semaphore);
        let shutdown = self.ctx.shutdown.clone();
        let actor = myself.clone();
        let profile_id = profile.profile_id.clone();
        let provider_id_owned = provider_id.to_owned();

        tokio::spawn(async move {
            let permit = tokio::select! {
                () = shutdown.cancelled() => return,
                acquired = semaphore.acquire_owned() => match acquired {
                    Ok(permit) => permit,
                    Err(_) => return,
                },
            };
            let result = tokio::select! {
                () = shutdown.cancelled() => return,
                res = probe.probe(request) => res,
            };
            drop(permit);
            let _ = actor.send_message(CapabilityRegistryMsg::ProbeCompleted {
                profile_id,
                provider,
                provider_id: provider_id_owned,
                runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
                expected_generation,
                binary_fingerprint: cur_bin_fp,
                auth_fingerprint: cur_auth_fp,
                force_replace,
                result,
            });
        });

        true
    }

    async fn read_capabilities(
        &mut self,
        myself: &ActorRef<CapabilityRegistryMsg>,
        provider: Option<AgentProvider>,
        provider_id: Option<String>,
        profile_id: Option<String>,
    ) -> DaemonResult<Vec<AgentCapability>> {
        let targets = self
            .resolve_targets(provider, provider_id, profile_id)
            .await?;
        let catalog = self.ctx.catalog();
        let mut out = Vec::with_capacity(targets.len());

        for (prov, pid, opt_profile) in targets {
            let in_flight = if let Some(profile) = opt_profile.as_ref() {
                if self.is_installed(&pid) {
                    let (cur_bin_fp, cur_auth_fp) = self.current_fingerprints(profile, &pid).await;
                    self.maybe_enqueue_probe(
                        myself,
                        profile,
                        prov,
                        &pid,
                        cur_bin_fp,
                        cur_auth_fp,
                        false,
                        true,
                        false,
                    )
                } else {
                    false
                }
            } else {
                false
            };

            let envelope = opt_profile.as_ref().and_then(|p| {
                self.entries.get(&(
                    p.profile_id.clone(),
                    RuntimeKind::RUNTIME_KIND_HOST,
                    pid.clone(),
                ))
            });
            let detected = self.detected_for(&pid);
            let entry = catalog.get(&pid);
            out.push(project_capability(
                prov,
                &pid,
                entry,
                detected,
                opt_profile.as_ref().map(|p| p.profile_id.as_str()),
                envelope,
                in_flight,
            ));
        }

        Ok(out)
    }

    async fn refresh_capabilities(
        &mut self,
        myself: &ActorRef<CapabilityRegistryMsg>,
        provider: Option<AgentProvider>,
        provider_id: Option<String>,
        profile_id: Option<String>,
        force: bool,
    ) -> DaemonResult<Vec<AgentCapability>> {
        let targets = self
            .resolve_targets(provider, provider_id, profile_id)
            .await?;
        self.refresh_detection().await;
        let catalog = self.ctx.catalog();

        let mut out = Vec::with_capacity(targets.len());
        for (prov, pid, opt_profile) in targets {
            let in_flight = if let Some(profile) = opt_profile.as_ref() {
                if self.is_installed(&pid) {
                    let (cur_bin_fp, cur_auth_fp) = self.current_fingerprints(profile, &pid).await;
                    self.maybe_enqueue_probe(
                        myself,
                        profile,
                        prov,
                        &pid,
                        cur_bin_fp,
                        cur_auth_fp,
                        force,
                        true,
                        true,
                    )
                } else {
                    false
                }
            } else {
                false
            };

            let envelope = opt_profile.as_ref().and_then(|p| {
                self.entries.get(&(
                    p.profile_id.clone(),
                    RuntimeKind::RUNTIME_KIND_HOST,
                    pid.clone(),
                ))
            });
            let detected = self.detected_for(&pid);
            let entry = catalog.get(&pid);
            out.push(project_capability(
                prov,
                &pid,
                entry,
                detected,
                opt_profile.as_ref().map(|p| p.profile_id.as_str()),
                envelope,
                in_flight,
            ));
        }

        Ok(out)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "mirrors RecordLiveCapabilities message fields directly"
    )]
    async fn record_live(
        &mut self,
        profile_id: String,
        provider: AgentProvider,
        provider_id: String,
        runtime_kind: RuntimeKind,
        is_scratch: bool,
        initial_handshake: bool,
        outcome: CapabilityProbeOutcome,
    ) {
        let canonical_pid = {
            let trimmed = provider_id.trim();
            if !trimmed.is_empty() {
                trimmed.to_owned()
            } else if let Some(builtin) = builtin_provider_id(provider) {
                builtin.to_owned()
            } else {
                String::new()
            }
        };
        // Ignore legacy ad-hoc `custom_command` sessions (empty provider_id) and terminal sessions.
        if profile_id.is_empty() || canonical_pid.is_empty() {
            return;
        }
        let Ok(parsed_pid) = ProviderId::parse(&canonical_pid) else {
            return;
        };
        if parsed_pid.is_terminal() {
            return;
        }
        let effective_provider = parsed_pid.agent_provider();

        let (binary_fingerprint, auth_fingerprint) =
            match self.ctx.sqlite.get_profile(&profile_id).await {
                Ok(Some(profile)) => {
                    let (bin_fp, auth_fp) =
                        self.current_fingerprints(&profile, &canonical_pid).await;
                    if runtime_kind == RuntimeKind::RUNTIME_KIND_HOST {
                        (bin_fp, auth_fp)
                    } else {
                        (String::new(), auth_fp)
                    }
                }
                Ok(None) | Err(_) => (
                    if runtime_kind == RuntimeKind::RUNTIME_KIND_HOST {
                        self.binary_fingerprints
                            .get(&canonical_pid)
                            .cloned()
                            .unwrap_or_default()
                    } else {
                        String::new()
                    },
                    String::new(),
                ),
            };

        let key = (profile_id.clone(), runtime_kind, canonical_pid.clone());
        let existing = self.entries.get(&key).cloned().unwrap_or_else(|| {
            CachedCapabilityEnvelopeV1::new_for_provider_id(
                effective_provider,
                &canonical_pid,
                &profile_id,
                runtime_kind,
            )
        });

        let merge_ctx = CapabilityMergeContext {
            now_unix_ms: self.env.now_ms(),
            binary_fingerprint,
            auth_fingerprint,
            initial_handshake,
            is_scratch,
            force_replace: false,
        };
        let merged = merge_capability_outcome(&existing, &outcome, &merge_ctx);
        if !outcome.models.is_empty() || !outcome.efforts.is_empty() {
            self.unsupported_keys.remove(&key);
        }

        if merged.envelope.generation != existing.generation {
            self.entries.insert(key.clone(), merged.envelope.clone());
        }

        if merged.changed {
            if let Err(error) = self.cache.put(&merged.envelope).await {
                tracing::error!(
                    %profile_id,
                    provider_id = %canonical_pid,
                    ?runtime_kind,
                    %error,
                    "failed to persist live capability update"
                );
            }
            let in_flight = self.in_flight.contains_key(&key);
            let catalog = self.ctx.catalog();
            let cap = project_capability(
                effective_provider,
                &canonical_pid,
                catalog.get(&canonical_pid),
                self.detected_for(&canonical_pid),
                Some(&profile_id),
                Some(&merged.envelope),
                in_flight,
            );
            self.ctx.publish(cap.into());
        }
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "mirrors ProbeCompleted message fields and handles success, unsupported, auth, and transient error outcomes"
    )]
    async fn handle_probe_completed(
        &mut self,
        profile_id: String,
        provider: AgentProvider,
        provider_id: String,
        runtime_kind: RuntimeKind,
        expected_generation: u64,
        binary_fingerprint: String,
        auth_fingerprint: String,
        force_replace: bool,
        result: Result<CapabilityProbeOutcome, CapabilityProbeError>,
    ) {
        let key = (profile_id.clone(), runtime_kind, provider_id.clone());
        let was_observed = self.in_flight.remove(&key).unwrap_or(false);
        let existing = self.entries.get(&key).cloned().unwrap_or_else(|| {
            CachedCapabilityEnvelopeV1::new_for_provider_id(
                provider,
                &provider_id,
                &profile_id,
                runtime_kind,
            )
        });
        let catalog = self.ctx.catalog();

        let outcome = match result {
            Ok(outcome) => outcome,
            Err(
                CapabilityProbeError::UnsupportedProvider(_)
                | CapabilityProbeError::UnsupportedRuntime(_)
                | CapabilityProbeError::NotInstalled { .. },
            ) => {
                self.unsupported_keys.insert(key.clone());
                if was_observed {
                    let cap = project_capability(
                        provider,
                        &provider_id,
                        catalog.get(&provider_id),
                        self.detected_for(&provider_id),
                        Some(&profile_id),
                        self.entries.get(&key),
                        false,
                    );
                    self.ctx.publish(cap.into());
                }
                return;
            }
            Err(CapabilityProbeError::AuthRequired(message)) => CapabilityProbeOutcome {
                source: CapabilitySource::CAPABILITY_SOURCE_NONE,
                auth_required: true,
                error_message: message,
                ..Default::default()
            },
            Err(error) => CapabilityProbeOutcome {
                source: CapabilitySource::CAPABILITY_SOURCE_NONE,
                auth_required: false,
                error_message: error.to_string(),
                ..Default::default()
            },
        };

        let merge_ctx = CapabilityMergeContext {
            now_unix_ms: self.env.now_ms(),
            binary_fingerprint,
            auth_fingerprint,
            initial_handshake: true,
            is_scratch: true,
            force_replace,
        };

        match merge_capability_outcome_cas(&existing, expected_generation, &outcome, &merge_ctx) {
            CasMergeResult::StaleGeneration { expected, actual } => {
                tracing::debug!(
                    %profile_id,
                    %provider_id,
                    expected,
                    actual,
                    "discarding stale capability probe result after generation advance"
                );
                if was_observed {
                    let cap = project_capability(
                        provider,
                        &provider_id,
                        catalog.get(&provider_id),
                        self.detected_for(&provider_id),
                        Some(&profile_id),
                        Some(&existing),
                        false,
                    );
                    self.ctx.publish(cap.into());
                }
            }
            CasMergeResult::Applied(merged) => {
                let needs_persist =
                    merged.changed || merged.envelope.generation != existing.generation;
                self.entries.insert(key, merged.envelope.clone());
                if needs_persist && let Err(error) = self.cache.put(&merged.envelope).await {
                    tracing::error!(
                        %profile_id,
                        %provider_id,
                        ?runtime_kind,
                        %error,
                        "failed to persist probed capability envelope"
                    );
                }
                if merged.changed || was_observed {
                    let cap = project_capability(
                        provider,
                        &provider_id,
                        catalog.get(&provider_id),
                        self.detected_for(&provider_id),
                        Some(&profile_id),
                        Some(&merged.envelope),
                        false,
                    );
                    self.ctx.publish(cap.into());
                }
            }
        }
    }

    async fn run_startup_warmup(&mut self, myself: &ActorRef<CapabilityRegistryMsg>) {
        let Ok(accounts) = self.ctx.accounts() else {
            return;
        };
        let profiles = match call(
            &accounts,
            |r| AccountQuotaMsg::ListProfiles {
                provider_filter: None,
                provider_id_filter: None,
                enabled_only: false,
                reply: r,
            },
            None,
        )
        .await
        {
            Ok(profiles) => profiles,
            Err(error) => {
                tracing::debug!(%error, "skipping capability warm-up: failed to list profiles");
                return;
            }
        };

        let catalog = self.ctx.catalog();
        let custom_acp_ids: Vec<String> = ordered_catalog_entries(&catalog)
            .into_iter()
            .filter(|e| {
                e.provider == AgentProvider::AGENT_PROVIDER_CUSTOM
                    && e.transport == AgentTransport::AGENT_TRANSPORT_ACP
            })
            .map(|e| e.provider_id.clone())
            .collect();

        for profile in profiles {
            let Some(provider) = profile.provider.as_known() else {
                continue;
            };
            if provider == AgentProvider::AGENT_PROVIDER_UNSPECIFIED {
                continue;
            }
            // CUSTOM profiles fan out over every ACP-capable `registry:*` / `custom:*` catalog
            // entry (ADR 0010 §3.6.7).
            let provider_ids: Vec<String> = if provider == AgentProvider::AGENT_PROVIDER_CUSTOM {
                custom_acp_ids.clone()
            } else if let Some(pid) = builtin_provider_id(provider) {
                vec![pid.to_owned()]
            } else {
                continue;
            };

            for pid in provider_ids {
                if !self.is_installed(&pid) {
                    continue;
                }
                let (cur_bin_fp, cur_auth_fp) = self.current_fingerprints(&profile, &pid).await;
                let _ = self.maybe_enqueue_probe(
                    myself,
                    &profile,
                    provider,
                    &pid,
                    cur_bin_fp,
                    cur_auth_fp,
                    false,
                    false,
                    true,
                );
            }
        }
    }

    async fn handle_catalog_changed(&mut self, myself: &ActorRef<CapabilityRegistryMsg>) {
        self.refresh_detection().await;
        // Re-evaluate existing profiles against updated fingerprints and enqueue bounded
        // background re-probes for stale/newly installed entries (ADR 0010 §3.6.4, §4.2).
        self.run_startup_warmup(myself).await;
    }
}

impl Actor for CapabilityRegistryActor {
    type Msg = CapabilityRegistryMsg;
    type State = CapabilityRegistryState;
    type Arguments = CapabilityRegistryArgs;

    async fn pre_start(
        &self,
        myself: ActorRef<Self::Msg>,
        args: CapabilityRegistryArgs,
    ) -> Result<Self::State, ActorProcessingErr> {
        let mut entries = HashMap::new();
        match args.cache.list_all().await {
            Ok(list) => {
                for mut env in list {
                    // Legacy pre-ADR-0010 rows deserialize with empty `provider_id`; normalize to
                    // the canonical built-in id so lookups never split (ADR 0010 §3.6.5).
                    env.normalize_provider_id();
                    if env.provider_id.is_empty() {
                        continue;
                    }
                    entries.insert(
                        (
                            env.profile_id.clone(),
                            env.runtime_kind,
                            env.provider_id.clone(),
                        ),
                        env,
                    );
                }
            }
            Err(error) => {
                tracing::warn!(%error, "failed to hydrate capabilities cache from redb; starting empty");
            }
        }

        let env_for_detect = Arc::clone(&args.env);
        let initial_catalog = args.ctx.catalog();
        let (detected_agents, resolutions, binary_fingerprints) =
            tokio::task::spawn_blocking(move || {
                env_for_detect.detect_agents_and_fingerprints(&initial_catalog)
            })
            .await
            .unwrap_or_else(|_| (Vec::new(), HashMap::new(), HashMap::new()));

        // Subscribe to `AgentCatalogActor` updates via a lightweight watch listener task
        // keeping the supervision graph acyclic (ADR 0010 §3.2).
        let mut catalog_rx = args.ctx.subscribe_catalog();
        let shutdown = args.ctx.shutdown.clone();
        let actor_ref = myself.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = shutdown.cancelled() => break,
                    changed = catalog_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let generation = catalog_rx.borrow_and_update().catalog_generation;
                        if actor_ref
                            .cast(CapabilityRegistryMsg::CatalogChanged { generation })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });

        let state = CapabilityRegistryState {
            ctx: args.ctx,
            cache: args.cache,
            probe: args.probe,
            env: args.env,
            entries,
            detected_agents,
            resolutions,
            binary_fingerprints,
            in_flight: HashMap::new(),
            unsupported_keys: HashSet::new(),
            probe_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_CAPABILITY_PROBES)),
        };

        if args.warmup_on_start {
            let _ = myself.cast(CapabilityRegistryMsg::RunStartupWarmup);
        }

        Ok(state)
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            CapabilityRegistryMsg::List { reply: port } => {
                let result = state.read_capabilities(&myself, None, None, None).await;
                reply(port, result);
            }
            CapabilityRegistryMsg::Get {
                provider,
                provider_id,
                profile_id,
                reply: port,
            } => {
                let result = state
                    .read_capabilities(&myself, provider, provider_id, profile_id)
                    .await;
                reply(port, result);
            }
            CapabilityRegistryMsg::Refresh {
                provider,
                provider_id,
                profile_id,
                force,
                reply: port,
            } => {
                let result = state
                    .refresh_capabilities(&myself, provider, provider_id, profile_id, force)
                    .await;
                reply(port, result);
            }
            CapabilityRegistryMsg::RecordLiveCapabilities {
                profile_id,
                provider,
                provider_id,
                runtime_kind,
                is_scratch,
                initial_handshake,
                outcome,
            } => {
                state
                    .record_live(
                        profile_id,
                        provider,
                        provider_id,
                        runtime_kind,
                        is_scratch,
                        initial_handshake,
                        outcome,
                    )
                    .await;
            }
            CapabilityRegistryMsg::CatalogChanged { generation } => {
                tracing::debug!(generation, "capability registry observed catalog change");
                state.handle_catalog_changed(&myself).await;
            }
            CapabilityRegistryMsg::SyncCatalog { reply: port } => {
                state.handle_catalog_changed(&myself).await;
                reply(port, ());
            }
            CapabilityRegistryMsg::RunStartupWarmup => {
                state.run_startup_warmup(&myself).await;
            }
            CapabilityRegistryMsg::ProbeCompleted {
                profile_id,
                provider,
                provider_id,
                runtime_kind,
                expected_generation,
                binary_fingerprint,
                auth_fingerprint,
                force_replace,
                result,
            } => {
                state
                    .handle_probe_completed(
                        profile_id,
                        provider,
                        provider_id,
                        runtime_kind,
                        expected_generation,
                        binary_fingerprint,
                        auth_fingerprint,
                        force_replace,
                        result,
                    )
                    .await;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
    use std::time::Duration;

    use soramux_core::agent::{AgentCatalogEntry, ResolvedAcpEntrypoint};
    use soramux_core::capability::{
        CAPABILITY_FAILURE_BACKOFF_INITIAL_MS, CAPABILITY_REFRESH_FLOOR_MS,
    };
    use soramux_core::proto::__buffa::oneof::daemon_event::Payload;
    use soramux_core::proto::{ClusterRef, DaemonEvent, EffortOption, ModelOption};
    use soramux_core::storage::{ClusterRecord, ClusterStore as _};
    use soramux_runtime::capability::ProbeFuture;
    use soramux_runtime::host::HostDriver;
    use soramux_storage::{HotStore, SqliteStore};
    use soramux_transport::{LocalEndpoint, PeerIdentity, SessionTokenAuthority};
    use tempfile::TempDir;
    use tokio::sync::{Notify, mpsc, watch};
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::actors::account::AccountQuotaActor;
    use crate::actors::event_bus::{EventBusActor, EventBusMsg};
    use crate::context::{ActorKind, Ctx, Federation, OciSettings, Tunables};

    fn effort(id: &str, name: &str) -> EffortOption {
        EffortOption {
            id: id.to_owned(),
            name: name.to_owned(),
            ..Default::default()
        }
    }

    fn model(
        id: &str,
        name: &str,
        efforts: Vec<EffortOption>,
        default_effort: &str,
    ) -> ModelOption {
        ModelOption {
            id: id.to_owned(),
            name: name.to_owned(),
            supported_efforts: efforts,
            default_effort: default_effort.to_owned(),
            ..Default::default()
        }
    }

    fn fake_resolved_ep(provider_id: &str, source: ResolutionSource) -> ResolvedAcpEntrypoint {
        ResolvedAcpEntrypoint {
            provider_id: provider_id.to_owned(),
            argv: vec![format!("/fake/{provider_id}")],
            env: BTreeMap::new(),
            override_env: BTreeMap::new(),
            config_dir_env: None,
            node_bin_dir: None,
            source,
            flavor: soramux_core::agent::AcpTransportFlavor::NativeAcp,
            adapter_identity: format!("fake:{provider_id}"),
            fingerprint_paths: Vec::new(),
        }
    }

    #[derive(Debug)]
    struct FakeHostEnv {
        now: AtomicI64,
        installed: Mutex<HashSet<String>>,
        sources: Mutex<HashMap<String, ResolutionSource>>,
        binary_fps: Mutex<HashMap<String, String>>,
        auth_fps: Mutex<HashMap<String, String>>,
    }

    impl FakeHostEnv {
        fn new(now_ms: i64, providers: &[AgentProvider]) -> Self {
            let mut installed = HashSet::new();
            let mut binary_fps = HashMap::new();
            let mut sources = HashMap::new();
            for &p in providers {
                if let Some(pid) = builtin_provider_id(p) {
                    installed.insert(pid.to_owned());
                    binary_fps.insert(pid.to_owned(), format!("bin-{pid}-v1"));
                    sources.insert(
                        pid.to_owned(),
                        ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH,
                    );
                }
            }
            Self {
                now: AtomicI64::new(now_ms),
                installed: Mutex::new(installed),
                sources: Mutex::new(sources),
                binary_fps: Mutex::new(binary_fps),
                auth_fps: Mutex::new(HashMap::new()),
            }
        }

        fn set_now(&self, now_ms: i64) {
            self.now.store(now_ms, Ordering::SeqCst);
        }

        fn set_installed(&self, provider_id: &str, source: ResolutionSource, fp: &str) {
            self.installed
                .lock()
                .unwrap()
                .insert(provider_id.to_owned());
            self.sources
                .lock()
                .unwrap()
                .insert(provider_id.to_owned(), source);
            self.binary_fps
                .lock()
                .unwrap()
                .insert(provider_id.to_owned(), fp.to_owned());
        }

        fn set_binary_fp(&self, provider_id: &str, fp: &str) {
            self.binary_fps
                .lock()
                .unwrap()
                .insert(provider_id.to_owned(), fp.to_owned());
        }

        fn set_auth_fp(&self, profile_id: &str, fp: &str) {
            self.auth_fps
                .lock()
                .unwrap()
                .insert(profile_id.to_owned(), fp.to_owned());
        }
    }

    impl CapabilityHostEnv for FakeHostEnv {
        fn now_ms(&self) -> i64 {
            self.now.load(Ordering::SeqCst)
        }

        fn detect_agents_and_fingerprints(&self, catalog: &AgentCatalog) -> DetectionBundle {
            let installed = self.installed.lock().unwrap().clone();
            let sources = self.sources.lock().unwrap().clone();
            let fps = self.binary_fps.lock().unwrap().clone();
            let mut detected = Vec::new();
            let mut resolutions = HashMap::new();
            let mut out_fps = HashMap::new();

            for entry in ordered_catalog_entries(catalog) {
                let pid = &entry.provider_id;
                let present = installed.contains(pid);
                let source = sources
                    .get(pid)
                    .copied()
                    .unwrap_or(ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH);
                let is_runner = source == ResolutionSource::RESOLUTION_SOURCE_RUNNER;
                let acp_available = present
                    && entry.transport == AgentTransport::AGENT_TRANSPORT_ACP
                    && (entry.native_acp_command.is_some()
                        || entry.override_command.is_some()
                        || entry.installed_adapter.is_some()
                        || is_runner);
                let pty_available = present && entry.tui_command.is_some();

                let resolution = if acp_available {
                    AcpResolution::Resolved(fake_resolved_ep(pid, source))
                } else {
                    AcpResolution::Unavailable {
                        install_hint: format!("install {pid}"),
                        runner_available: false,
                    }
                };
                let install_hint = if is_runner {
                    format!("Install {pid} via InstallAgentAdapter")
                } else if !acp_available {
                    format!("install {pid}")
                } else {
                    String::new()
                };
                detected.push(DetectedAgent {
                    provider: entry.provider.into(),
                    acp_available,
                    pty_available,
                    acp_command: if acp_available {
                        format!("/fake/{pid}")
                    } else {
                        String::new()
                    },
                    provider_id: pid.clone(),
                    resolution_source: if acp_available {
                        source.into()
                    } else {
                        ResolutionSource::RESOLUTION_SOURCE_UNAVAILABLE.into()
                    },
                    cli_installed: pty_available,
                    runner_available: is_runner,
                    install_hint,
                    display_name: entry.display_name.clone(),
                    default_transport: if entry.transport
                        == AgentTransport::AGENT_TRANSPORT_TERMINAL
                    {
                        AgentTransport::AGENT_TRANSPORT_TERMINAL.into()
                    } else if acp_available {
                        AgentTransport::AGENT_TRANSPORT_ACP.into()
                    } else if catalog.acp.allow_pty_fallback && pty_available {
                        AgentTransport::AGENT_TRANSPORT_PTY.into()
                    } else {
                        AgentTransport::AGENT_TRANSPORT_UNSPECIFIED.into()
                    },
                    ..Default::default()
                });
                resolutions.insert(pid.clone(), resolution);
                out_fps.insert(
                    pid.clone(),
                    fps.get(pid)
                        .cloned()
                        .unwrap_or_else(|| format!("bin-{pid}-v1")),
                );
            }
            (detected, resolutions, out_fps)
        }

        fn binary_fingerprint(&self, _catalog: &AgentCatalog, provider_id: &str) -> String {
            self.binary_fps
                .lock()
                .unwrap()
                .get(provider_id)
                .cloned()
                .unwrap_or_default()
        }

        fn auth_fingerprint(&self, profile: &AccountProfile, _provider_id: &str) -> String {
            self.auth_fps
                .lock()
                .unwrap()
                .get(&profile.profile_id)
                .cloned()
                .unwrap_or_else(|| "auth-v1".to_owned())
        }
    }

    type ProbeResponder = Box<dyn Fn(CapabilityProbeRequest) -> ProbeFuture<'static> + Send + Sync>;

    struct ScriptedProbe {
        calls: AtomicUsize,
        active: AtomicUsize,
        max_active: AtomicUsize,
        recorded: Mutex<Vec<CapabilityProbeRequest>>,
        responses: Mutex<VecDeque<ProbeResponder>>,
    }

    impl fmt::Debug for ScriptedProbe {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("ScriptedProbe")
                .field("calls", &self.calls.load(Ordering::SeqCst))
                .finish_non_exhaustive()
        }
    }

    impl ScriptedProbe {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                active: AtomicUsize::new(0),
                max_active: AtomicUsize::new(0),
                recorded: Mutex::new(Vec::new()),
                responses: Mutex::new(VecDeque::new()),
            }
        }

        fn push_outcome(&self, outcome: CapabilityProbeOutcome) {
            self.responses.lock().unwrap().push_back(Box::new(move |_| {
                let out = outcome.clone();
                Box::pin(async move { Ok(out) })
            }));
        }

        fn push_error<F>(&self, make_err: F)
        where
            F: Fn() -> CapabilityProbeError + Send + Sync + 'static,
        {
            self.responses.lock().unwrap().push_back(Box::new(move |_| {
                let err = make_err();
                Box::pin(async move { Err(err) })
            }));
        }

        fn push_gated(
            &self,
            started: Arc<Notify>,
            release: Arc<Notify>,
            outcome: CapabilityProbeOutcome,
        ) {
            self.responses.lock().unwrap().push_back(Box::new(move |_| {
                let started = Arc::clone(&started);
                let release = Arc::clone(&release);
                let out = outcome.clone();
                Box::pin(async move {
                    started.notify_waiters();
                    release.notified().await;
                    Ok(out)
                })
            }));
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn max_active(&self) -> usize {
            self.max_active.load(Ordering::SeqCst)
        }

        fn recorded_requests(&self) -> Vec<CapabilityProbeRequest> {
            self.recorded.lock().unwrap().clone()
        }
    }

    impl CapabilityProbe for ScriptedProbe {
        fn probe(&self, request: CapabilityProbeRequest) -> ProbeFuture<'_> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let now_active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(now_active, Ordering::SeqCst);
            self.recorded.lock().unwrap().push(request.clone());
            let responder = self.responses.lock().unwrap().pop_front();
            Box::pin(async move {
                let result = match responder {
                    Some(f) => f(request).await,
                    None => Err(CapabilityProbeError::UnsupportedProvider(request.provider)),
                };
                self.active.fetch_sub(1, Ordering::SeqCst);
                result
            })
        }
    }

    struct TestRig {
        _dir: TempDir,
        ctx: SharedCtx,
        catalog_tx: watch::Sender<Arc<AgentCatalog>>,
        env: Arc<FakeHostEnv>,
        probe: Arc<ScriptedProbe>,
        registry: ActorRef<CapabilityRegistryMsg>,
        event_bus: ActorRef<EventBusMsg>,
        account_actor: ActorRef<AccountQuotaMsg>,
        events_rx: mpsc::Receiver<DaemonEvent>,
    }

    async fn build_test_ctx(
        dir: &TempDir,
        initial_catalog: AgentCatalog,
    ) -> (SharedCtx, watch::Sender<Arc<AgentCatalog>>) {
        let sqlite = SqliteStore::open(&dir.path().join("soramux.db"))
            .await
            .unwrap();
        sqlite
            .upsert_cluster(&ClusterRecord {
                cluster_ref: ClusterRef {
                    cluster_id: "local".to_owned(),
                    ..Default::default()
                },
                daemon_version: None,
                created_unix_ms: 0,
                updated_unix_ms: 0,
            })
            .await
            .unwrap();
        let hot = HotStore::open(&dir.path().join("hot.redb")).unwrap();
        let identity = Arc::new(PeerIdentity::load_or_create(dir.path()).unwrap());
        let endpoint = LocalEndpoint::Unix(dir.path().join("test.sock"));
        let (catalog_tx, catalog_rx) = watch::channel(Arc::new(initial_catalog));
        let ctx = Arc::new(Ctx {
            ns: soramux_core::ids::SessionId::new().to_string(),
            cluster: ClusterRef {
                cluster_id: "local".to_owned(),
                ..Default::default()
            },
            data_dir: dir.path().to_path_buf(),
            browse_roots: Vec::new(),
            home_dir: None,
            endpoint,
            sqlite,
            hot,
            tokens: SessionTokenAuthority::new().unwrap(),
            web_token: None,
            web_no_auth: false,
            driver: HostDriver::new(),
            oci: OciSettings::default(),
            shutdown: CancellationToken::new(),
            tunables: Tunables {
                session_token_ttl: Duration::from_secs(3600),
                agent_start_timeout: Duration::from_secs(10),
                mcp_command: None,
                shutdown_grace: Duration::from_secs(5),
            },
            federation: Federation {
                identity,
                pq_policy: soramux_transport::PeerPqPolicy::default(),
                advertise_url: None,
                pairing_token: None,
                probe_interval: Duration::from_secs(30),
            },
            catalog_rx,
            adapter_installer: Arc::new(crate::adapter_installer::AdapterInstaller::new(Arc::new(
                crate::registry::WebPkiRegistryFetcher::with_extra_roots(None).unwrap(),
            ))),
            profile_fs_locks: Mutex::new(HashMap::new()),
        });
        (ctx, catalog_tx)
    }

    fn add_custom_entry(catalog: &mut AgentCatalog, slug: &str, name: &str) {
        let pid = format!("custom:{slug}");
        catalog.entries.insert(
            pid.clone(),
            AgentCatalogEntry {
                provider_id: pid,
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                display_name: name.to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_ACP,
                native_acp_command: None,
                tui_command: None,
                override_command: Some(vec![format!("/opt/{slug}"), "--acp".to_owned()]),
                container_acp_command: None,
                override_env: BTreeMap::new(),
                config_dir_env: None,
                adapter_package: None,
                adapter_version_pin: None,
                use_host_codex_binary: false,
                direct_cli_flavor: None,
                direct_cli_enabled: false,
                installed_adapter: None,
                from_config_file: false,
            },
        );
    }

    impl TestRig {
        async fn start(providers: &[AgentProvider], warmup_on_start: bool) -> Self {
            Self::start_with_catalog(
                AgentCatalog::builtin_default(),
                providers,
                warmup_on_start,
                |_| Box::pin(async {}),
            )
            .await
        }

        async fn start_with_setup<F>(
            providers: &[AgentProvider],
            warmup_on_start: bool,
            setup: F,
        ) -> Self
        where
            F: FnOnce(SharedCtx) -> Pin<Box<dyn Future<Output = ()> + Send>>,
        {
            Self::start_with_catalog(
                AgentCatalog::builtin_default(),
                providers,
                warmup_on_start,
                setup,
            )
            .await
        }

        async fn start_with_catalog<F>(
            initial_catalog: AgentCatalog,
            providers: &[AgentProvider],
            warmup_on_start: bool,
            setup: F,
        ) -> Self
        where
            F: FnOnce(SharedCtx) -> Pin<Box<dyn Future<Output = ()> + Send>>,
        {
            let dir = tempfile::tempdir().unwrap();
            let (ctx, catalog_tx) = build_test_ctx(&dir, initial_catalog).await;
            setup(Arc::clone(&ctx)).await;

            let (event_bus, _) = Actor::spawn(
                Some(ctx.actor_name(ActorKind::EventBus)),
                EventBusActor,
                Arc::clone(&ctx),
            )
            .await
            .unwrap();
            let (account_actor, _) = Actor::spawn(
                Some(ctx.actor_name(ActorKind::AccountQuota)),
                AccountQuotaActor::default(),
                Arc::clone(&ctx),
            )
            .await
            .unwrap();

            let (events_tx, events_rx) = mpsc::channel(64);
            let _ = call(
                &event_bus,
                |r| EventBusMsg::Subscribe {
                    after_seq: 0,
                    session_ids: Vec::new(),
                    sink: events_tx,
                    lagged: Arc::new(AtomicBool::new(false)),
                    reply: r,
                },
                None,
            )
            .await
            .unwrap();

            let env = Arc::new(FakeHostEnv::new(1_000_000, providers));
            let probe = Arc::new(ScriptedProbe::new());
            let args = CapabilityRegistryArgs {
                ctx: Arc::clone(&ctx),
                cache: Arc::new(ctx.hot.clone()),
                probe: Arc::clone(&probe) as Arc<dyn CapabilityProbe>,
                env: Arc::clone(&env) as Arc<dyn CapabilityHostEnv>,
                warmup_on_start,
            };
            let (registry, _) = Actor::spawn(
                Some(ctx.actor_name(ActorKind::CapabilityRegistry)),
                CapabilityRegistryActor,
                args,
            )
            .await
            .unwrap();

            Self {
                _dir: dir,
                ctx,
                catalog_tx,
                env,
                probe,
                registry,
                event_bus,
                account_actor,
                events_rx,
            }
        }

        async fn seed_profile(
            &self,
            id: &str,
            name: &str,
            provider: AgentProvider,
        ) -> AccountProfile {
            let dir = self.ctx.data_dir.join("profiles").join(id);
            tokio::fs::create_dir_all(&dir).await.unwrap();
            let profile = AccountProfile {
                profile_id: id.to_owned(),
                cluster_id: "local".to_owned(),
                name: name.to_owned(),
                provider: provider.into(),
                isolated_config_dir: dir.to_string_lossy().into_owned(),
                ..Default::default()
            };
            self.ctx.sqlite.upsert_profile(&profile, 0).await.unwrap();
            profile
        }

        async fn next_capability_event(&mut self) -> AgentCapability {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            loop {
                let evt = tokio::time::timeout_at(deadline, self.events_rx.recv())
                    .await
                    .expect("timed out waiting for capability_updated event")
                    .expect("event stream closed");
                if let Some(Payload::CapabilityUpdated(cap)) = evt.payload {
                    return *cap;
                }
            }
        }

        async fn stop(self) {
            self.ctx.shutdown.cancel();
            let _ = self
                .registry
                .stop_and_wait(None, Some(Duration::from_secs(2)))
                .await;
            let _ = self
                .account_actor
                .stop_and_wait(None, Some(Duration::from_secs(2)))
                .await;
            let _ = self
                .event_bus
                .stop_and_wait(None, Some(Duration::from_secs(2)))
                .await;
        }
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises single-flight in-flight deduplication, event emission, and cache-hit path"
    )]
    async fn refresh_returns_immediately_in_flight_single_flight_and_cache_hit() {
        let mut rig = TestRig::start(&[AgentProvider::AGENT_PROVIDER_CODEX], false).await;
        let profile = rig
            .seed_profile("prof-codex", "default", AgentProvider::AGENT_PROVIDER_CODEX)
            .await;

        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        rig.probe.push_gated(
            Arc::clone(&started),
            Arc::clone(&release),
            CapabilityProbeOutcome {
                models: vec![model(
                    "gpt-5.3-codex",
                    "GPT-5.3 Codex",
                    vec![effort("low", "Low"), effort("high", "High")],
                    "high",
                )],
                default_model_id: "gpt-5.3-codex".to_owned(),
                source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
                ..Default::default()
            },
        );

        let first = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                force: false,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(first.len(), 1);
        assert!(first[0].in_flight);
        assert_eq!(first[0].provider_id, "codex");
        assert_eq!(
            first[0].source_kind,
            CapabilitySource::CAPABILITY_SOURCE_NONE
        );

        let second = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                force: true,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert!(second[0].in_flight);

        if rig.probe.calls() == 0 {
            started.notified().await;
        }
        assert_eq!(rig.probe.calls(), 1);
        release.notify_waiters();

        let updated = rig.next_capability_event().await;
        assert!(!updated.in_flight);
        assert_eq!(updated.profile_id, profile.profile_id);
        assert_eq!(updated.provider_id, "codex");
        assert_eq!(
            updated.source_kind,
            CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE
        );
        assert_eq!(updated.source, "cli_probe");
        assert_eq!(updated.models.len(), 1);
        assert_eq!(updated.models[0].id, "gpt-5.3-codex");
        assert_eq!(updated.models[0].supported_efforts.len(), 2);
        assert_eq!(updated.default_model_id, "gpt-5.3-codex");

        let cached = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
                provider_id: None,
                profile_id: None,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(cached.len(), 1);
        assert!(!cached[0].in_flight);
        assert_eq!(cached[0].models[0].id, "gpt-5.3-codex");
        assert_eq!(rig.probe.calls(), 1);

        rig.env.set_now(1_000_000 + CAPABILITY_REFRESH_FLOOR_MS - 1);
        let floored = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
                provider_id: None,
                profile_id: None,
                force: true,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert!(!floored[0].in_flight);
        assert_eq!(rig.probe.calls(), 1);

        rig.stop().await;
    }

    #[tokio::test]
    async fn fingerprint_invalidation_triggers_reprobe_on_binary_or_auth_change() {
        let mut rig = TestRig::start(&[AgentProvider::AGENT_PROVIDER_CODEX], false).await;
        let profile = rig
            .seed_profile("prof-fp", "default", AgentProvider::AGENT_PROVIDER_CODEX)
            .await;

        rig.probe.push_outcome(CapabilityProbeOutcome {
            models: vec![model("m-v1", "Model v1", vec![], "")],
            default_model_id: "m-v1".to_owned(),
            source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
            ..Default::default()
        });
        rig.probe.push_outcome(CapabilityProbeOutcome {
            models: vec![model("m-v2", "Model v2", vec![], "")],
            default_model_id: "m-v2".to_owned(),
            source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
            ..Default::default()
        });
        rig.probe.push_outcome(CapabilityProbeOutcome {
            models: vec![model("m-v3", "Model v3", vec![], "")],
            default_model_id: "m-v3".to_owned(),
            source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
            ..Default::default()
        });

        let _ = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                force: false,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        let e1 = rig.next_capability_event().await;
        assert_eq!(e1.models[0].id, "m-v1");

        rig.env.set_binary_fp("codex", "bin-codex-v2");
        let after_bin = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert!(after_bin[0].in_flight);
        let e2 = rig.next_capability_event().await;
        assert_eq!(e2.models[0].id, "m-v2");

        rig.env.set_auth_fp(&profile.profile_id, "auth-v2");
        let after_auth = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert!(after_auth[0].in_flight);
        let e3 = rig.next_capability_event().await;
        assert_eq!(e3.models[0].id, "m-v3");
        assert_eq!(rig.probe.calls(), 3);

        rig.stop().await;
    }

    #[tokio::test]
    async fn failure_backoff_gates_reprobes_until_window_expires() {
        let mut rig = TestRig::start(&[AgentProvider::AGENT_PROVIDER_CLAUDE_CODE], false).await;
        let profile = rig
            .seed_profile(
                "prof-backoff",
                "default",
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            )
            .await;

        rig.probe
            .push_error(|| CapabilityProbeError::AuthRequired("please login".to_owned()));
        rig.probe.push_outcome(CapabilityProbeOutcome {
            models: vec![model("claude-4-sonnet", "Claude 4 Sonnet", vec![], "")],
            default_model_id: "claude-4-sonnet".to_owned(),
            source: CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE,
            ..Default::default()
        });

        let refreshed = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                force: false,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(refreshed.len(), 1);
        assert!(refreshed[0].in_flight, "refresh should enqueue a probe");
        let failed = rig.next_capability_event().await;
        assert!(failed.auth_required);
        assert_eq!(failed.error_message, "please login");
        assert_eq!(rig.probe.calls(), 1);

        rig.env
            .set_now(1_000_000 + CAPABILITY_FAILURE_BACKOFF_INITIAL_MS - 1);
        let blocked = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                force: true,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert!(!blocked[0].in_flight);
        assert_eq!(rig.probe.calls(), 1);

        rig.env
            .set_now(1_000_000 + CAPABILITY_FAILURE_BACKOFF_INITIAL_MS);
        let recovered_req = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                force: false,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert!(recovered_req[0].in_flight);
        let recovered = rig.next_capability_event().await;
        assert!(!recovered.auth_required);
        assert_eq!(recovered.error_message, "");
        assert_eq!(recovered.models[0].id, "claude-4-sonnet");
        assert_eq!(rig.probe.calls(), 2);

        rig.stop().await;
    }

    #[tokio::test]
    async fn field_level_merge_and_change_only_event_publish() {
        let mut rig = TestRig::start(&[AgentProvider::AGENT_PROVIDER_CODEX], false).await;
        let profile = rig
            .seed_profile("prof-merge", "default", AgentProvider::AGENT_PROVIDER_CODEX)
            .await;

        rig.probe.push_outcome(CapabilityProbeOutcome {
            models: vec![
                model("m1", "Model 1", vec![effort("low", "Low")], "low"),
                model("m2", "Model 2", vec![effort("medium", "Medium")], "medium"),
            ],
            default_model_id: "m1".to_owned(),
            source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
            ..Default::default()
        });
        let _ = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                force: false,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        let cli_evt = rig.next_capability_event().await;
        assert_eq!(cli_evt.models.len(), 2);

        let live_outcome = CapabilityProbeOutcome {
            models: Vec::new(),
            default_model_id: String::new(),
            efforts: vec![effort("high", "High"), effort("max", "Max")],
            default_reasoning_effort: "max".to_owned(),
            active_model_id: Some("m2".to_owned()),
            supports_live_model_switch: true,
            source: CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE,
            auth_required: false,
            error_message: String::new(),
        };
        rig.registry
            .cast(CapabilityRegistryMsg::RecordLiveCapabilities {
                profile_id: profile.profile_id.clone(),
                provider: AgentProvider::AGENT_PROVIDER_CODEX,
                provider_id: "codex".to_owned(),
                runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
                is_scratch: false,
                initial_handshake: false,
                outcome: live_outcome.clone(),
            })
            .unwrap();
        let merged_evt = rig.next_capability_event().await;
        assert_eq!(merged_evt.models.len(), 2);
        assert_eq!(merged_evt.default_model_id, "m1");
        let m2 = merged_evt.models.iter().find(|m| m.id == "m2").unwrap();
        assert_eq!(m2.supported_efforts.len(), 2);
        assert_eq!(m2.supported_efforts[1].id, "max");
        assert_eq!(
            merged_evt.source_kind,
            CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE
        );

        rig.registry
            .cast(CapabilityRegistryMsg::RecordLiveCapabilities {
                profile_id: profile.profile_id.clone(),
                provider: AgentProvider::AGENT_PROVIDER_CODEX,
                provider_id: "codex".to_owned(),
                runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
                is_scratch: false,
                initial_handshake: false,
                outcome: live_outcome,
            })
            .unwrap();
        let _ = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), rig.events_rx.recv())
                .await
                .is_err(),
            "duplicate live capability update must not publish an event"
        );

        rig.stop().await;
    }

    #[tokio::test]
    async fn cas_rejects_stale_probe_after_live_observation_advances_generation() {
        let mut rig = TestRig::start(&[AgentProvider::AGENT_PROVIDER_CLAUDE_CODE], false).await;
        let profile = rig
            .seed_profile(
                "prof-cas",
                "default",
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            )
            .await;

        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        rig.probe.push_gated(
            Arc::clone(&started),
            Arc::clone(&release),
            CapabilityProbeOutcome {
                models: vec![model("stale-cli-model", "Stale", vec![], "")],
                default_model_id: "stale-cli-model".to_owned(),
                source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
                ..Default::default()
            },
        );

        let req = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                force: true,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert!(req[0].in_flight);
        if rig.probe.calls() == 0 {
            started.notified().await;
        }

        rig.registry
            .cast(CapabilityRegistryMsg::RecordLiveCapabilities {
                profile_id: profile.profile_id.clone(),
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                provider_id: "claude_code".to_owned(),
                runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
                is_scratch: true,
                initial_handshake: true,
                outcome: CapabilityProbeOutcome {
                    models: vec![model("live-claude", "Live Claude", vec![], "")],
                    default_model_id: "live-claude".to_owned(),
                    supports_live_model_switch: true,
                    source: CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE,
                    ..Default::default()
                },
            })
            .unwrap();
        let live_evt = rig.next_capability_event().await;
        assert_eq!(live_evt.models[0].id, "live-claude");

        release.notify_waiters();
        let cleared_evt = rig.next_capability_event().await;
        assert!(!cleared_evt.in_flight);
        assert_eq!(cleared_evt.models[0].id, "live-claude");
        assert_eq!(cleared_evt.default_model_id, "live-claude");

        rig.stop().await;
    }

    #[tokio::test]
    async fn probed_live_and_hydrated_models_all_carry_short_names() {
        let mut rig = TestRig::start(&[AgentProvider::AGENT_PROVIDER_CLAUDE_CODE], false).await;
        let profile = rig
            .seed_profile(
                "prof-short",
                "default",
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            )
            .await;
        rig.probe.push_outcome(CapabilityProbeOutcome {
            models: vec![
                model("claude-opus-5.5", "Claude Opus 5.5", vec![], ""),
                model("plain-model", "Plain Model", vec![], ""),
            ],
            default_model_id: "claude-opus-5.5".to_owned(),
            source: CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE,
            ..Default::default()
        });
        let refreshed = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                force: false,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(refreshed.len(), 1);
        assert!(refreshed[0].in_flight, "refresh should enqueue a probe");

        let probed = rig.next_capability_event().await;
        assert_eq!(probed.models[0].short_name, "Opus 5.5");
        assert_eq!(probed.models[1].short_name, "Plain Model");

        // Live ACP observations are normalized before merging.
        rig.registry
            .cast(CapabilityRegistryMsg::RecordLiveCapabilities {
                profile_id: profile.profile_id.clone(),
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
                provider_id: "claude_code".to_owned(),
                runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
                is_scratch: true,
                initial_handshake: false,
                outcome: CapabilityProbeOutcome {
                    models: vec![model("gemini-4-neon", "Gemini 4 Neon", vec![], "")],
                    default_model_id: "gemini-4-neon".to_owned(),
                    source: CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE,
                    ..Default::default()
                },
            })
            .unwrap();
        let live = rig.next_capability_event().await;
        assert_eq!(live.models[0].short_name, "4 Neon");

        // Hydrated envelopes (e.g. persisted before short names existed) are normalized on
        // projection.
        let mut legacy = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            "prof-legacy-short",
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        legacy.models = vec![model("claude-haiku-5", "Claude Haiku 5", vec![], "")];
        legacy.default_model_id = "claude-haiku-5".to_owned();
        legacy.models_source = CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE;
        legacy.catalog_hash = 1;
        let projected = project_capability(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            "claude_code",
            rig.ctx.catalog().get("claude_code"),
            None,
            Some("prof-legacy-short"),
            Some(&legacy),
            false,
        );
        assert_eq!(projected.models[0].short_name, "Haiku 5");

        rig.stop().await;
    }

    #[tokio::test]
    async fn startup_warmup_respects_concurrency_bound_and_never_creates_profiles() {
        let providers = [
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            AgentProvider::AGENT_PROVIDER_CODEX,
            AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
        ];
        let mut rig = TestRig::start_with_setup(&providers, true, |ctx| {
            Box::pin(async move {
                for (id, prov) in [
                    ("p-claude", AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
                    ("p-codex", AgentProvider::AGENT_PROVIDER_CODEX),
                    ("p-agy", AgentProvider::AGENT_PROVIDER_ANTIGRAVITY),
                ] {
                    let dir = ctx.data_dir.join("profiles").join(id);
                    tokio::fs::create_dir_all(&dir).await.unwrap();
                    ctx.sqlite
                        .upsert_profile(
                            &AccountProfile {
                                profile_id: id.to_owned(),
                                cluster_id: "local".to_owned(),
                                name: "default".to_owned(),
                                provider: prov.into(),
                                isolated_config_dir: dir.to_string_lossy().into_owned(),
                                ..Default::default()
                            },
                            0,
                        )
                        .await
                        .unwrap();
                }
            })
        })
        .await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while rig.probe.calls() < 3 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(rig.probe.calls(), 3);
        assert!(rig.probe.max_active() <= MAX_CONCURRENT_CAPABILITY_PROBES);

        // List returns one row per catalog entry (5 built-ins, no synthetic custom row).
        let listed = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::List { reply: r },
            None,
        )
        .await
        .unwrap();
        assert_eq!(listed.len(), 5);
        assert_eq!(rig.ctx.sqlite.list_profiles(None).await.unwrap().len(), 3);

        let _ = &mut rig.events_rx;
        rig.stop().await;
    }

    #[tokio::test]
    async fn hydrates_legacy_persisted_capabilities_from_redb_on_start() {
        let mut rig =
            TestRig::start_with_setup(&[AgentProvider::AGENT_PROVIDER_CODEX], false, |ctx| {
                Box::pin(async move {
                    let dir = ctx.data_dir.join("profiles").join("p-hydrated");
                    tokio::fs::create_dir_all(&dir).await.unwrap();
                    ctx.sqlite
                        .upsert_profile(
                            &AccountProfile {
                                profile_id: "p-hydrated".to_owned(),
                                cluster_id: "local".to_owned(),
                                name: "default".to_owned(),
                                provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
                                isolated_config_dir: dir.to_string_lossy().into_owned(),
                                ..Default::default()
                            },
                            0,
                        )
                        .await
                        .unwrap();

                    // Simulate a legacy pre-ADR-0010 row with empty provider_id.
                    let mut env = CachedCapabilityEnvelopeV1::new(
                        AgentProvider::AGENT_PROVIDER_CODEX,
                        "p-hydrated",
                        RuntimeKind::RUNTIME_KIND_HOST,
                    );
                    env.provider_id.clear();
                    env.models = vec![model("persisted-m", "Persisted", vec![], "")];
                    env.default_model_id = "persisted-m".to_owned();
                    env.models_source = CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE;
                    env.binary_fingerprint = "bin-codex-v1".to_owned();
                    env.auth_fingerprint = "auth-v1".to_owned();
                    env.fetched_unix_ms = 999_000;
                    env.generation = 3;
                    env.recompute_catalog_hash();
                    ctx.hot.put_capability_cache(&env).await.unwrap();
                })
            })
            .await;

        let got = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
                provider_id: None,
                profile_id: None,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(got.len(), 1);
        assert!(!got[0].in_flight);
        assert_eq!(got[0].provider_id, "codex");
        assert_eq!(got[0].profile_id, "p-hydrated");
        assert_eq!(got[0].models[0].id, "persisted-m");
        assert_eq!(got[0].source, "cli_probe");
        assert_eq!(rig.probe.calls(), 0);

        let _ = &mut rig.events_rx;
        rig.stop().await;
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises independent caching, probing, and invalidation for two custom agents sharing one CUSTOM profile"
    )]
    async fn two_custom_agents_on_one_custom_profile_are_independent() {
        let mut catalog = AgentCatalog::builtin_default();
        add_custom_entry(&mut catalog, "alpha", "Alpha Agent");
        add_custom_entry(&mut catalog, "beta", "Beta Agent");

        let mut rig =
            TestRig::start_with_catalog(catalog, &[], false, |_| Box::pin(async {})).await;
        rig.env.set_installed(
            "custom:alpha",
            ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE,
            "fp-alpha-1",
        );
        rig.env.set_installed(
            "custom:beta",
            ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE,
            "fp-beta-1",
        );
        // Sync detection before seeding the profile so Refresh triggers the probes.
        call_infallible_sync(&rig.registry).await;
        let profile = rig
            .seed_profile(
                "prof-custom",
                "default",
                AgentProvider::AGENT_PROVIDER_CUSTOM,
            )
            .await;

        rig.probe.push_outcome(CapabilityProbeOutcome {
            models: vec![model("alpha-m", "Alpha Model", vec![], "")],
            default_model_id: "alpha-m".to_owned(),
            source: CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE,
            ..Default::default()
        });
        rig.probe.push_outcome(CapabilityProbeOutcome {
            models: vec![model("beta-m", "Beta Model", vec![], "")],
            default_model_id: "beta-m".to_owned(),
            source: CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE,
            ..Default::default()
        });

        let refreshed = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CUSTOM),
                provider_id: None,
                profile_id: Some(profile.profile_id.clone()),
                force: false,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(refreshed.len(), 2);
        assert!(refreshed.iter().all(|c| c.in_flight));

        let _ = rig.next_capability_event().await;
        let _ = rig.next_capability_event().await;

        let alpha = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: None,
                provider_id: Some("custom:alpha".to_owned()),
                profile_id: Some(profile.profile_id.clone()),
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(alpha.len(), 1);
        assert_eq!(alpha[0].provider_id, "custom:alpha");
        assert_eq!(alpha[0].display_name, "Alpha Agent");
        assert_eq!(alpha[0].models[0].id, "alpha-m");

        let beta = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: None,
                provider_id: Some("custom:beta".to_owned()),
                profile_id: Some(profile.profile_id.clone()),
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(beta.len(), 1);
        assert_eq!(beta[0].provider_id, "custom:beta");
        assert_eq!(beta[0].display_name, "Beta Agent");
        assert_eq!(beta[0].models[0].id, "beta-m");

        // RecordLiveCapabilities also works for custom:* agents.
        rig.registry
            .cast(CapabilityRegistryMsg::RecordLiveCapabilities {
                profile_id: profile.profile_id.clone(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                provider_id: "custom:alpha".to_owned(),
                runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
                is_scratch: true,
                initial_handshake: true,
                outcome: CapabilityProbeOutcome {
                    models: vec![model("alpha-live", "Alpha Live", vec![], "")],
                    default_model_id: "alpha-live".to_owned(),
                    source: CapabilitySource::CAPABILITY_SOURCE_ACP_LIVE,
                    ..Default::default()
                },
            })
            .unwrap();
        let live = rig.next_capability_event().await;
        assert_eq!(live.provider_id, "custom:alpha");
        assert_eq!(live.models[0].id, "alpha-live");

        // Beta remains untouched.
        let beta_after = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: None,
                provider_id: Some("custom:beta".to_owned()),
                profile_id: Some(profile.profile_id.clone()),
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(beta_after[0].models[0].id, "beta-m");

        rig.stop().await;
    }

    #[tokio::test]
    async fn runner_never_enqueues_probe_and_catalog_change_after_install_triggers_reprobe() {
        let mut rig = TestRig::start(&[], false).await;
        let profile = rig
            .seed_profile(
                "prof-claude",
                "default",
                AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            )
            .await;

        // Configure Claude Code as Tier 4 RUNNER.
        rig.env.set_installed(
            "claude_code",
            ResolutionSource::RESOLUTION_SOURCE_RUNNER,
            "runner|npm:claude|fp1|cfg=0",
        );
        call_infallible_sync(&rig.registry).await;

        // Even with force = true, RUNNER on ACP-only claude_code must NOT enqueue a probe.
        let rows = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: None,
                provider_id: Some("claude_code".to_owned()),
                profile_id: Some(profile.profile_id.clone()),
                force: true,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].in_flight);
        assert_eq!(
            rows[0].resolution_source.as_known(),
            Some(ResolutionSource::RESOLUTION_SOURCE_RUNNER)
        );
        assert_eq!(
            rows[0].source_kind.as_known(),
            Some(CapabilitySource::CAPABILITY_SOURCE_NONE)
        );
        assert_ne!(rows[0].install_hint, "");
        assert_eq!(rig.probe.calls(), 0);

        // Now simulate Tier 3 adapter installation -> fingerprint & source change -> catalog watch
        // fires CatalogChanged -> registry enqueues probe automatically!
        rig.probe.push_outcome(CapabilityProbeOutcome {
            models: vec![model("claude-tier3", "Claude Tier 3", vec![], "")],
            default_model_id: "claude-tier3".to_owned(),
            source: CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE,
            ..Default::default()
        });
        rig.env.set_installed(
            "claude_code",
            ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE,
            "registry_cache|npm:claude|fp2|cfg=0",
        );
        let mut next_catalog = (*rig.ctx.catalog()).clone();
        next_catalog.catalog_generation += 1;
        rig.catalog_tx.send_replace(Arc::new(next_catalog));

        let updated = rig.next_capability_event().await;
        assert_eq!(updated.provider_id, "claude_code");
        assert_eq!(updated.models[0].id, "claude-tier3");
        assert_eq!(
            updated.resolution_source.as_known(),
            Some(ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE)
        );
        assert_eq!(rig.probe.calls(), 1);
        assert!(rig.probe.recorded_requests()[0].acp_entrypoint.is_some());

        rig.stop().await;
    }

    async fn call_infallible_sync(registry: &ActorRef<CapabilityRegistryMsg>) {
        crate::context::call_infallible(
            registry,
            |reply| CapabilityRegistryMsg::SyncCatalog { reply },
            None,
        )
        .await
        .unwrap();
    }

    #[test]
    fn auth_fingerprint_ignores_codex_config_toml_tracks_custom_agent_dir_and_never_leaks_secrets()
    {
        let dir = tempfile::tempdir().unwrap();
        let mut profile = AccountProfile {
            profile_id: "p-auth".to_owned(),
            cluster_id: "local".to_owned(),
            name: "default".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
            isolated_config_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        let fp_empty = compute_auth_fingerprint(&profile, "codex");

        std::fs::write(
            dir.path().join("config.toml"),
            "cli_auth_credentials_store = \"file\"\n",
        )
        .unwrap();
        assert_eq!(compute_auth_fingerprint(&profile, "codex"), fp_empty);

        std::fs::write(dir.path().join("auth.json"), b"{\"token\":\"abc\"}").unwrap();
        let fp_with_auth = compute_auth_fingerprint(&profile, "codex");
        assert_ne!(fp_with_auth, fp_empty);

        let secret = "sk-super-secret-value-12345";
        profile
            .extra_env
            .insert("OPENAI_API_KEY".to_owned(), secret.to_owned());
        let fp_with_env = compute_auth_fingerprint(&profile, "codex");
        assert_ne!(fp_with_env, fp_with_auth);
        assert!(!fp_with_env.contains(secret));

        // Non-built-in agents track `<isolated_config_dir>/agents/<provider_slug>/` (incl. data/ and home/).
        let custom_dir = tempfile::tempdir().unwrap();
        let custom_profile = AccountProfile {
            profile_id: "p-custom".to_owned(),
            cluster_id: "local".to_owned(),
            name: "default".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
            isolated_config_dir: custom_dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        let fp_before = compute_auth_fingerprint(&custom_profile, "custom:my-agent");
        let home_dir = custom_dir.path().join("agents/custom-my-agent/home");
        std::fs::create_dir_all(&home_dir).unwrap();
        std::fs::write(home_dir.join("credentials.json"), b"{\"ok\":true}").unwrap();
        let fp_after = compute_auth_fingerprint(&custom_profile, "custom:my-agent");
        assert_ne!(fp_after, fp_before);
        // Another custom agent on the same CUSTOM profile is unaffected.
        assert_eq!(
            compute_auth_fingerprint(&custom_profile, "custom:other"),
            fp_before
        );
    }
}
