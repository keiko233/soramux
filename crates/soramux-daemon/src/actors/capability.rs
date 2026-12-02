//! `CapabilityRegistryActor`: profile- and runtime-scoped dynamic agent capability cache,
//! background probing, single-flight coalescing, CAS merging, and change-only event publishing
//! (docs/architecture/agent-capability-discovery.md §4–§5, ADR 0009).
//!
//! Read operations (`List`, `Get`) never spawn subprocesses; `Refresh` enqueues background probes
//! and returns immediately with `in_flight = true` for queued entries. Completion updates `redb`
//! (`capabilities_cache_v1`) and broadcasts `DaemonEvent.capability_updated` via `EventBusActor`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::agent::{
    AcpCatalogSettings, AgentCatalog, DEFAULT_AGENTS, ResolvedAcpEntrypoint, builtin_provider_id,
    default_spec,
};
use soramux_core::capability::{
    CachedCapabilityEnvelopeV1, CapabilityCacheStore, CapabilityMergeContext,
    CapabilityProbeOutcome, CasMergeResult, is_in_backoff, is_stale, is_within_refresh_floor,
    merge_capability_outcome, merge_capability_outcome_cas, source_legacy_str,
};
use soramux_core::proto::{
    AccountProfile, AgentCapability, AgentProvider, CapabilitySource, DetectedAgent, RuntimeKind,
};
use soramux_core::storage::AccountStore as _;
use soramux_runtime::capability::{CapabilityProbe, CapabilityProbeError, CapabilityProbeRequest};
use soramux_storage::StorageError;
use tokio::sync::Semaphore;

use crate::actors::account::{AccountQuotaMsg, CREDENTIAL_ENV_KEYS};
use crate::context::{SharedCtx, call, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Maximum number of concurrent background capability probes (spec §4.2).
pub const MAX_CONCURRENT_CAPABILITY_PROBES: usize = 2;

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

/// Injectable host environment for wall-clock time, binary detection, and fingerprinting.
///
/// Production uses [`SystemCapabilityHostEnv`]; unit tests inject a deterministic fake clock
/// and fingerprints without sleeping or mutating `PATH`.
pub trait CapabilityHostEnv: Send + Sync + fmt::Debug {
    /// Current Unix timestamp in milliseconds.
    fn now_ms(&self) -> i64;

    /// Scans `PATH` for built-in agents and computes their host binary fingerprints.
    fn detect_agents_and_fingerprints(
        &self,
    ) -> (Vec<DetectedAgent>, HashMap<AgentProvider, String>);

    /// Re-stats the cached host binary path(s) for `provider` without re-scanning `PATH`.
    fn binary_fingerprint(&self, provider: AgentProvider) -> String;

    /// Computes the profile auth fingerprint from auth artifacts and `extra_env`.
    fn auth_fingerprint(&self, profile: &AccountProfile) -> String;
}

/// Production [`CapabilityHostEnv`] backed by `jiff`, `PATH` detection, and filesystem `stat`.
#[derive(Debug, Default)]
pub struct SystemCapabilityHostEnv {
    resolved_paths: Mutex<HashMap<AgentProvider, Vec<PathBuf>>>,
}

impl SystemCapabilityHostEnv {
    /// Creates a new system host environment.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl CapabilityHostEnv for SystemCapabilityHostEnv {
    fn now_ms(&self) -> i64 {
        now_ms()
    }

    fn detect_agents_and_fingerprints(
        &self,
    ) -> (Vec<DetectedAgent>, HashMap<AgentProvider, String>) {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let pathext = std::env::var_os("PATHEXT");
        let detected = soramux_runtime::host::detect_agents_in(&path, pathext.as_deref());
        let mut fingerprints = HashMap::with_capacity(DEFAULT_AGENTS.len());
        let mut resolved = HashMap::with_capacity(DEFAULT_AGENTS.len());

        for spec in DEFAULT_AGENTS {
            let mut programs = Vec::new();
            if let Some(p) = spec.acp_command.and_then(|argv| argv.first().copied()) {
                programs.push(p);
            }
            if let Some(p) = spec.tui_command.and_then(|argv| argv.first().copied())
                && !programs.contains(&p)
            {
                programs.push(p);
            }
            let paths: Vec<PathBuf> = programs
                .into_iter()
                .filter_map(|prog| {
                    soramux_runtime::host::find_on_path(prog, &path, pathext.as_deref())
                })
                .collect();
            let fp = fingerprint_paths(&paths);
            fingerprints.insert(spec.provider, fp);
            resolved.insert(spec.provider, paths);
        }

        if let Ok(mut guard) = self.resolved_paths.lock() {
            *guard = resolved;
        }
        (detected, fingerprints)
    }

    fn binary_fingerprint(&self, provider: AgentProvider) -> String {
        let paths = self
            .resolved_paths
            .lock()
            .ok()
            .and_then(|guard| guard.get(&provider).cloned())
            .unwrap_or_default();
        fingerprint_paths(&paths)
    }

    fn auth_fingerprint(&self, profile: &AccountProfile) -> String {
        compute_auth_fingerprint(profile)
    }
}

/// Computes `<canonical_path>:<file_size>:<mtime_ns>` for each resolved binary path, joined by `;`.
fn fingerprint_paths(paths: &[PathBuf]) -> String {
    let mut parts = Vec::with_capacity(paths.len());
    for path in paths {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        let Ok(meta) = std::fs::metadata(&canonical) else {
            continue;
        };
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| jiff::Timestamp::try_from(t).ok())
            .map_or(0, jiff::Timestamp::as_nanosecond);
        parts.push(format!("{}:{}:{mtime_ns}", canonical.display(), meta.len()));
    }
    parts.join(";")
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

/// Computes a deterministic auth fingerprint from known auth files and `extra_env` (never exposing
/// raw secret values, spec §4.2).
#[must_use]
pub fn compute_auth_fingerprint(profile: &AccountProfile) -> String {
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
    /// Lists capabilities for all built-in providers (using existing default profiles) plus
    /// `CUSTOM`. Never spawns subprocesses synchronously.
    List {
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<AgentCapability>>>,
    },
    /// Returns cached capabilities filtered by optional `provider` and/or `profile_id`
    /// (empty `profile_id` resolves the existing `"default"` profile without creating one).
    Get {
        /// Optional provider filter (`None` or `UNSPECIFIED` = all providers).
        provider: Option<AgentProvider>,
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
        /// Optional profile UUID (`None` or empty = existing default profile).
        profile_id: Option<String>,
        /// Bypass soft TTL (subject to the 15 s floor and failure backoff unless fingerprints
        /// changed).
        force: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<AgentCapability>>>,
    },
    /// Records live capabilities observed on a running ACP `SessionActor` (spec §3.1, §5).
    RecordLiveCapabilities {
        /// Resolved profile UUID.
        profile_id: String,
        /// Session provider.
        provider: AgentProvider,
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
    /// Internal: runs bounded startup warm-up over existing profiles without blocking `pre_start`.
    RunStartupWarmup,
    /// Internal: applies the result of a completed background probe with generation CAS.
    ProbeCompleted {
        /// Resolved profile UUID.
        profile_id: String,
        /// Probed provider.
        provider: AgentProvider,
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
    /// Injectable clock, PATH detector, and fingerprinter.
    pub env: Arc<dyn CapabilityHostEnv>,
    /// Whether `pre_start` should schedule automatic startup warm-up over existing profiles.
    pub warmup_on_start: bool,
}

impl CapabilityRegistryArgs {
    /// Builds production arguments backed by `ctx.hot` and [`SystemCapabilityHostEnv`].
    #[must_use]
    pub fn production(ctx: SharedCtx, probe: Arc<dyn CapabilityProbe>) -> Self {
        let cache: Arc<dyn DynCapabilityCacheStore> = Arc::new(ctx.hot.clone());
        Self {
            ctx,
            cache,
            probe,
            env: Arc::new(SystemCapabilityHostEnv::new()),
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
    entries: HashMap<(String, RuntimeKind), CachedCapabilityEnvelopeV1>,
    detected_agents: Vec<DetectedAgent>,
    binary_fingerprints: HashMap<AgentProvider, String>,
    /// Active single-flight probes keyed by `(profile_id, runtime_kind)`.
    /// Value is `true` once any client has observed `in_flight = true` for this probe.
    in_flight: HashMap<(String, RuntimeKind), bool>,
    /// Keys whose probe returned `UnsupportedProvider` / `UnsupportedRuntime` / `NotInstalled`;
    /// suppresses repeated automatic probes until fingerprints change or a forced refresh runs.
    unsupported_keys: HashSet<(String, RuntimeKind)>,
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

/// Temporary Slice C bridge until Slice D wires `AgentCatalogActor` into `CapabilityRegistryActor`.
///
/// Resolves built-in Tier 2 `PATH` entrypoints only (`auto_runner_fallback = false`) so existing
/// daemon probes keep their pre-ADR-0010 behavior while `HostCapabilityProbe` itself remains pure
/// spec §3.6.2 (no legacy `PATH` lookup inside `HostCapabilityProbe`).
///
/// TODO(adr-0010-slice-d): remove once `CapabilityRegistryActor` resolves against `ctx.catalog()`.
fn legacy_resolve_path_acp_entrypoint_for_slice_d(
    provider: AgentProvider,
    data_dir: &Path,
) -> Option<ResolvedAcpEntrypoint> {
    let provider_id = builtin_provider_id(provider)?;
    let catalog = AgentCatalog::builtin_default();
    let entry = catalog.get(provider_id)?;
    let settings = AcpCatalogSettings {
        auto_runner_fallback: false,
        ..Default::default()
    };
    let env = soramux_runtime::resolver::ResolverEnv::from_system(data_dir.to_path_buf());
    let resolution = soramux_runtime::resolver::resolve_acp_entrypoint(
        entry,
        &settings,
        RuntimeKind::RUNTIME_KIND_HOST,
        &env,
    );
    soramux_runtime::resolver::probe_entrypoint_for_resolution(&resolution)
}

fn normalize_provider(provider: Option<AgentProvider>) -> Option<AgentProvider> {
    provider.filter(|p| *p != AgentProvider::AGENT_PROVIDER_UNSPECIFIED)
}

fn normalize_profile_id(profile_id: Option<String>) -> Option<String> {
    profile_id.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn custom_capability(profile_id: Option<&str>) -> AgentCapability {
    AgentCapability {
        provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
        display_name: "Custom command".to_owned(),
        acp_available: false,
        pty_available: true,
        source: source_legacy_str(CapabilitySource::CAPABILITY_SOURCE_NONE).to_owned(),
        profile_id: profile_id.unwrap_or_default().to_owned(),
        source_kind: CapabilitySource::CAPABILITY_SOURCE_NONE.into(),
        ..Default::default()
    }
}

fn project_capability(
    provider: AgentProvider,
    detected: Option<&DetectedAgent>,
    profile_id: Option<&str>,
    envelope: Option<&CachedCapabilityEnvelopeV1>,
    in_flight: bool,
) -> AgentCapability {
    if provider == AgentProvider::AGENT_PROVIDER_CUSTOM {
        return custom_capability(profile_id);
    }

    let display_name = default_spec(provider)
        .map_or("Unknown", |s| s.display_name)
        .to_owned();
    let acp_available = detected.is_some_and(|d| d.acp_available);
    let pty_available = detected.is_some_and(|d| d.pty_available);
    let acp_command = detected.map_or_else(String::new, |d| d.acp_command.clone());
    let version = detected.map_or_else(String::new, |d| d.version.clone());

    if let Some(env) = envelope {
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
            models: env.models.clone(),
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
    fn detected_for(&self, provider: AgentProvider) -> Option<&DetectedAgent> {
        self.detected_agents
            .iter()
            .find(|d| d.provider.as_known() == Some(provider))
    }

    fn is_installed(&self, provider: AgentProvider) -> bool {
        self.detected_for(provider)
            .is_some_and(|d| d.acp_available || d.pty_available)
    }

    async fn refresh_detection(&mut self) {
        let env = Arc::clone(&self.env);
        match tokio::task::spawn_blocking(move || env.detect_agents_and_fingerprints()).await {
            Ok((detected, fingerprints)) => {
                self.detected_agents = detected;
                self.binary_fingerprints = fingerprints;
            }
            Err(error) => {
                tracing::warn!(%error, "capability agent detection task failed");
            }
        }
    }

    async fn current_fingerprints(&mut self, profile: &AccountProfile) -> (String, String) {
        let provider = profile
            .provider
            .as_known()
            .unwrap_or(AgentProvider::AGENT_PROVIDER_UNSPECIFIED);
        let env = Arc::clone(&self.env);
        let profile_clone = profile.clone();
        match tokio::task::spawn_blocking(move || {
            (
                env.binary_fingerprint(provider),
                env.auth_fingerprint(&profile_clone),
            )
        })
        .await
        {
            Ok((bin_fp, auth_fp)) => {
                self.binary_fingerprints.insert(provider, bin_fp.clone());
                (bin_fp, auth_fp)
            }
            Err(error) => {
                tracing::warn!(%error, "fingerprint task failed");
                (
                    self.binary_fingerprints
                        .get(&provider)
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
        profile_id: Option<String>,
    ) -> DaemonResult<Vec<(AgentProvider, Option<AccountProfile>)>> {
        let provider = normalize_provider(provider);
        let profile_id = normalize_profile_id(profile_id);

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
            return Ok(vec![(prof_provider, Some(profile))]);
        }

        if let Some(req_provider) = provider {
            if req_provider == AgentProvider::AGENT_PROVIDER_CUSTOM {
                return Ok(vec![(AgentProvider::AGENT_PROVIDER_CUSTOM, None)]);
            }
            let profile = self.find_default_profile(req_provider).await?;
            return Ok(vec![(req_provider, profile)]);
        }

        let mut targets = Vec::with_capacity(DEFAULT_AGENTS.len() + 1);
        for spec in DEFAULT_AGENTS {
            let profile = self.find_default_profile(spec.provider).await?;
            targets.push((spec.provider, profile));
        }
        targets.push((AgentProvider::AGENT_PROVIDER_CUSTOM, None));
        Ok(targets)
    }

    /// Evaluates whether a probe should be spawned for `(profile, HOST)` and enqueues it without
    /// waiting. Returns whether the key is currently in flight after the check.
    #[allow(
        clippy::too_many_arguments,
        reason = "probe scheduling inputs are distinct and explicit"
    )]
    fn maybe_enqueue_probe(
        &mut self,
        myself: &ActorRef<CapabilityRegistryMsg>,
        profile: &AccountProfile,
        provider: AgentProvider,
        cur_bin_fp: String,
        cur_auth_fp: String,
        force: bool,
        observed_by_client: bool,
        allow_auto_probe_on_miss: bool,
    ) -> bool {
        if provider == AgentProvider::AGENT_PROVIDER_CUSTOM
            || provider == AgentProvider::AGENT_PROVIDER_UNSPECIFIED
            || !self.is_installed(provider)
            || self.ctx.shutdown.is_cancelled()
        {
            return false;
        }

        let key = (profile.profile_id.clone(), RuntimeKind::RUNTIME_KIND_HOST);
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

        let provider_id = builtin_provider_id(provider).unwrap_or_default().to_owned();
        let acp_entrypoint =
            legacy_resolve_path_acp_entrypoint_for_slice_d(provider, &self.ctx.data_dir);
        let request = CapabilityProbeRequest {
            provider,
            provider_id,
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
            override_env: BTreeMap::new(),
            node_bin_dir: None,
            provider_slug: None,
            config_dir_env: None,
        };
        let probe = Arc::clone(&self.probe);
        let semaphore = Arc::clone(&self.probe_semaphore);
        let shutdown = self.ctx.shutdown.clone();
        let actor = myself.clone();
        let profile_id = profile.profile_id.clone();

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
        profile_id: Option<String>,
    ) -> DaemonResult<Vec<AgentCapability>> {
        let targets = self.resolve_targets(provider, profile_id).await?;
        let mut out = Vec::with_capacity(targets.len());

        for (prov, opt_profile) in targets {
            let in_flight = if let Some(profile) = opt_profile.as_ref() {
                if prov != AgentProvider::AGENT_PROVIDER_CUSTOM && self.is_installed(prov) {
                    let (cur_bin_fp, cur_auth_fp) = self.current_fingerprints(profile).await;
                    self.maybe_enqueue_probe(
                        myself,
                        profile,
                        prov,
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
                self.entries
                    .get(&(p.profile_id.clone(), RuntimeKind::RUNTIME_KIND_HOST))
            });
            let detected = self.detected_for(prov);
            out.push(project_capability(
                prov,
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
        profile_id: Option<String>,
        force: bool,
    ) -> DaemonResult<Vec<AgentCapability>> {
        let targets = self.resolve_targets(provider, profile_id).await?;
        self.refresh_detection().await;

        let mut out = Vec::with_capacity(targets.len());
        for (prov, opt_profile) in targets {
            let in_flight = if let Some(profile) = opt_profile.as_ref() {
                if prov != AgentProvider::AGENT_PROVIDER_CUSTOM && self.is_installed(prov) {
                    let (cur_bin_fp, cur_auth_fp) = self.current_fingerprints(profile).await;
                    self.maybe_enqueue_probe(
                        myself,
                        profile,
                        prov,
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
                self.entries
                    .get(&(p.profile_id.clone(), RuntimeKind::RUNTIME_KIND_HOST))
            });
            let detected = self.detected_for(prov);
            out.push(project_capability(
                prov,
                detected,
                opt_profile.as_ref().map(|p| p.profile_id.as_str()),
                envelope,
                in_flight,
            ));
        }

        Ok(out)
    }

    async fn record_live(
        &mut self,
        profile_id: String,
        provider: AgentProvider,
        runtime_kind: RuntimeKind,
        is_scratch: bool,
        initial_handshake: bool,
        outcome: CapabilityProbeOutcome,
    ) {
        if profile_id.is_empty()
            || matches!(
                provider,
                AgentProvider::AGENT_PROVIDER_UNSPECIFIED | AgentProvider::AGENT_PROVIDER_CUSTOM
            )
        {
            return;
        }

        let (binary_fingerprint, auth_fingerprint) =
            match self.ctx.sqlite.get_profile(&profile_id).await {
                Ok(Some(profile)) => {
                    let (bin_fp, auth_fp) = self.current_fingerprints(&profile).await;
                    if runtime_kind == RuntimeKind::RUNTIME_KIND_HOST {
                        (bin_fp, auth_fp)
                    } else {
                        (String::new(), auth_fp)
                    }
                }
                Ok(None) | Err(_) => (
                    if runtime_kind == RuntimeKind::RUNTIME_KIND_HOST {
                        self.binary_fingerprints
                            .get(&provider)
                            .cloned()
                            .unwrap_or_default()
                    } else {
                        String::new()
                    },
                    String::new(),
                ),
            };

        let key = (profile_id.clone(), runtime_kind);
        let existing = self.entries.get(&key).cloned().unwrap_or_else(|| {
            CachedCapabilityEnvelopeV1::new(provider, &profile_id, runtime_kind)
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
                    ?runtime_kind,
                    %error,
                    "failed to persist live capability update"
                );
            }
            let in_flight = self.in_flight.contains_key(&key);
            let cap = project_capability(
                provider,
                self.detected_for(provider),
                Some(&profile_id),
                Some(&merged.envelope),
                in_flight,
            );
            self.ctx.publish(cap.into());
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "mirrors ProbeCompleted message fields directly"
    )]
    async fn handle_probe_completed(
        &mut self,
        profile_id: String,
        provider: AgentProvider,
        runtime_kind: RuntimeKind,
        expected_generation: u64,
        binary_fingerprint: String,
        auth_fingerprint: String,
        force_replace: bool,
        result: Result<CapabilityProbeOutcome, CapabilityProbeError>,
    ) {
        let key = (profile_id.clone(), runtime_kind);
        let was_observed = self.in_flight.remove(&key).unwrap_or(false);
        let existing = self.entries.get(&key).cloned().unwrap_or_else(|| {
            CachedCapabilityEnvelopeV1::new(provider, &profile_id, runtime_kind)
        });

        let outcome = match result {
            Ok(outcome) => outcome,
            Err(
                CapabilityProbeError::UnsupportedProvider(_)
                | CapabilityProbeError::UnsupportedRuntime(_)
                | CapabilityProbeError::NotInstalled { .. },
            ) => {
                self.unsupported_keys.insert(key);
                if was_observed {
                    let cap = project_capability(
                        provider,
                        self.detected_for(provider),
                        Some(&profile_id),
                        self.entries.get(&(profile_id.clone(), runtime_kind)),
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
                    ?provider,
                    expected,
                    actual,
                    "discarding stale capability probe result after generation advance"
                );
                if was_observed {
                    let cap = project_capability(
                        provider,
                        self.detected_for(provider),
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
                        ?runtime_kind,
                        %error,
                        "failed to persist probed capability envelope"
                    );
                }
                if merged.changed || was_observed {
                    let cap = project_capability(
                        provider,
                        self.detected_for(provider),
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
                reply: r,
            },
            None,
        )
        .await
        {
            Ok(profiles) => profiles,
            Err(error) => {
                tracing::debug!(%error, "skipping capability startup warm-up: failed to list profiles");
                return;
            }
        };

        for profile in profiles {
            let Some(provider) = profile.provider.as_known() else {
                continue;
            };
            if matches!(
                provider,
                AgentProvider::AGENT_PROVIDER_UNSPECIFIED | AgentProvider::AGENT_PROVIDER_CUSTOM
            ) || !self.is_installed(provider)
            {
                continue;
            }
            let (cur_bin_fp, cur_auth_fp) = self.current_fingerprints(&profile).await;
            let _ = self.maybe_enqueue_probe(
                myself,
                &profile,
                provider,
                cur_bin_fp,
                cur_auth_fp,
                false,
                false,
                true,
            );
        }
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
                for env in list {
                    entries.insert((env.profile_id.clone(), env.runtime_kind), env);
                }
            }
            Err(error) => {
                tracing::warn!(%error, "failed to hydrate capabilities cache from redb; starting empty");
            }
        }

        let env_for_detect = Arc::clone(&args.env);
        let (detected_agents, binary_fingerprints) =
            tokio::task::spawn_blocking(move || env_for_detect.detect_agents_and_fingerprints())
                .await
                .unwrap_or_else(|_| (Vec::new(), HashMap::new()));

        let state = CapabilityRegistryState {
            ctx: args.ctx,
            cache: args.cache,
            probe: args.probe,
            env: args.env,
            entries,
            detected_agents,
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
                let result = state.read_capabilities(&myself, None, None).await;
                reply(port, result);
            }
            CapabilityRegistryMsg::Get {
                provider,
                profile_id,
                reply: port,
            } => {
                let result = state.read_capabilities(&myself, provider, profile_id).await;
                reply(port, result);
            }
            CapabilityRegistryMsg::Refresh {
                provider,
                profile_id,
                force,
                reply: port,
            } => {
                let result = state
                    .refresh_capabilities(&myself, provider, profile_id, force)
                    .await;
                reply(port, result);
            }
            CapabilityRegistryMsg::RecordLiveCapabilities {
                profile_id,
                provider,
                runtime_kind,
                is_scratch,
                initial_handshake,
                outcome,
            } => {
                state
                    .record_live(
                        profile_id,
                        provider,
                        runtime_kind,
                        is_scratch,
                        initial_handshake,
                        outcome,
                    )
                    .await;
            }
            CapabilityRegistryMsg::RunStartupWarmup => {
                state.run_startup_warmup(&myself).await;
            }
            CapabilityRegistryMsg::ProbeCompleted {
                profile_id,
                provider,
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
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
    use std::time::Duration;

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
    use tokio::sync::{Notify, mpsc};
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

    #[derive(Debug)]
    struct FakeHostEnv {
        now: AtomicI64,
        installed: Mutex<HashSet<AgentProvider>>,
        binary_fps: Mutex<HashMap<AgentProvider, String>>,
        auth_fps: Mutex<HashMap<String, String>>,
    }

    impl FakeHostEnv {
        fn new(now_ms: i64, providers: &[AgentProvider]) -> Self {
            let mut installed = HashSet::new();
            let mut binary_fps = HashMap::new();
            for &p in providers {
                installed.insert(p);
                binary_fps.insert(p, format!("bin-{p:?}-v1"));
            }
            Self {
                now: AtomicI64::new(now_ms),
                installed: Mutex::new(installed),
                binary_fps: Mutex::new(binary_fps),
                auth_fps: Mutex::new(HashMap::new()),
            }
        }

        fn set_now(&self, now_ms: i64) {
            self.now.store(now_ms, Ordering::SeqCst);
        }

        fn set_binary_fp(&self, provider: AgentProvider, fp: &str) {
            self.binary_fps
                .lock()
                .unwrap()
                .insert(provider, fp.to_owned());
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

        fn detect_agents_and_fingerprints(
            &self,
        ) -> (Vec<DetectedAgent>, HashMap<AgentProvider, String>) {
            let installed = self.installed.lock().unwrap().clone();
            let fps = self.binary_fps.lock().unwrap().clone();
            let detected = DEFAULT_AGENTS
                .iter()
                .map(|spec| {
                    let present = installed.contains(&spec.provider);
                    DetectedAgent {
                        provider: spec.provider.into(),
                        acp_available: present && spec.acp_command.is_some(),
                        pty_available: present && spec.tui_command.is_some(),
                        acp_command: if present {
                            spec.acp_command.map_or_default(|c| c.join(" "))
                        } else {
                            String::new()
                        },
                        ..Default::default()
                    }
                })
                .collect();
            (detected, fps)
        }

        fn binary_fingerprint(&self, provider: AgentProvider) -> String {
            self.binary_fps
                .lock()
                .unwrap()
                .get(&provider)
                .cloned()
                .unwrap_or_default()
        }

        fn auth_fingerprint(&self, profile: &AccountProfile) -> String {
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
    }

    impl CapabilityProbe for ScriptedProbe {
        fn probe(&self, request: CapabilityProbeRequest) -> ProbeFuture<'_> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let now_active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(now_active, Ordering::SeqCst);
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
        env: Arc<FakeHostEnv>,
        probe: Arc<ScriptedProbe>,
        registry: ActorRef<CapabilityRegistryMsg>,
        event_bus: ActorRef<EventBusMsg>,
        account_actor: ActorRef<AccountQuotaMsg>,
        events_rx: mpsc::Receiver<DaemonEvent>,
    }

    async fn build_test_ctx(dir: &TempDir) -> SharedCtx {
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
        let (_catalog_tx, catalog_rx) =
            tokio::sync::watch::channel(Arc::new(AgentCatalog::builtin_default()));
        Arc::new(Ctx {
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
                advertise_url: None,
                pairing_token: None,
                probe_interval: Duration::from_secs(30),
            },
            catalog_rx,
        })
    }

    impl TestRig {
        async fn start(providers: &[AgentProvider], warmup_on_start: bool) -> Self {
            Self::start_with_setup(providers, warmup_on_start, |_| Box::pin(async {})).await
        }

        async fn start_with_setup<F>(
            providers: &[AgentProvider],
            warmup_on_start: bool,
            setup: F,
        ) -> Self
        where
            F: FnOnce(SharedCtx) -> Pin<Box<dyn Future<Output = ()> + Send>>,
        {
            let dir = tempfile::tempdir().unwrap();
            let ctx = build_test_ctx(&dir).await;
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

        // Refresh returns immediately with in_flight = true while probe is still blocked.
        let first = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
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
        assert_eq!(
            first[0].source_kind,
            CapabilitySource::CAPABILITY_SOURCE_NONE
        );

        // Second concurrent Refresh coalesces (single-flight: still only 1 probe invocation).
        let second = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
                profile_id: Some(profile.profile_id.clone()),
                force: true,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert!(second[0].in_flight);

        // Wait until the probe is actually running, then release it.
        if rig.probe.calls() == 0 {
            started.notified().await;
        }
        assert_eq!(rig.probe.calls(), 1);
        release.notify_waiters();

        // Completion publishes DaemonEvent.capability_updated with in_flight = false.
        let updated = rig.next_capability_event().await;
        assert!(!updated.in_flight);
        assert_eq!(updated.profile_id, profile.profile_id);
        assert_eq!(
            updated.source_kind,
            CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE
        );
        assert_eq!(updated.source, "cli_probe");
        assert_eq!(updated.models.len(), 1);
        assert_eq!(updated.models[0].id, "gpt-5.3-codex");
        assert_eq!(updated.models[0].supported_efforts.len(), 2);
        assert_eq!(updated.default_model_id, "gpt-5.3-codex");

        // Cache hit: Get returns immediately without re-probing.
        let cached = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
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

        // Within 15 s forced-refresh floor: force = true does not spawn a second probe.
        rig.env.set_now(1_000_000 + CAPABILITY_REFRESH_FLOOR_MS - 1);
        let floored = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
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

        // Binary upgrade invalidates cache even before TTL or 15 s floor.
        rig.env
            .set_binary_fp(AgentProvider::AGENT_PROVIDER_CODEX, "bin-codex-v2");
        let after_bin = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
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

        // Auth change invalidates cache immediately too.
        rig.env.set_auth_fp(&profile.profile_id, "auth-v2");
        let after_auth = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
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

        let _ = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
                profile_id: Some(profile.profile_id.clone()),
                force: false,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        let failed = rig.next_capability_event().await;
        assert!(failed.auth_required);
        assert_eq!(failed.error_message, "please login");
        assert_eq!(rig.probe.calls(), 1);

        // During 30 s backoff window, Refresh does not re-probe.
        rig.env
            .set_now(1_000_000 + CAPABILITY_FAILURE_BACKOFF_INITIAL_MS - 1);
        let blocked = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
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

        // After backoff expires, Refresh probes and recovers.
        rig.env
            .set_now(1_000_000 + CAPABILITY_FAILURE_BACKOFF_INITIAL_MS);
        let recovered_req = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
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

        // CLI probe populates two models.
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

        // Live ACP session observes richer thought_level efforts for m2 without wiping m1 or
        // drifting default_model_id.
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

        // Sending the exact same live observation again must publish ZERO events (change-only).
        rig.registry
            .cast(CapabilityRegistryMsg::RecordLiveCapabilities {
                profile_id: profile.profile_id.clone(),
                provider: AgentProvider::AGENT_PROVIDER_CODEX,
                runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
                is_scratch: false,
                initial_handshake: false,
                outcome: live_outcome,
            })
            .unwrap();
        // Synchronize via a Get call so the cast above has been processed before checking events.
        let _ = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Get {
                provider: Some(AgentProvider::AGENT_PROVIDER_CODEX),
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

        // Start a slow probe at generation 0.
        let req = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider: Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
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

        // While the probe is in flight, a live ACP session records fresher capabilities
        // (advancing generation to 1).
        rig.registry
            .cast(CapabilityRegistryMsg::RecordLiveCapabilities {
                profile_id: profile.profile_id.clone(),
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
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

        // Now release the slow probe; CAS must reject it even though force_replace was true,
        // preserving "live-claude" and clearing in_flight.
        release.notify_waiters();
        let cleared_evt = rig.next_capability_event().await;
        assert!(!cleared_evt.in_flight);
        assert_eq!(cleared_evt.models[0].id, "live-claude");
        assert_eq!(cleared_evt.default_model_id, "live-claude");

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
                // Seed 3 existing profiles; OpenCode/Cursor have no profiles and must NOT be created.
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

        // Wait briefly for startup warm-up probes (falling back to UnsupportedProvider in
        // ScriptedProbe) to run.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while rig.probe.calls() < 3 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(rig.probe.calls(), 3);
        assert!(rig.probe.max_active() <= MAX_CONCURRENT_CAPABILITY_PROBES);

        // List still never creates missing profiles for OpenCode / Cursor.
        let listed = call(
            &rig.registry,
            |r| CapabilityRegistryMsg::List { reply: r },
            None,
        )
        .await
        .unwrap();
        assert!(listed.len() >= 6);
        assert_eq!(rig.ctx.sqlite.list_profiles(None).await.unwrap().len(), 3);

        // Drain any remaining state cleanly.
        let _ = &mut rig.events_rx;
        rig.stop().await;
    }

    #[tokio::test]
    async fn hydrates_persisted_capabilities_from_redb_on_start() {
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

                    let mut env = CachedCapabilityEnvelopeV1::new(
                        AgentProvider::AGENT_PROVIDER_CODEX,
                        "p-hydrated",
                        RuntimeKind::RUNTIME_KIND_HOST,
                    );
                    env.models = vec![model("persisted-m", "Persisted", vec![], "")];
                    env.default_model_id = "persisted-m".to_owned();
                    env.models_source = CapabilitySource::CAPABILITY_SOURCE_CLI_PROBE;
                    env.binary_fingerprint =
                        format!("bin-{:?}-v1", AgentProvider::AGENT_PROVIDER_CODEX);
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
                profile_id: None,
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(got.len(), 1);
        assert!(!got[0].in_flight);
        assert_eq!(got[0].profile_id, "p-hydrated");
        assert_eq!(got[0].models[0].id, "persisted-m");
        assert_eq!(got[0].source, "cli_probe");
        assert_eq!(rig.probe.calls(), 0);

        let _ = &mut rig.events_rx;
        rig.stop().await;
    }

    #[test]
    fn auth_fingerprint_ignores_codex_config_toml_and_never_leaks_env_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let mut profile = AccountProfile {
            profile_id: "p-auth".to_owned(),
            cluster_id: "local".to_owned(),
            name: "default".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
            isolated_config_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        let fp_empty = compute_auth_fingerprint(&profile);

        // Codex initial config.toml must not change the auth fingerprint.
        std::fs::write(
            dir.path().join("config.toml"),
            "cli_auth_credentials_store = \"file\"\n",
        )
        .unwrap();
        assert_eq!(compute_auth_fingerprint(&profile), fp_empty);

        // Creating auth.json invalidates the fingerprint.
        std::fs::write(dir.path().join("auth.json"), b"{\"token\":\"abc\"}").unwrap();
        let fp_with_auth = compute_auth_fingerprint(&profile);
        assert_ne!(fp_with_auth, fp_empty);

        // Adding a credential env var changes the fingerprint without containing the raw secret.
        let secret = "sk-super-secret-value-12345";
        profile
            .extra_env
            .insert("OPENAI_API_KEY".to_owned(), secret.to_owned());
        let fp_with_env = compute_auth_fingerprint(&profile);
        assert_ne!(fp_with_env, fp_with_auth);
        assert!(!fp_with_env.contains(secret));
        assert!(fp_with_env.contains("OPENAI_API_KEY"));
    }
}
