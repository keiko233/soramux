//! `AccountQuotaActor`: isolated account profiles, the throttled provider quota cache and
//! exponential 429 backoff (docs/SPEC.md §2.2, §5,
//! docs/architecture/actor-supervision.md, docs/architecture/t3code-ux-and-orchestration.md §3).
//!
//! Each profile owns `<data_dir>/profiles/<profile_id>`, injected as `CLAUDE_CONFIG_DIR`,
//! `CODEX_HOME`, `XDG_CONFIG_HOME` or `agy --gemini-dir/--app-data-dir` at spawn time.
//! Probes go through the injectable [`QuotaProbe`] abstraction so provider-specific probing
//! (and deterministic tests) never leaks into the actor's cache/backoff state machine.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use buffa::{EnumValue, Message as _, MessageField};
use futures::{StreamExt as _, stream};
use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::agent::{ProviderId, builtin_provider_id};
use soramux_core::capability::CapabilityCacheStore as _;
use soramux_core::ids::ProfileId;
use soramux_core::orchestration::{
    QUOTA_PROBE_FLOOR_MS, QuotaRefreshTrigger, quota_backoff_ms, quota_probe_due,
};
use soramux_core::proto::{
    AccountAuthState, AccountProfile, AccountStatus, AgentProvider, AgentTransport,
    ApplyProviderIntegrationRequest, CreateAccountProfileRequest, GetProviderIntegrationRequest,
    ImportLocalProvidersResponse, McpSurface, ProviderIntegrationStatus, QuotaSnapshot,
    QuotaWindow, ToolIntegrationMode, UpdateAccountProfileRequest, UsageSummaryResponse,
};
use soramux_core::runtime::{default_provider_home_rel_path, normalize_short_badge};
use soramux_core::storage::{
    AccountStatusCacheStore as _, AccountStore as _, QuotaCacheEntry, QuotaCacheStore as _,
    SessionStore as _, UsageStore as _,
};
use soramux_storage::{HotStore, SqliteStore};

use crate::context::{SharedCtx, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};
use crate::quota::CompositeQuotaProbe;

/// Directory (under the data dir) holding per-profile config dirs.
pub const PROFILES_DIR: &str = "profiles";
/// Local marker a provider hook may write to signal a rate limit without a probe.
pub const RATE_LIMIT_MARKER_FILE: &str = ".soramux-rate-limit.json";
/// Upper bound for a single binary `--version` probe.
pub const STATUS_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum number of concurrent status probes in [`AccountQuotaMsg::CheckAllStatuses`].
pub const STATUS_PROBE_CONCURRENCY: usize = 4;
/// How often the actor checks `auth_ready` profiles for a background probe.
pub const QUOTA_BACKGROUND_TICK: Duration = Duration::from_secs(60);
/// Maximum concurrent probes launched by one background tick.
pub const QUOTA_BACKGROUND_MAX_CONCURRENCY: usize = 2;

/// Outcome of one provider quota probe.
#[derive(Debug, Clone, PartialEq)]
pub enum QuotaProbeOutcome {
    /// The probe returned quota windows for the profile.
    Ok {
        /// Observed quota windows.
        windows: Vec<QuotaWindow>,
        /// Snapshot source (e.g. `"local-ledger"`, `"oauth_cached"`).
        source: String,
        /// Whether provider credentials were found.
        auth_ready: bool,
    },
    /// The provider answered HTTP 429 (or an equivalent rate-limit response).
    RateLimited {
        /// Server-provided retry delay, if any.
        retry_after_ms: Option<i64>,
        /// Human-readable failure message.
        message: String,
    },
    /// The probe could not produce a snapshot.
    Unavailable {
        /// Human-readable failure message.
        message: String,
        /// Whether provider credentials were found.
        auth_ready: bool,
    },
}

/// Async provider quota probe.
///
/// Implementations receive the profile plus the daemon's usage ledger so provider-specific
/// probes can combine remote quota endpoints with local observations.
pub trait QuotaProbe: Send + Sync {
    /// Probes `profile` at `now_unix_ms`, using `sqlite` for local usage aggregation.
    fn probe<'a>(
        &'a self,
        profile: &'a AccountProfile,
        sqlite: &'a SqliteStore,
        now_unix_ms: i64,
    ) -> Pin<Box<dyn Future<Output = QuotaProbeOutcome> + Send + 'a>>;
}

/// Async provider-instance status probe.
///
/// Implementations inspect the isolated config directory and `extra_env` only; they must never
/// return or log raw credential material. The default local implementation is intentionally
/// self-contained in the daemon so Slice B can land before the runtime-level prober.
pub trait AccountStatusProber: Send + Sync {
    /// Probes `profile` at `now_unix_ms`.
    fn probe<'a>(
        &'a self,
        profile: &'a AccountProfile,
        now_unix_ms: i64,
    ) -> Pin<Box<dyn Future<Output = AccountStatus> + Send + 'a>>;
}

/// One locally detected built-in provider instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedLocalProvider {
    /// Built-in provider.
    pub provider: AgentProvider,
    /// Canonical provider id.
    pub provider_id: String,
    /// Default profile display name.
    pub default_name: String,
    /// Existing host provider home, when present.
    pub provider_home_dir: Option<String>,
    /// Detected CLI executable, when present.
    pub executable_path: Option<String>,
}

/// Local built-in provider discovery used by startup bootstrap and `ImportLocalProviders`.
pub trait LocalProviderDiscoverer: Send + Sync {
    /// Returns built-in providers whose CLI is on `PATH` or whose default host dir exists.
    fn discover(&self) -> Vec<DetectedLocalProvider>;
}

/// Production discovery over the host `PATH` and standard provider home directories.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalProviderDiscovererImpl;

impl LocalProviderDiscoverer for LocalProviderDiscovererImpl {
    fn discover(&self) -> Vec<DetectedLocalProvider> {
        let home_dir = directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf());
        discover_local_providers(
            std::env::var_os("PATH").as_deref(),
            std::env::var_os("PATHEXT").as_deref(),
            home_dir.as_deref(),
        )
    }
}

/// Default local status probe.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalAccountStatusProber;

impl AccountStatusProber for LocalAccountStatusProber {
    fn probe<'a>(
        &'a self,
        profile: &'a AccountProfile,
        now_unix_ms: i64,
    ) -> Pin<Box<dyn Future<Output = AccountStatus> + Send + 'a>> {
        Box::pin(local_account_status(profile, now_unix_ms))
    }
}

/// Messages accepted by [`AccountQuotaActor`].
#[derive(Debug)]
pub enum AccountQuotaMsg {
    /// Create an isolated profile.
    CreateProfile {
        /// The request.
        request: CreateAccountProfileRequest,
        /// Reply with the stored profile.
        reply: RpcReplyPort<DaemonResult<AccountProfile>>,
    },
    /// Update an existing profile.
    UpdateProfile {
        /// The update request.
        request: UpdateAccountProfileRequest,
        /// Reply with the stored profile plus its cached status.
        reply: RpcReplyPort<DaemonResult<AccountProfile>>,
    },
    /// Return the profile named `default` for `provider`, creating it if missing.
    DefaultProfile {
        /// Provider.
        provider: AgentProvider,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<AccountProfile>>,
    },
    /// Return the existing profile named `default` for `provider` without creating rows or dirs.
    FindDefaultProfile {
        /// Provider.
        provider: AgentProvider,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Option<AccountProfile>>>,
    },
    /// Look up one profile by id without mutating state.
    GetProfile {
        /// Profile id.
        profile_id: String,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Option<AccountProfile>>>,
    },
    /// Delete a profile.
    DeleteProfile {
        /// Profile id.
        profile_id: String,
        /// Also remove `<data_dir>/profiles/<profile_id>`.
        wipe_config_dir: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// List profiles.
    ListProfiles {
        /// Optional provider filter.
        provider_filter: Option<AgentProvider>,
        /// Optional canonical provider id filter.
        provider_id_filter: Option<String>,
        /// Return only enabled profiles.
        enabled_only: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<AccountProfile>>>,
    },
    /// Probe (or serve the cached status of) one profile.
    CheckStatus {
        /// Profile id.
        profile_id: String,
        /// Bypass the cached status.
        force: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<AccountStatus>>,
    },
    /// Probe (or serve cached statuses for) several profiles with bounded concurrency.
    CheckAllStatuses {
        /// Profiles to check; empty means all profiles.
        profile_ids: Vec<String>,
        /// Bypass cached statuses.
        force: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<AccountStatus>>>,
    },
    /// Detect and import installed local built-in providers.
    ImportLocalProviders {
        /// Report detections without creating profiles.
        dry_run: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<ImportLocalProvidersResponse>>,
    },
    /// Cached snapshots (all profiles when `profile_ids` is empty).
    Snapshots {
        /// Profiles to read.
        profile_ids: Vec<String>,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<QuotaSnapshot>>>,
    },
    /// Probe (or serve the cache) for one profile.
    Refresh {
        /// Profile id.
        profile_id: String,
        /// Manual refresh (`true`) or panel-open passive refresh (`false`).
        force: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<QuotaSnapshot>>,
    },
    /// Refresh every selected profile using manual or passive semantics.
    RefreshAll {
        /// Manual refresh (`true`) or panel-open passive refresh (`false`).
        force: bool,
        /// Profiles to refresh; empty = every profile.
        profile_ids: Vec<String>,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<QuotaSnapshot>>>,
    },
    /// Store a passive quota observation collected elsewhere (e.g. Codex JSONL).
    RecordObservedQuota {
        /// Account profile.
        profile_id: String,
        /// Observed windows.
        windows: Vec<QuotaWindow>,
        /// Observation time (ms).
        observed_unix_ms: i64,
        /// Snapshot source (e.g. `"codex-jsonl"`).
        source: String,
    },
    /// Fire-and-forget post-turn refresh request.
    MaybeRefreshAfterTurn {
        /// Account profile.
        profile_id: String,
    },
    /// Background timer tick.
    BackgroundTick,
    /// Token/cost rollup.
    UsageSummary {
        /// Range start (ms).
        from_unix_ms: i64,
        /// Range end (ms); `0` = now.
        to_unix_ms: i64,
        /// Optional profile filter.
        profile_id: Option<::std::string::String>,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<UsageSummaryResponse>>,
    },
    /// `GetProviderIntegration` (operator-only).
    GetProviderIntegration {
        /// Request.
        request: GetProviderIntegrationRequest,
        /// Reply with the status snapshot.
        reply: RpcReplyPort<DaemonResult<ProviderIntegrationStatus>>,
    },
    /// `ApplyProviderIntegration` (operator-only).
    ApplyProviderIntegration {
        /// Request.
        request: ApplyProviderIntegrationRequest,
        /// Reply with the post-action status snapshot.
        reply: RpcReplyPort<DaemonResult<ProviderIntegrationStatus>>,
    },
}

/// The account/quota actor.
pub struct AccountQuotaActor {
    probe: Arc<dyn QuotaProbe>,
    status_prober: Arc<dyn AccountStatusProber>,
    discoverer: Arc<dyn LocalProviderDiscoverer>,
    background_enabled: bool,
}

impl AccountQuotaActor {
    /// Builds a test actor with the background ticker disabled.
    #[must_use]
    #[allow(
        dead_code,
        reason = "injectable probe constructor for tests and future provider probes"
    )]
    pub fn with_probe(probe: Arc<dyn QuotaProbe>) -> Self {
        Self {
            probe,
            status_prober: Arc::new(LocalAccountStatusProber),
            discoverer: Arc::new(LocalProviderDiscovererImpl),
            background_enabled: false,
        }
    }

    /// Builds an actor with explicit quota/status probes and local provider discovery.
    #[must_use]
    #[allow(
        dead_code,
        reason = "injectable dependency constructor for actor tests"
    )]
    pub fn with_test_dependencies(
        probe: Arc<dyn QuotaProbe>,
        status_prober: Arc<dyn AccountStatusProber>,
        discoverer: Arc<dyn LocalProviderDiscoverer>,
    ) -> Self {
        Self {
            probe,
            status_prober,
            discoverer,
            background_enabled: false,
        }
    }
}

impl Default for AccountQuotaActor {
    fn default() -> Self {
        Self {
            probe: Arc::new(CompositeQuotaProbe::production()),
            status_prober: Arc::new(LocalAccountStatusProber),
            discoverer: Arc::new(LocalProviderDiscovererImpl),
            background_enabled: true,
        }
    }
}

impl fmt::Debug for AccountQuotaActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountQuotaActor").finish_non_exhaustive()
    }
}

fn profiles_root(ctx: &SharedCtx) -> PathBuf {
    ctx.data_dir.join(PROFILES_DIR)
}

async fn create_private_dir(path: &Path) -> DaemonResult<()> {
    tokio::fs::create_dir_all(path).await.map_err(|e| {
        DaemonError::Internal(format!("create profile dir `{}`: {e}", path.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .await
            .map_err(|e| {
                DaemonError::Internal(format!("chmod profile dir `{}`: {e}", path.display()))
            })?;
    }
    Ok(())
}

fn expand_tilde(path: &str, home_dir: Option<&Path>) -> PathBuf {
    if path == "~" {
        return home_dir.map_or_else(|| PathBuf::from(path), Path::to_path_buf);
    }
    path.strip_prefix("~/")
        .and_then(|rest| home_dir.map(|home| home.join(rest)))
        .unwrap_or_else(|| PathBuf::from(path))
}

fn validate_profile_id(profile_id: &str) -> DaemonResult<()> {
    ProfileId::parse(profile_id)?;
    Ok(())
}

fn normalize_provider_id(raw: &str, provider: AgentProvider) -> DaemonResult<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        // Legacy custom profiles may omit `provider_id`; keep them valid and let
        // `resolve_profile_provider_id` fall back to their provider enum.
        return Ok(builtin_provider_id(provider).unwrap_or_default().to_owned());
    }
    let parsed = ProviderId::parse(raw)?;
    if parsed.is_terminal() {
        return Err(DaemonError::invalid(
            "terminal is not an account profile provider",
        ));
    }
    let canonical = parsed.as_canonical();
    if parsed.agent_provider() != provider {
        return Err(DaemonError::invalid(format!(
            "provider_id `{canonical}` does not belong to provider {provider:?}"
        )));
    }
    Ok(canonical)
}

fn validate_launch_path(field: &'static str, value: &str) -> DaemonResult<()> {
    if value.contains('\0') {
        return Err(DaemonError::invalid(format!(
            "{field} must not contain NUL bytes"
        )));
    }
    Ok(())
}

fn set_trimmed(target: &mut String, value: &str, field: &'static str) -> DaemonResult<()> {
    validate_launch_path(field, value)?;
    value.trim().clone_into(target);
    Ok(())
}

/// Whether a profile's `executable_path` may replace `argv[0]` of a resolved launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileExecutable {
    /// `argv[0]` is the provider's own CLI (TUI or native `<cli> acp`).
    Replaces,
    /// `argv[0]` is an adapter launcher (`node`, `npx`), a shell, or a custom command.
    Ignored,
}

/// Applies a profile's `executable_path` / `launch_args` to a resolved argv (ADR 0012 §4.2).
///
/// `executable_path` is the provider's own CLI binary: it replaces `argv[0]` only when
/// `policy` is [`ProfileExecutable::Replaces`], i.e. `argv[0]` is that CLI (TUI or native `<cli> acp`). Adapter
/// launchers such as `node <adapter>` or `npx` keep their own program, otherwise the CLI is
/// started instead of the adapter and exits at once ("ACP connection closed"). `launch_args`
/// are appended in order. NUL bytes are rejected because they cannot be passed to a child process.
pub fn apply_profile_launch(
    profile: Option<&AccountProfile>,
    argv: &mut Vec<String>,
    policy: ProfileExecutable,
) -> DaemonResult<()> {
    let Some(profile) = profile else {
        return Ok(());
    };
    let executable = profile.executable_path.trim();
    if !executable.is_empty() {
        validate_launch_path("executable_path", executable)?;
        if policy == ProfileExecutable::Replaces
            && let Some(first) = argv.first_mut()
        {
            executable.clone_into(first);
        }
    }
    for arg in &profile.launch_args {
        validate_launch_path("launch_args", arg)?;
        if !arg.trim().is_empty() {
            argv.push(arg.clone());
        }
    }
    Ok(())
}

pub(crate) fn ensure_profile_enabled(profile: &AccountProfile) -> DaemonResult<()> {
    if profile.enabled {
        Ok(())
    } else {
        Err(DaemonError::precondition("account profile is disabled"))
    }
}

async fn prepare_profile_dir(
    ctx: &SharedCtx,
    profile_id: &str,
    requested: &str,
) -> DaemonResult<PathBuf> {
    let dir = if requested.trim().is_empty() {
        profiles_root(ctx).join(profile_id)
    } else {
        expand_tilde(requested.trim(), ctx.home_dir.as_deref())
    };
    create_private_dir(&dir).await?;
    Ok(dir)
}

fn normalize_launch_args(args: Vec<String>) -> DaemonResult<Vec<String>> {
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        validate_launch_path("launch_args", &arg)?;
        let trimmed = arg.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

fn normalize_mode(mode: Option<ToolIntegrationMode>) -> EnumValue<ToolIntegrationMode> {
    mode.unwrap_or(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED)
        .into()
}

fn normalize_surface(surface: Option<McpSurface>) -> EnumValue<McpSurface> {
    surface
        .unwrap_or(McpSurface::MCP_SURFACE_UNSPECIFIED)
        .into()
}

/// Rejects an explicit active tool-integration mode on a Terminal-transport profile and
/// mode/surface preferences on a profile that has no provider (ADR 0015 §3.1-§3.2).
fn validate_profile_integration(
    ctx: &SharedCtx,
    provider_id: &str,
    mode: Option<ToolIntegrationMode>,
) -> DaemonResult<()> {
    let Some(mode) =
        mode.filter(|mode| !matches!(mode, ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED))
    else {
        return Ok(());
    };
    if provider_id.trim().is_empty() {
        return Err(DaemonError::invalid(
            "tool_integration_mode cannot be set on a profile without a provider",
        ));
    }
    if matches!(
        crate::integration::provider_transport(ctx, provider_id),
        AgentTransport::AGENT_TRANSPORT_TERMINAL
    ) && !matches!(mode, ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED)
    {
        return Err(DaemonError::invalid(
            "Terminal sessions only support DISABLED tool integration",
        ));
    }
    Ok(())
}

async fn sync_profile_home(
    provider: AgentProvider,
    isolated_config_dir: &Path,
    provider_home_dir: &str,
) -> DaemonResult<()> {
    let trimmed = provider_home_dir.trim();
    let provider_home = (!trimmed.is_empty()).then(|| Path::new(trimmed));
    soramux_runtime::profile_home::prepare_isolated_profile_dir(
        provider,
        isolated_config_dir,
        provider_home,
    )
    .await
    .map_err(|e| DaemonError::Internal(format!("prepare isolated profile dir: {e}")))
}

async fn create_profile(
    ctx: &SharedCtx,
    request: CreateAccountProfileRequest,
) -> DaemonResult<AccountProfile> {
    let provider = request
        .provider
        .as_known()
        .filter(|p| *p != AgentProvider::AGENT_PROVIDER_UNSPECIFIED)
        .ok_or_else(|| DaemonError::invalid("provider is required"))?;
    let name = request.name.trim().to_owned();
    if name.is_empty() {
        return Err(DaemonError::invalid("name is required"));
    }
    let existing = ctx.sqlite.list_profiles(Some(provider)).await?;
    if existing.iter().any(|p| p.name == name) {
        return Err(DaemonError::AlreadyExists(format!(
            "a {provider:?} profile named `{name}` already exists"
        )));
    }

    let provider_id = normalize_provider_id(&request.provider_id, provider)?;
    validate_profile_integration(ctx, &provider_id, request.tool_integration_mode.as_known())?;
    validate_launch_path("executable_path", &request.executable_path)?;
    validate_launch_path("provider_home_dir", &request.provider_home_dir)?;
    validate_launch_path("isolated_config_dir", &request.isolated_config_dir)?;
    for arg in &request.launch_args {
        validate_launch_path("launch_args", arg)?;
    }

    let profile_id = ProfileId::new().to_string();
    let lock = ctx.profile_fs_lock(&profile_id);
    let _guard = lock.lock().await;
    let dir = prepare_profile_dir(ctx, &profile_id, &request.isolated_config_dir).await?;
    sync_profile_home(provider, &dir, &request.provider_home_dir).await?;

    let now = now_ms();
    let profile = AccountProfile {
        profile_id,
        cluster_id: ctx.cluster.cluster_id.clone(),
        name,
        provider: provider.into(),
        isolated_config_dir: dir.to_string_lossy().into_owned(),
        extra_env: request.extra_env,
        auth_ready: false,
        created_unix_ms: now,
        short_badge: normalize_short_badge(&request.short_badge),
        provider_id,
        enabled: request.enabled.unwrap_or(true),
        usage_access_enabled: request.usage_access_enabled.unwrap_or(true),
        executable_path: request.executable_path.trim().to_owned(),
        provider_home_dir: request.provider_home_dir.trim().to_owned(),
        launch_args: request
            .launch_args
            .into_iter()
            .map(|arg| arg.trim().to_owned())
            .filter(|arg| !arg.is_empty())
            .collect(),
        tool_integration_mode: normalize_mode(request.tool_integration_mode.as_known()),
        mcp_surface: normalize_surface(request.mcp_surface.as_known()),
        status: MessageField::none(),
        ..Default::default()
    };
    ctx.sqlite.upsert_profile(&profile, now).await?;
    tracing::info!(profile_id = %profile.profile_id, ?provider, "created account profile");
    Ok(profile)
}

async fn update_profile(
    ctx: &SharedCtx,
    request: UpdateAccountProfileRequest,
) -> DaemonResult<AccountProfile> {
    validate_profile_id(&request.profile_id)?;
    let lock = ctx.profile_fs_lock(&request.profile_id);
    let _guard = lock.lock().await;
    let mut profile = ctx
        .sqlite
        .get_profile(&request.profile_id)
        .await?
        .ok_or_else(|| {
            DaemonError::not_found(format!("profile `{}` not found", request.profile_id))
        })?;
    let provider = profile
        .provider
        .as_known()
        .filter(|p| *p != AgentProvider::AGENT_PROVIDER_UNSPECIFIED)
        .ok_or_else(|| DaemonError::invalid("profile has no provider"))?;
    let previous = profile.clone();
    apply_profile_update(ctx, &mut profile, provider, request).await?;
    persist_updated_profile(ctx, &mut profile, &previous).await
}

async fn apply_profile_update(
    ctx: &SharedCtx,
    profile: &mut AccountProfile,
    provider: AgentProvider,
    request: UpdateAccountProfileRequest,
) -> DaemonResult<()> {
    if let Some(name) = request.name {
        let name = name.trim().to_owned();
        if name.is_empty() {
            return Err(DaemonError::invalid("name must not be empty"));
        }
        if name != profile.name {
            let existing = ctx.sqlite.list_profiles(Some(provider)).await?;
            if existing
                .iter()
                .any(|p| p.profile_id != profile.profile_id && p.name == name)
            {
                return Err(DaemonError::AlreadyExists(format!(
                    "a {provider:?} profile named `{name}` already exists"
                )));
            }
        }
        profile.name = name;
    }
    if let Some(short_badge) = request.short_badge {
        profile.short_badge = normalize_short_badge(&short_badge);
    }

    let previous_isolated = profile.isolated_config_dir.clone();
    let previous_home = profile.provider_home_dir.clone();
    if let Some(enabled) = request.enabled {
        profile.enabled = enabled;
    }
    if let Some(usage_access_enabled) = request.usage_access_enabled {
        profile.usage_access_enabled = usage_access_enabled;
    }
    if let Some(executable_path) = request.executable_path {
        set_trimmed(
            &mut profile.executable_path,
            &executable_path,
            "executable_path",
        )?;
    }
    if let Some(provider_home_dir) = request.provider_home_dir {
        set_trimmed(
            &mut profile.provider_home_dir,
            &provider_home_dir,
            "provider_home_dir",
        )?;
    }
    if let Some(isolated_config_dir) = request.isolated_config_dir {
        validate_launch_path("isolated_config_dir", &isolated_config_dir)?;
        let dir = prepare_profile_dir(ctx, &profile.profile_id, &isolated_config_dir).await?;
        profile.isolated_config_dir = dir.to_string_lossy().into_owned();
    }
    if previous_isolated != profile.isolated_config_dir
        || previous_home != profile.provider_home_dir
    {
        sync_profile_home(
            provider,
            Path::new(&profile.isolated_config_dir),
            &profile.provider_home_dir,
        )
        .await?;
    }
    if request.replace_launch_args {
        profile.launch_args = normalize_launch_args(request.launch_args)?;
    }
    if request.replace_extra_env {
        profile.extra_env = request.extra_env;
    }
    if let Some(mode) = request.tool_integration_mode {
        validate_profile_integration(
            ctx,
            &crate::integration::profile_provider_id(profile),
            mode.as_known(),
        )?;
        profile.tool_integration_mode = normalize_mode(mode.as_known());
    }
    if let Some(surface) = request.mcp_surface {
        profile.mcp_surface = normalize_surface(surface.as_known());
    }
    Ok(())
}

async fn persist_updated_profile(
    ctx: &SharedCtx,
    profile: &mut AccountProfile,
    previous: &AccountProfile,
) -> DaemonResult<AccountProfile> {
    let now = now_ms();
    ctx.sqlite.upsert_profile(profile, now).await?;
    let status_invalidated = previous.enabled != profile.enabled
        || previous.isolated_config_dir != profile.isolated_config_dir
        || previous.provider_home_dir != profile.provider_home_dir
        || previous.executable_path != profile.executable_path
        || previous.launch_args != profile.launch_args
        || previous.extra_env != profile.extra_env
        || previous.tool_integration_mode != profile.tool_integration_mode
        || previous.mcp_surface != profile.mcp_surface;
    if status_invalidated {
        ctx.hot.delete_account_status(&profile.profile_id).await?;
    }
    attach_cached_status(ctx, &mut *profile).await?;
    tracing::info!(profile_id = %profile.profile_id, "updated account profile");
    Ok(profile.clone())
}

async fn find_default_profile(
    sqlite: &SqliteStore,
    provider: AgentProvider,
) -> DaemonResult<Option<AccountProfile>> {
    Ok(sqlite
        .list_profiles(Some(provider))
        .await?
        .into_iter()
        .find(|p| p.name == "default"))
}

async fn default_profile(ctx: &SharedCtx, provider: AgentProvider) -> DaemonResult<AccountProfile> {
    if let Some(found) = find_default_profile(&ctx.sqlite, provider).await? {
        return Ok(found);
    }
    create_profile(
        ctx,
        CreateAccountProfileRequest {
            name: "default".to_owned(),
            provider: provider.into(),
            ..Default::default()
        },
    )
    .await
}

async fn delete_profile_stores(
    sqlite: &SqliteStore,
    hot: &HotStore,
    profile_id: &str,
) -> DaemonResult<AccountProfile> {
    let profile = sqlite
        .get_profile(profile_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("profile `{profile_id}` not found")))?;
    let referenced = sqlite
        .list_sessions(false, true)
        .await?
        .iter()
        .any(|s| s.profile_id == profile_id);
    if referenced {
        return Err(DaemonError::precondition(
            "profile is used by running sessions; stop them first",
        ));
    }
    sqlite.delete_profile(profile_id).await?;
    hot.delete_quota_cache(profile_id).await?;
    hot.delete_capabilities_cache_for_profile(profile_id)
        .await?;
    hot.delete_account_status(profile_id).await?;
    Ok(profile)
}

async fn delete_profile(ctx: &SharedCtx, profile_id: &str, wipe: bool) -> DaemonResult<()> {
    validate_profile_id(profile_id)?;
    let lock = ctx.profile_fs_lock(profile_id);
    let _guard = lock.lock().await;
    let profile = delete_profile_stores(&ctx.sqlite, &ctx.hot, profile_id).await?;
    if wipe {
        let dir = PathBuf::from(&profile.isolated_config_dir);
        // Only ever delete directories the daemon created under `<data_dir>/profiles/`.
        if dir.parent() == Some(profiles_root(ctx).as_path()) {
            match tokio::fs::remove_dir_all(&dir).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(DaemonError::Internal(format!(
                        "wipe profile dir `{}`: {e}",
                        dir.display()
                    )));
                }
            }
        } else {
            tracing::warn!(dir = %dir.display(), "refusing to wipe a profile dir outside the data dir");
        }
    }
    Ok(())
}

fn decode_snapshot(entry: &QuotaCacheEntry) -> DaemonResult<QuotaSnapshot> {
    let mut snapshot = QuotaSnapshot::decode_from_slice(&entry.encoded_snapshot)
        .map_err(|e| DaemonError::Internal(format!("corrupt quota cache entry: {e}")))?;
    snapshot.next_allowed_probe_unix_ms = if entry.next_allowed_probe_unix_ms > 0 {
        entry.next_allowed_probe_unix_ms
    } else if snapshot.fetched_unix_ms > 0 {
        snapshot
            .fetched_unix_ms
            .saturating_add(QUOTA_PROBE_FLOOR_MS)
    } else {
        0
    };
    Ok(snapshot)
}

fn snapshot_payload_changed(previous: &QuotaSnapshot, next: &QuotaSnapshot) -> bool {
    let mut previous = previous.clone();
    previous.fetched_unix_ms = 0;
    previous.next_allowed_probe_unix_ms = 0;
    let mut next = next.clone();
    next.fetched_unix_ms = 0;
    next.next_allowed_probe_unix_ms = 0;
    previous != next
}

fn decode_account_status(encoded: &[u8]) -> DaemonResult<AccountStatus> {
    AccountStatus::decode_from_slice(encoded)
        .map_err(|e| DaemonError::Internal(format!("corrupt account status cache entry: {e}")))
}

async fn attach_cached_status(ctx: &SharedCtx, profile: &mut AccountProfile) -> DaemonResult<()> {
    profile.status = match ctx
        .hot
        .get_account_status_bytes(&profile.profile_id)
        .await?
    {
        Some(encoded) => MessageField::some(decode_account_status(&encoded)?),
        None => MessageField::none(),
    };
    Ok(())
}

async fn attach_cached_statuses(
    ctx: &SharedCtx,
    mut profiles: Vec<AccountProfile>,
) -> DaemonResult<Vec<AccountProfile>> {
    for profile in &mut profiles {
        attach_cached_status(ctx, profile).await?;
    }
    Ok(profiles)
}

async fn list_profiles(
    ctx: &SharedCtx,
    provider_filter: Option<AgentProvider>,
    provider_id_filter: Option<&str>,
    enabled_only: bool,
) -> DaemonResult<Vec<AccountProfile>> {
    let mut profiles = ctx.sqlite.list_profiles(provider_filter).await?;
    if let Some(provider_id) = provider_id_filter
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let provider_id = ProviderId::parse(provider_id)?.as_canonical();
        profiles.retain(|profile| {
            soramux_core::runtime::resolve_profile_provider_id(profile) == provider_id
        });
    }
    if enabled_only {
        profiles.retain(|profile| profile.enabled);
    }
    attach_cached_statuses(ctx, profiles).await
}

fn auth_state_is_authenticated(status: &AccountStatus) -> bool {
    matches!(
        status.auth_state.as_known(),
        Some(AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED)
    )
}

async fn persist_account_status(
    sqlite: &SqliteStore,
    hot: &HotStore,
    profile: &AccountProfile,
    status: &AccountStatus,
    now_unix_ms: i64,
) -> DaemonResult<()> {
    hot.put_account_status_bytes(&profile.profile_id, &status.encode_to_vec())
        .await?;
    update_auth_ready(
        sqlite,
        profile,
        auth_state_is_authenticated(status),
        now_unix_ms,
    )
    .await
}

async fn check_status(
    ctx: &SharedCtx,
    prober: &dyn AccountStatusProber,
    profile_id: &str,
    force: bool,
) -> DaemonResult<AccountStatus> {
    validate_profile_id(profile_id)?;
    let profile = ctx
        .sqlite
        .get_profile(profile_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("profile `{profile_id}` not found")))?;
    if !force && let Some(encoded) = ctx.hot.get_account_status_bytes(profile_id).await? {
        return decode_account_status(&encoded);
    }
    let now = now_ms();
    let status = prober.probe(&profile, now).await;
    persist_account_status(&ctx.sqlite, &ctx.hot, &profile, &status, now).await?;
    ctx.publish(status.clone().into());
    Ok(status)
}

async fn check_all_statuses(
    ctx: &SharedCtx,
    prober: &dyn AccountStatusProber,
    profile_ids: Vec<String>,
    force: bool,
) -> DaemonResult<Vec<AccountStatus>> {
    let ids = if profile_ids.is_empty() {
        ctx.sqlite
            .list_profiles(None)
            .await?
            .into_iter()
            .map(|profile| profile.profile_id)
            .collect::<Vec<_>>()
    } else {
        for profile_id in &profile_ids {
            validate_profile_id(profile_id)?;
        }
        profile_ids
    };
    let results = stream::iter(ids)
        .map(|profile_id| async move { check_status(ctx, prober, &profile_id, force).await })
        .buffered(STATUS_PROBE_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
    results.into_iter().collect()
}

fn find_env<'a>(env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.trim().is_empty())
}

fn status_base(
    profile: &AccountProfile,
    auth_state: AccountAuthState,
    now_unix_ms: i64,
) -> AccountStatus {
    AccountStatus {
        profile_id: profile.profile_id.clone(),
        auth_state: auth_state.into(),
        last_checked_unix_ms: now_unix_ms,
        ..Default::default()
    }
}

fn decode_jwt_claims(token: &str) -> Option<serde_json::Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = [URL_SAFE_NO_PAD, URL_SAFE, STANDARD_NO_PAD, STANDARD]
        .into_iter()
        .find_map(|engine| engine.decode(payload.trim()).ok())?;
    serde_json::from_slice(&bytes).ok()
}

fn jwt_identity_and_tier(claims: &serde_json::Value) -> (String, String) {
    let email = claims
        .get("email")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let plan = claims
        .pointer("/https:~1~1api.openai.com~1auth/chatgpt_plan_type")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            claims
                .pointer("/https://api.openai.com/auth")
                .and_then(|auth| auth.get("chatgpt_plan_type"))
                .and_then(serde_json::Value::as_str)
        })
        .unwrap_or_default();
    let tier = if plan.is_empty() {
        String::new()
    } else {
        format!("ChatGPT {} Subscription", title_case(plan))
    };
    (email, tier)
}

fn title_case(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn codex_status_from_auth(
    profile: &AccountProfile,
    auth_json: &serde_json::Value,
    now_unix_ms: i64,
) -> AccountStatus {
    let mut status = status_base(
        profile,
        AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED,
        now_unix_ms,
    );
    "oauth".clone_into(&mut status.auth_source);
    let tokens = auth_json.get("tokens").unwrap_or(auth_json);
    let id_token = tokens
        .get("id_token")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            auth_json
                .get("id_token")
                .and_then(serde_json::Value::as_str)
        });
    if let Some(claims) = id_token.and_then(decode_jwt_claims) {
        let (email, tier) = jwt_identity_and_tier(&claims);
        status.identity_label = email;
        status.subscription_tier = tier;
    }
    if status.identity_label.is_empty() {
        tokens
            .get("email")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .clone_into(&mut status.identity_label);
    }
    if status.subscription_tier.is_empty() {
        auth_json
            .pointer("/tokens/account/plan_type")
            .and_then(serde_json::Value::as_str)
            .map_or_else(String::new, title_case)
            .clone_into(&mut status.subscription_tier);
    }
    status
}

async fn read_json(path: &Path) -> Option<serde_json::Value> {
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

async fn binary_version(profile: &AccountProfile) -> (String, String) {
    let executable = if profile.executable_path.trim().is_empty() {
        match profile.provider.as_known() {
            Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE) => "claude",
            Some(AgentProvider::AGENT_PROVIDER_CODEX) => "codex",
            Some(AgentProvider::AGENT_PROVIDER_ANTIGRAVITY) => "agy",
            Some(AgentProvider::AGENT_PROVIDER_OPENCODE) => "opencode",
            Some(AgentProvider::AGENT_PROVIDER_CURSOR) => "cursor-agent",
            _ => return (String::new(), String::new()),
        }
    } else {
        profile.executable_path.trim()
    };
    let executable = executable.to_owned();
    let mut command = tokio::process::Command::new(&executable);
    command
        .arg("--version")
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    match tokio::time::timeout(STATUS_PROBE_TIMEOUT, command.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let version = stdout
                .lines()
                .chain(stderr.lines())
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or_default()
                .to_owned();
            (version, String::new())
        }
        Ok(Ok(output)) => (
            String::new(),
            format!("`{executable} --version` exited with {}", output.status),
        ),
        Ok(Err(error)) => (
            String::new(),
            format!("run `{executable} --version`: {error}"),
        ),
        Err(_) => (String::new(), format!("`{executable} --version` timed out")),
    }
}

async fn local_account_status(profile: &AccountProfile, now_unix_ms: i64) -> AccountStatus {
    if !profile.enabled {
        return status_base(
            profile,
            AccountAuthState::ACCOUNT_AUTH_STATE_DISABLED,
            now_unix_ms,
        );
    }
    let (binary_version, version_error) = binary_version(profile).await;
    let mut status = local_auth_status(profile, now_unix_ms).await;
    status.binary_version = binary_version;
    if !version_error.is_empty() && status.error_message.is_empty() {
        status.error_message = version_error;
    }
    status
}

#[expect(
    clippy::too_many_lines,
    reason = "one exhaustive provider auth-artifact matrix kept together for auditability"
)]
async fn local_auth_status(profile: &AccountProfile, now_unix_ms: i64) -> AccountStatus {
    let provider = profile.provider.as_known().unwrap_or_default();
    let dir = PathBuf::from(&profile.isolated_config_dir);
    let env = profile
        .extra_env
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<BTreeMap<_, _>>();
    let mut status = status_base(
        profile,
        AccountAuthState::ACCOUNT_AUTH_STATE_UNAUTHENTICATED,
        now_unix_ms,
    );

    let credential_env = match provider {
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => {
            find_env(&env, "ANTHROPIC_API_KEY").or_else(|| find_env(&env, "ANTHROPIC_AUTH_TOKEN"))
        }
        AgentProvider::AGENT_PROVIDER_CODEX => {
            find_env(&env, "OPENAI_API_KEY").or_else(|| find_env(&env, "CODEX_API_KEY"))
        }
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => {
            find_env(&env, "GEMINI_API_KEY").or_else(|| find_env(&env, "GOOGLE_API_KEY"))
        }
        AgentProvider::AGENT_PROVIDER_OPENCODE => find_env(&env, "OPENCODE_API_KEY"),
        AgentProvider::AGENT_PROVIDER_CURSOR => find_env(&env, "CURSOR_API_KEY"),
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => {
            CREDENTIAL_ENV_KEYS
                .iter()
                .find_map(|key| find_env(&env, key))
        }
    };
    if credential_env.is_some() {
        status.auth_state = AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED.into();
        "api_key".clone_into(&mut status.auth_source);
        "API Key".clone_into(&mut status.subscription_tier);
        "API Key".clone_into(&mut status.identity_label);
        return status;
    }

    match provider {
        AgentProvider::AGENT_PROVIDER_CODEX => {
            // Only auth.json (or an API-key env var) counts as authenticated; a freshly created
            // profile with only config.toml must stay unauthenticated (ADR 0012 §4.1, §5).
            if let Some(auth) = read_json(&dir.join("auth.json")).await {
                return codex_status_from_auth(profile, &auth, now_unix_ms);
            }
        }
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE => {
            // Prefer the CLI (`claude auth status --json`): it knows the email and plan even when
            // the login lives outside the profile directory.
            match soramux_runtime::provider_status::probe_claude_cli_auth(profile).await {
                Some(cli) if cli.logged_in => {
                    status.auth_state = AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED.into();
                    "oauth".clone_into(&mut status.auth_source);
                    status.identity_label = cli.email;
                    if !cli.subscription_type.is_empty() {
                        status.subscription_tier =
                            format!("Claude {} Subscription", title_case(&cli.subscription_type));
                    }
                    return status;
                }
                Some(_) => return status,
                None => {}
            }
            if let Some(creds) = read_json(&dir.join(".credentials.json"))
                .await
                .or(read_json(&dir.join(".claude.json")).await)
            {
                status.auth_state = AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED.into();
                "oauth".clone_into(&mut status.auth_source);
                creds
                    .pointer("/oauthAccount/emailAddress")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .clone_into(&mut status.identity_label);
                creds
                    .pointer("/claudeAiOauth/subscriptionType")
                    .and_then(serde_json::Value::as_str)
                    .or_else(|| {
                        creds
                            .pointer("/claudeAiOauth/rateLimitTier")
                            .and_then(serde_json::Value::as_str)
                    })
                    .map_or_else(String::new, |tier| {
                        format!("Claude {} Subscription", title_case(tier))
                    })
                    .clone_into(&mut status.subscription_tier);
                return status;
            }
        }
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY => {
            // The login lives in the OS keyring: ask the CLI first, files only as a fallback.
            match soramux_runtime::provider_status::probe_antigravity_cli_auth(profile).await {
                Some(cli) if cli.logged_in => {
                    status.auth_state = AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED.into();
                    "cli".clone_into(&mut status.auth_source);
                    status.identity_label = cli.email;
                    status.subscription_tier =
                        soramux_runtime::provider_status::probe_antigravity_tier(profile)
                            .await
                            .unwrap_or_else(|| "Google account".to_owned());
                    return status;
                }
                Some(_) => return status,
                None => {}
            }
            if let Some(creds) = read_json(&dir.join(".gemini/google_accounts.json"))
                .await
                .or(read_json(&dir.join(".gemini/oauth_creds.json")).await)
                .or(read_json(&dir.join("antigravity-cli/credentials.json")).await)
            {
                status.auth_state = AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED.into();
                "oauth".clone_into(&mut status.auth_source);
                creds
                    .get("email")
                    .or_else(|| creds.get("account"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .clone_into(&mut status.identity_label);
                "Google account".clone_into(&mut status.subscription_tier);
                return status;
            }
        }
        AgentProvider::AGENT_PROVIDER_OPENCODE | AgentProvider::AGENT_PROVIDER_CURSOR => {
            if read_json(&dir.join("auth.json")).await.is_some() {
                status.auth_state = AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED.into();
                "cli_auth".clone_into(&mut status.auth_source);
                return status;
            }
        }
        AgentProvider::AGENT_PROVIDER_CUSTOM | AgentProvider::AGENT_PROVIDER_UNSPECIFIED => {
            if crate::quota::any_entry(
                &dir,
                &[".credentials.json", "auth.json", "credentials.json"],
                false,
            )
            .await
            {
                status.auth_state = AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED.into();
                "cli_auth".clone_into(&mut status.auth_source);
                return status;
            }
        }
    }

    match tokio::fs::metadata(&dir).await {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            status.auth_state = AccountAuthState::ACCOUNT_AUTH_STATE_ERROR.into();
            status.error_message = format!("profile path `{}` is not a directory", dir.display());
        }
        Err(error) => {
            status.auth_state = AccountAuthState::ACCOUNT_AUTH_STATE_ERROR.into();
            status.error_message = format!("profile dir `{}`: {error}", dir.display());
        }
    }
    status
}

const LOCAL_PROVIDERS: [(AgentProvider, &str, &str, &str); 5] = [
    (
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
        "claude_code",
        "Claude",
        "claude",
    ),
    (
        AgentProvider::AGENT_PROVIDER_CODEX,
        "codex",
        "Codex",
        "codex",
    ),
    (
        AgentProvider::AGENT_PROVIDER_ANTIGRAVITY,
        "antigravity",
        "Antigravity",
        "agy",
    ),
    (
        AgentProvider::AGENT_PROVIDER_OPENCODE,
        "opencode",
        "OpenCode",
        "opencode",
    ),
    (
        AgentProvider::AGENT_PROVIDER_CURSOR,
        "cursor",
        "Cursor",
        "cursor-agent",
    ),
];

fn discover_local_providers(
    path: Option<&std::ffi::OsStr>,
    pathext: Option<&std::ffi::OsStr>,
    home_dir: Option<&Path>,
) -> Vec<DetectedLocalProvider> {
    let mut detected = Vec::new();
    for (provider, provider_id, display_name, executable) in LOCAL_PROVIDERS {
        let executable_path = path
            .and_then(|path| soramux_runtime::host::find_on_path(executable, path, pathext))
            .map(|path| path.to_string_lossy().into_owned());
        let provider_home_dir = home_dir.and_then(|home| {
            default_provider_home_rel_path(provider).and_then(|rel| {
                let dir = home.join(rel);
                dir.is_dir().then(|| dir.to_string_lossy().into_owned())
            })
        });
        if executable_path.is_some() || provider_home_dir.is_some() {
            detected.push(DetectedLocalProvider {
                provider,
                provider_id: provider_id.to_owned(),
                default_name: display_name.to_owned(),
                provider_home_dir,
                executable_path,
            });
        }
    }
    detected
}

pub(crate) async fn import_local_providers(
    ctx: &SharedCtx,
    discoverer: &dyn LocalProviderDiscoverer,
    dry_run: bool,
) -> DaemonResult<ImportLocalProvidersResponse> {
    let detected = discoverer.discover();
    let existing = ctx.sqlite.list_profiles(None).await?;
    let mut existing_ids = existing
        .iter()
        .map(soramux_core::runtime::resolve_profile_provider_id)
        .collect::<HashSet<_>>();
    let mut imported = Vec::new();
    let mut skipped_provider_ids = Vec::new();
    for provider in detected {
        if existing_ids.contains(&provider.provider_id) {
            skipped_provider_ids.push(provider.provider_id);
            continue;
        }
        if dry_run {
            let profile_id = ProfileId::new().to_string();
            imported.push(AccountProfile {
                profile_id,
                cluster_id: ctx.cluster.cluster_id.clone(),
                name: provider.default_name,
                provider: provider.provider.into(),
                isolated_config_dir: String::new(),
                provider_id: provider.provider_id,
                enabled: true,
                usage_access_enabled: true,
                provider_home_dir: provider.provider_home_dir.unwrap_or_default(),
                executable_path: provider.executable_path.unwrap_or_default(),
                ..Default::default()
            });
            continue;
        }
        let profile = create_profile(
            ctx,
            CreateAccountProfileRequest {
                name: provider.default_name,
                provider: provider.provider.into(),
                provider_id: provider.provider_id,
                provider_home_dir: provider.provider_home_dir.unwrap_or_default(),
                executable_path: provider.executable_path.unwrap_or_default(),
                ..Default::default()
            },
        )
        .await?;
        existing_ids.insert(profile.provider_id.clone());
        imported.push(profile);
    }
    Ok(ImportLocalProvidersResponse {
        imported,
        skipped_provider_ids,
        ..Default::default()
    })
}

async fn update_auth_ready(
    sqlite: &SqliteStore,
    profile: &AccountProfile,
    auth_ready: bool,
    now_unix_ms: i64,
) -> DaemonResult<()> {
    if profile.auth_ready == auth_ready {
        return Ok(());
    }
    let mut updated = profile.clone();
    updated.auth_ready = auth_ready;
    sqlite.upsert_profile(&updated, now_unix_ms).await?;
    Ok(())
}

fn trigger_for(force: bool) -> QuotaRefreshTrigger {
    if force {
        QuotaRefreshTrigger::Manual
    } else {
        QuotaRefreshTrigger::PanelOpen
    }
}

fn cached_after(snapshot: QuotaSnapshot, next_allowed_probe_unix_ms: i64) -> QuotaSnapshot {
    QuotaSnapshot {
        next_allowed_probe_unix_ms,
        ..snapshot
    }
}

fn empty_snapshot_for(
    profile: &AccountProfile,
    cluster_id: &str,
    now: i64,
    next_allowed_probe_unix_ms: i64,
) -> QuotaSnapshot {
    QuotaSnapshot {
        profile_id: profile.profile_id.clone(),
        cluster_id: cluster_id.to_owned(),
        provider: profile.provider,
        windows: Vec::new(),
        fetched_unix_ms: 0,
        source: "local-usage".to_owned(),
        rate_limited: false,
        error_message: String::new(),
        next_allowed_probe_unix_ms: next_allowed_probe_unix_ms.max(now),
        ..Default::default()
    }
}

enum RefreshDecision {
    Cached(QuotaSnapshot),
    Probe,
    Missing(QuotaSnapshot),
}

async fn refresh_decision(
    hot: &HotStore,
    cluster_id: &str,
    profile: &AccountProfile,
    trigger: QuotaRefreshTrigger,
    now: i64,
) -> DaemonResult<RefreshDecision> {
    let Some(entry) = hot.get_quota_cache(&profile.profile_id).await? else {
        if trigger == QuotaRefreshTrigger::Background && !profile.auth_ready {
            return Ok(RefreshDecision::Missing(empty_snapshot_for(
                profile, cluster_id, now, now,
            )));
        }
        return Ok(RefreshDecision::Probe);
    };
    let due = quota_probe_due(
        profile.provider.as_known().unwrap_or_default(),
        trigger,
        now,
        entry.fetched_unix_ms,
        entry.next_allowed_probe_unix_ms,
    );
    if due {
        return Ok(RefreshDecision::Probe);
    }
    let floor = entry
        .fetched_unix_ms
        .saturating_add(QUOTA_PROBE_FLOOR_MS)
        .max(entry.next_allowed_probe_unix_ms)
        .max(now);
    let snapshot = decode_snapshot(&entry)?;
    Ok(RefreshDecision::Cached(cached_after(snapshot, floor)))
}

async fn persist_snapshot(
    hot: &HotStore,
    snapshot: &QuotaSnapshot,
    failure_count: u32,
    next_allowed_probe_unix_ms: i64,
) -> DaemonResult<()> {
    hot.put_quota_cache(
        &snapshot.profile_id,
        &QuotaCacheEntry {
            encoded_snapshot: snapshot.encode_to_vec(),
            fetched_unix_ms: snapshot.fetched_unix_ms,
            failure_count,
            next_allowed_probe_unix_ms,
        },
    )
    .await?;
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "quota probe outcomes share the cache/backoff state machine"
)]
async fn refresh(
    sqlite: &SqliteStore,
    hot: &HotStore,
    probe: &dyn QuotaProbe,
    cluster_id: &str,
    profile_id: &str,
    trigger: QuotaRefreshTrigger,
    now: i64,
) -> DaemonResult<QuotaSnapshot> {
    let profile = sqlite
        .get_profile(profile_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("profile `{profile_id}` not found")))?;
    let previous = hot.get_quota_cache(profile_id).await?;
    if trigger != QuotaRefreshTrigger::Manual && (!profile.enabled || !profile.usage_access_enabled)
    {
        return match previous.as_ref() {
            Some(entry) => decode_snapshot(entry),
            None => Ok(empty_snapshot_for(&profile, cluster_id, now, now)),
        };
    }
    match refresh_decision(hot, cluster_id, &profile, trigger, now).await? {
        RefreshDecision::Cached(snapshot) | RefreshDecision::Missing(snapshot) => {
            return Ok(snapshot);
        }
        RefreshDecision::Probe => {}
    }

    let outcome = probe.probe(&profile, sqlite, now).await;
    match outcome {
        QuotaProbeOutcome::Ok {
            windows,
            source,
            auth_ready,
        } => {
            let next_allowed_probe_unix_ms = now.saturating_add(QUOTA_PROBE_FLOOR_MS);
            let snapshot = QuotaSnapshot {
                profile_id: profile.profile_id.clone(),
                cluster_id: cluster_id.to_owned(),
                provider: profile.provider,
                windows,
                fetched_unix_ms: now,
                source,
                rate_limited: false,
                error_message: String::new(),
                next_allowed_probe_unix_ms,
                ..Default::default()
            };
            persist_snapshot(hot, &snapshot, 0, next_allowed_probe_unix_ms).await?;
            update_auth_ready(sqlite, &profile, auth_ready, now).await?;
            Ok(snapshot)
        }
        QuotaProbeOutcome::RateLimited {
            retry_after_ms,
            message,
        } => {
            let failure_count = previous
                .as_ref()
                .map_or(0, |entry| entry.failure_count)
                .saturating_add(1);
            let delay_ms = quota_backoff_ms(failure_count, retry_after_ms);
            let next_allowed_probe_unix_ms = now.saturating_add(delay_ms);
            let previous_snapshot = previous
                .as_ref()
                .and_then(|entry| decode_snapshot(entry).ok());
            let snapshot = QuotaSnapshot {
                profile_id: profile.profile_id.clone(),
                cluster_id: cluster_id.to_owned(),
                provider: profile.provider,
                windows: previous_snapshot.map_or_else(Vec::new, |snapshot| snapshot.windows),
                fetched_unix_ms: now,
                source: "rate-limited".to_owned(),
                rate_limited: true,
                error_message: message.clone(),
                next_allowed_probe_unix_ms,
                ..Default::default()
            };
            persist_snapshot(hot, &snapshot, failure_count, next_allowed_probe_unix_ms).await?;
            tracing::debug!(
                profile_id = %profile_id,
                delay_ms,
                %message,
                "quota probe was rate limited"
            );
            Ok(snapshot)
        }
        QuotaProbeOutcome::Unavailable {
            message,
            auth_ready,
        } => {
            let failure_count = previous
                .as_ref()
                .map_or(0, |entry| entry.failure_count)
                .saturating_add(1);
            let delay_ms = quota_backoff_ms(failure_count, None);
            let next_allowed_probe_unix_ms = now.saturating_add(delay_ms);
            let snapshot = QuotaSnapshot {
                profile_id: profile.profile_id.clone(),
                cluster_id: cluster_id.to_owned(),
                provider: profile.provider,
                windows: Vec::new(),
                fetched_unix_ms: now,
                source: "unavailable".to_owned(),
                rate_limited: false,
                error_message: message,
                next_allowed_probe_unix_ms,
                ..Default::default()
            };
            persist_snapshot(hot, &snapshot, failure_count, next_allowed_probe_unix_ms).await?;
            update_auth_ready(sqlite, &profile, auth_ready, now).await?;
            Ok(snapshot)
        }
    }
}

async fn snapshots(ctx: &SharedCtx, profile_ids: Vec<String>) -> DaemonResult<Vec<QuotaSnapshot>> {
    let ids = if profile_ids.is_empty() {
        ctx.sqlite
            .list_profiles(None)
            .await?
            .into_iter()
            .map(|p| p.profile_id)
            .collect()
    } else {
        profile_ids
    };
    let mut out = Vec::new();
    for id in ids {
        if let Some(entry) = ctx.hot.get_quota_cache(&id).await? {
            out.push(decode_snapshot(&entry)?);
        }
    }
    Ok(out)
}

async fn refresh_all(
    ctx: &SharedCtx,
    probe: &dyn QuotaProbe,
    trigger: QuotaRefreshTrigger,
    profile_ids: Vec<String>,
    now: i64,
) -> DaemonResult<Vec<QuotaSnapshot>> {
    let profiles = ctx.sqlite.list_profiles(None).await?;
    let profiles: Vec<AccountProfile> = if profile_ids.is_empty() {
        profiles
    } else {
        let mut selected = Vec::new();
        for id in &profile_ids {
            let profile = profiles
                .iter()
                .find(|profile| profile.profile_id == *id)
                .cloned()
                .ok_or_else(|| DaemonError::not_found(format!("profile `{id}` not found")))?;
            selected.push(profile);
        }
        selected
    };
    let mut snapshots = Vec::with_capacity(profiles.len());
    for profile in profiles {
        if trigger != QuotaRefreshTrigger::Manual
            && (!profile.enabled || !profile.usage_access_enabled)
        {
            continue;
        }
        if trigger == QuotaRefreshTrigger::Background && !profile.auth_ready {
            continue;
        }
        let result = refresh(
            &ctx.sqlite,
            &ctx.hot,
            probe,
            &ctx.cluster.cluster_id,
            &profile.profile_id,
            trigger,
            now,
        )
        .await;
        snapshots.push(result?);
    }
    Ok(snapshots)
}

async fn record_observed_quota(
    ctx: &SharedCtx,
    profile_id: &str,
    windows: Vec<QuotaWindow>,
    observed_unix_ms: i64,
    source: String,
) -> DaemonResult<()> {
    if windows.is_empty() {
        return Ok(());
    }
    let profile = ctx
        .sqlite
        .get_profile(profile_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("profile `{profile_id}` not found")))?;
    let previous = ctx.hot.get_quota_cache(profile_id).await?;
    if previous
        .as_ref()
        .is_some_and(|entry| entry.fetched_unix_ms > observed_unix_ms)
    {
        return Ok(());
    }
    let floor = observed_unix_ms.saturating_add(QUOTA_PROBE_FLOOR_MS);
    let (failure_count, next_allowed_probe_unix_ms) =
        previous.as_ref().map_or((0, floor), |entry| {
            (
                entry.failure_count,
                floor.max(entry.next_allowed_probe_unix_ms),
            )
        });
    let snapshot = QuotaSnapshot {
        profile_id: profile.profile_id,
        cluster_id: ctx.cluster.cluster_id.clone(),
        provider: profile.provider,
        windows,
        fetched_unix_ms: observed_unix_ms,
        source,
        rate_limited: false,
        error_message: String::new(),
        next_allowed_probe_unix_ms,
        ..Default::default()
    };
    persist_snapshot(
        &ctx.hot,
        &snapshot,
        failure_count,
        next_allowed_probe_unix_ms,
    )
    .await?;
    ctx.publish(snapshot.into());
    Ok(())
}

async fn background_tick(ctx: &SharedCtx, probe: Arc<dyn QuotaProbe>) {
    if ctx.shutdown.is_cancelled() {
        return;
    }
    let profiles = match ctx.sqlite.list_profiles(None).await {
        Ok(profiles) => profiles,
        Err(error) => {
            tracing::warn!(%error, "background quota refresh could not list profiles");
            return;
        }
    };
    let now = now_ms();
    let mut due = Vec::new();
    for profile in profiles {
        if !profile.enabled || !profile.usage_access_enabled || !profile.auth_ready {
            continue;
        }
        let entry = match ctx.hot.get_quota_cache(&profile.profile_id).await {
            Ok(entry) => entry,
            Err(error) => {
                tracing::warn!(profile_id = %profile.profile_id, %error, "read quota cache");
                continue;
            }
        };
        let is_due = entry.as_ref().is_none_or(|entry| {
            quota_probe_due(
                profile.provider.as_known().unwrap_or_default(),
                QuotaRefreshTrigger::Background,
                now,
                entry.fetched_unix_ms,
                entry.next_allowed_probe_unix_ms,
            )
        });
        if is_due {
            due.push(profile);
        }
    }
    for chunk in due.chunks(QUOTA_BACKGROUND_MAX_CONCURRENCY) {
        let mut tasks = Vec::with_capacity(chunk.len());
        for profile in chunk {
            let cluster_id = ctx.cluster.cluster_id.clone();
            let profile = profile.clone();
            let probe = Arc::clone(&probe);
            let ctx = Arc::clone(ctx);
            tasks.push(async move {
                let previous = ctx
                    .hot
                    .get_quota_cache(&profile.profile_id)
                    .await
                    .ok()
                    .flatten();
                let result = refresh(
                    &ctx.sqlite,
                    &ctx.hot,
                    probe.as_ref(),
                    &cluster_id,
                    &profile.profile_id,
                    QuotaRefreshTrigger::Background,
                    now,
                )
                .await;
                (profile.profile_id, previous, result)
            });
        }
        for (profile_id, previous, result) in futures::future::join_all(tasks).await {
            match result {
                Ok(snapshot) => {
                    let changed = previous
                        .as_ref()
                        .and_then(|entry| decode_snapshot(entry).ok())
                        .is_none_or(|old| snapshot_payload_changed(&old, &snapshot));
                    if changed {
                        ctx.publish(snapshot.into());
                    }
                }
                Err(error) => {
                    tracing::debug!(profile_id = %profile_id, %error, "background quota probe skipped");
                }
            }
        }
    }
}

impl Actor for AccountQuotaActor {
    type Msg = AccountQuotaMsg;
    type State = SharedCtx;
    type Arguments = SharedCtx;

    fn pre_start(
        &self,
        myself: ActorRef<Self::Msg>,
        ctx: SharedCtx,
    ) -> impl Future<Output = Result<Self::State, ActorProcessingErr>> + Send {
        if self.background_enabled {
            myself.send_interval(QUOTA_BACKGROUND_TICK, || AccountQuotaMsg::BackgroundTick);
        }
        std::future::ready(Ok(ctx))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one arm per account/quota message keeps the state machine in one place"
    )]
    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        ctx: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            AccountQuotaMsg::CreateProfile {
                request,
                reply: port,
            } => {
                reply(port, create_profile(ctx, request).await);
            }
            AccountQuotaMsg::UpdateProfile {
                request,
                reply: port,
            } => {
                reply(port, update_profile(ctx, request).await);
            }
            AccountQuotaMsg::DefaultProfile {
                provider,
                reply: port,
            } => {
                reply(port, default_profile(ctx, provider).await);
            }
            AccountQuotaMsg::FindDefaultProfile {
                provider,
                reply: port,
            } => {
                reply(port, find_default_profile(&ctx.sqlite, provider).await);
            }
            AccountQuotaMsg::GetProfile {
                profile_id,
                reply: port,
            } => reply(
                port,
                ctx.sqlite
                    .get_profile(&profile_id)
                    .await
                    .map_err(Into::into),
            ),
            AccountQuotaMsg::DeleteProfile {
                profile_id,
                wipe_config_dir,
                reply: port,
            } => reply(
                port,
                delete_profile(ctx, &profile_id, wipe_config_dir).await,
            ),
            AccountQuotaMsg::ListProfiles {
                provider_filter,
                provider_id_filter,
                enabled_only,
                reply: port,
            } => {
                reply(
                    port,
                    list_profiles(
                        ctx,
                        provider_filter,
                        provider_id_filter.as_deref(),
                        enabled_only,
                    )
                    .await,
                );
            }
            AccountQuotaMsg::CheckStatus {
                profile_id,
                force,
                reply: port,
            } => {
                reply(
                    port,
                    check_status(ctx, self.status_prober.as_ref(), &profile_id, force).await,
                );
            }
            AccountQuotaMsg::CheckAllStatuses {
                profile_ids,
                force,
                reply: port,
            } => {
                reply(
                    port,
                    check_all_statuses(ctx, self.status_prober.as_ref(), profile_ids, force).await,
                );
            }
            AccountQuotaMsg::ImportLocalProviders {
                dry_run,
                reply: port,
            } => {
                reply(
                    port,
                    import_local_providers(ctx, self.discoverer.as_ref(), dry_run).await,
                );
            }
            AccountQuotaMsg::Snapshots {
                profile_ids,
                reply: port,
            } => {
                reply(port, snapshots(ctx, profile_ids).await);
            }
            AccountQuotaMsg::Refresh {
                profile_id,
                force,
                reply: port,
            } => {
                let result = refresh(
                    &ctx.sqlite,
                    &ctx.hot,
                    self.probe.as_ref(),
                    &ctx.cluster.cluster_id,
                    &profile_id,
                    trigger_for(force),
                    now_ms(),
                )
                .await;
                if let Ok(snapshot) = &result {
                    ctx.publish(snapshot.clone().into());
                }
                reply(port, result);
            }
            AccountQuotaMsg::RefreshAll {
                force,
                profile_ids,
                reply: port,
            } => {
                let result = refresh_all(
                    ctx,
                    self.probe.as_ref(),
                    trigger_for(force),
                    profile_ids,
                    now_ms(),
                )
                .await;
                if let Ok(snapshots) = &result {
                    for snapshot in snapshots {
                        ctx.publish(snapshot.clone().into());
                    }
                }
                reply(port, result);
            }
            AccountQuotaMsg::RecordObservedQuota {
                profile_id,
                windows,
                observed_unix_ms,
                source,
            } => {
                if let Err(error) =
                    record_observed_quota(ctx, &profile_id, windows, observed_unix_ms, source).await
                {
                    tracing::warn!(profile_id = %profile_id, %error, "failed to record observed quota");
                }
            }
            AccountQuotaMsg::MaybeRefreshAfterTurn { profile_id } => {
                let now = now_ms();
                let result = refresh(
                    &ctx.sqlite,
                    &ctx.hot,
                    self.probe.as_ref(),
                    &ctx.cluster.cluster_id,
                    &profile_id,
                    QuotaRefreshTrigger::PostTurn,
                    now,
                )
                .await;
                match result {
                    Ok(snapshot) if snapshot.fetched_unix_ms == now => {
                        ctx.publish(snapshot.into());
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::debug!(profile_id = %profile_id, %error, "post-turn quota refresh skipped");
                    }
                }
            }
            AccountQuotaMsg::BackgroundTick => {
                background_tick(ctx, Arc::clone(&self.probe)).await;
            }
            AccountQuotaMsg::UsageSummary {
                from_unix_ms,
                to_unix_ms,
                profile_id,
                reply: port,
            } => {
                let to = if to_unix_ms == 0 {
                    now_ms()
                } else {
                    to_unix_ms
                };
                let result = if from_unix_ms > to {
                    Err(DaemonError::invalid(
                        "from_unix_ms must not exceed to_unix_ms",
                    ))
                } else {
                    ctx.sqlite
                        .summarize_usage(from_unix_ms, to, profile_id.as_deref())
                        .await
                        .map_err(Into::into)
                };
                reply(port, result);
            }
            AccountQuotaMsg::GetProviderIntegration {
                request,
                reply: port,
            } => {
                reply(
                    port,
                    crate::integration::get_provider_integration(ctx, &request.profile_id).await,
                );
            }
            AccountQuotaMsg::ApplyProviderIntegration {
                request,
                reply: port,
            } => {
                reply(
                    port,
                    crate::integration::apply_provider_integration(ctx, request).await,
                );
            }
        }
        Ok(())
    }
}

pub(crate) const CREDENTIAL_ENV_KEYS: [&str; 9] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "OPENCODE_API_KEY",
    "CURSOR_API_KEY",
];

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ractor::Actor;
    use soramux_core::proto::ClusterRef;
    use soramux_core::storage::{ClusterRecord, ClusterStore as _};
    use tempfile::TempDir;

    use super::*;
    use crate::test_support::test_ctx;

    #[test]
    fn profile_executable_only_replaces_native_cli_argv0() {
        let profile = AccountProfile {
            executable_path: "/usr/bin/codex".to_owned(),
            launch_args: vec!["--flag".to_owned()],
            ..AccountProfile::default()
        };
        // Adapter launch (`node <adapter>`): the CLI must not replace the launcher.
        let mut adapter = vec!["node".to_owned(), "codex-acp/dist/index.js".to_owned()];
        apply_profile_launch(Some(&profile), &mut adapter, ProfileExecutable::Ignored).unwrap();
        assert_eq!(adapter, ["node", "codex-acp/dist/index.js", "--flag"]);
        // Native CLI launch (`agy acp`): the profile's executable wins.
        let mut native = vec!["agy".to_owned(), "acp".to_owned()];
        apply_profile_launch(Some(&profile), &mut native, ProfileExecutable::Replaces).unwrap();
        assert_eq!(native, ["/usr/bin/codex", "acp", "--flag"]);
    }

    struct Harness {
        dir: TempDir,
        sqlite: SqliteStore,
        hot: HotStore,
        profile: AccountProfile,
    }

    async fn seed_cluster(sqlite: &SqliteStore) {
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
    }

    async fn harness() -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let sqlite = SqliteStore::open(&dir.path().join("soramux.db"))
            .await
            .unwrap();
        seed_cluster(&sqlite).await;
        let hot = HotStore::open(&dir.path().join("hot.redb")).unwrap();
        let profile_dir = dir.path().join(PROFILES_DIR).join("profile-1");
        tokio::fs::create_dir_all(&profile_dir).await.unwrap();
        let profile = AccountProfile {
            profile_id: "profile-1".to_owned(),
            cluster_id: "local".to_owned(),
            name: "test".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            isolated_config_dir: profile_dir.to_string_lossy().into_owned(),
            enabled: true,
            usage_access_enabled: true,
            ..Default::default()
        };
        sqlite.upsert_profile(&profile, 0).await.unwrap();
        Harness {
            dir,
            sqlite,
            hot,
            profile,
        }
    }

    async fn harness_ctx(harness: &Harness) -> SharedCtx {
        use soramux_runtime::host::HostDriver;
        use soramux_transport::{LocalEndpoint, PeerIdentity, SessionTokenAuthority};
        use tokio::sync::watch;
        use tokio_util::sync::CancellationToken;

        use crate::context::{Ctx, Federation, OciSettings, Tunables};

        let identity = Arc::new(PeerIdentity::load_or_create(harness.dir.path()).unwrap());
        let (_, catalog_rx) = watch::channel(Arc::new(
            soramux_core::agent::AgentCatalog::builtin_default(),
        ));
        Arc::new(Ctx {
            ns: "test".to_owned(),
            cluster: ClusterRef {
                cluster_id: "local".to_owned(),
                ..Default::default()
            },
            data_dir: harness.dir.path().to_path_buf(),
            browse_roots: Vec::new(),
            home_dir: None,
            endpoint: LocalEndpoint::Unix(harness.dir.path().join("test.sock")),
            sqlite: SqliteStore::open(&harness.dir.path().join("soramux.db"))
                .await
                .unwrap(),
            hot: harness.hot.clone(),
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
        })
    }

    fn ok_outcome(auth_ready: bool) -> QuotaProbeOutcome {
        QuotaProbeOutcome::Ok {
            windows: vec![QuotaWindow {
                window_name: "5h_session".to_owned(),
                used_percent: 12.5,
                resets_at_unix_ms: 0,
                ..Default::default()
            }],
            source: "fake".to_owned(),
            auth_ready,
        }
    }

    struct FakeProbe {
        calls: AtomicUsize,
        active: AtomicUsize,
        max_active: AtomicUsize,
        outcomes: Mutex<VecDeque<QuotaProbeOutcome>>,
        default: QuotaProbeOutcome,
    }

    impl FakeProbe {
        fn new(outcomes: Vec<QuotaProbeOutcome>) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                active: AtomicUsize::new(0),
                max_active: AtomicUsize::new(0),
                outcomes: Mutex::new(outcomes.into()),
                default: ok_outcome(true),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn max_active(&self) -> usize {
            self.max_active.load(Ordering::SeqCst)
        }
    }

    impl QuotaProbe for FakeProbe {
        fn probe<'a>(
            &'a self,
            _profile: &'a AccountProfile,
            _sqlite: &'a SqliteStore,
            _now_unix_ms: i64,
        ) -> Pin<Box<dyn Future<Output = QuotaProbeOutcome> + Send + 'a>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let outcome = self
                .outcomes
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| self.default.clone());
            self.active.fetch_add(1, Ordering::SeqCst);
            self.max_active
                .fetch_max(self.active.load(Ordering::SeqCst), Ordering::SeqCst);
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                self.active.fetch_sub(1, Ordering::SeqCst);
                outcome
            })
        }
    }

    struct FakeStatusProber {
        calls: AtomicUsize,
        state: AccountAuthState,
    }

    impl FakeStatusProber {
        fn new(state: AccountAuthState) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                state,
            }
        }
    }

    impl AccountStatusProber for FakeStatusProber {
        fn probe<'a>(
            &'a self,
            profile: &'a AccountProfile,
            now_unix_ms: i64,
        ) -> Pin<Box<dyn Future<Output = AccountStatus> + Send + 'a>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let status = AccountStatus {
                profile_id: profile.profile_id.clone(),
                auth_state: self.state.into(),
                identity_label: "test@example.com".to_owned(),
                last_checked_unix_ms: now_unix_ms,
                ..Default::default()
            };
            Box::pin(async move { status })
        }
    }

    struct FakeDiscoverer(Vec<DetectedLocalProvider>);

    impl LocalProviderDiscoverer for FakeDiscoverer {
        fn discover(&self) -> Vec<DetectedLocalProvider> {
            self.0.clone()
        }
    }

    #[tokio::test]
    async fn quota_cache_ttl_and_sixty_second_floor() {
        let harness = harness().await;
        let probe = FakeProbe::new(vec![ok_outcome(true), ok_outcome(true)]);
        let profile_id = harness.profile.profile_id.as_str();

        let first = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            profile_id,
            QuotaRefreshTrigger::PanelOpen,
            1_000,
        )
        .await
        .unwrap();
        assert_eq!(first.fetched_unix_ms, 1_000);
        assert_eq!(probe.calls(), 1);

        // Fresh cache hit: no probe even though force=false.
        let cached = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            profile_id,
            QuotaRefreshTrigger::PanelOpen,
            1_000 + 60_000,
        )
        .await
        .unwrap();
        assert_eq!(cached.fetched_unix_ms, first.fetched_unix_ms);
        assert_eq!(cached.next_allowed_probe_unix_ms, 61_000);
        assert_eq!(probe.calls(), 1);

        // Manual refresh never bypasses the 60 s hard floor and returns the cached snapshot.
        let floored = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            profile_id,
            QuotaRefreshTrigger::Manual,
            1_000 + QUOTA_PROBE_FLOOR_MS - 1,
        )
        .await
        .unwrap();
        assert_eq!(floored.fetched_unix_ms, first.fetched_unix_ms);
        assert_eq!(
            floored.next_allowed_probe_unix_ms,
            1_000 + QUOTA_PROBE_FLOOR_MS
        );
        assert_eq!(probe.calls(), 1);

        let second = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            profile_id,
            QuotaRefreshTrigger::Manual,
            1_000 + QUOTA_PROBE_FLOOR_MS,
        )
        .await
        .unwrap();
        assert_eq!(second.fetched_unix_ms, 1_000 + QUOTA_PROBE_FLOOR_MS);
        assert_eq!(probe.calls(), 2);
    }

    #[tokio::test]
    async fn http_429_backoff_doubles_and_resets_on_success() {
        let harness = harness().await;
        let probe = FakeProbe::new(vec![
            QuotaProbeOutcome::RateLimited {
                retry_after_ms: None,
                message: "429".to_owned(),
            },
            QuotaProbeOutcome::RateLimited {
                retry_after_ms: None,
                message: "429".to_owned(),
            },
            QuotaProbeOutcome::RateLimited {
                retry_after_ms: None,
                message: "429".to_owned(),
            },
            ok_outcome(true),
        ]);
        let profile_id = harness.profile.profile_id.as_str();
        let t0 = 10_000;

        for (index, delay) in [60_000i64, 120_000, 240_000].into_iter().enumerate() {
            let now = if index == 0 {
                t0
            } else {
                t0 + [0, 60_000, 180_000][index]
            };
            let failed = refresh(
                &harness.sqlite,
                &harness.hot,
                &probe,
                "local",
                profile_id,
                QuotaRefreshTrigger::Manual,
                now,
            )
            .await
            .unwrap();
            assert!(failed.rate_limited);
            assert_eq!(failed.next_allowed_probe_unix_ms, now + delay);
            let entry = harness
                .hot
                .get_quota_cache(profile_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(entry.failure_count, u32::try_from(index + 1).unwrap());
            assert_eq!(entry.next_allowed_probe_unix_ms, now + delay);
            if index == 0 {
                let cached = refresh(
                    &harness.sqlite,
                    &harness.hot,
                    &probe,
                    "local",
                    profile_id,
                    QuotaRefreshTrigger::PanelOpen,
                    now + 1,
                )
                .await
                .unwrap();
                assert!(cached.rate_limited);
                assert_eq!(cached.next_allowed_probe_unix_ms, now + delay);
                assert_eq!(probe.calls(), 1);
            }
        }

        let success_at = t0 + 420_000;
        let snapshot = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            profile_id,
            QuotaRefreshTrigger::Manual,
            success_at,
        )
        .await
        .unwrap();
        assert_eq!(snapshot.fetched_unix_ms, success_at);
        let entry = harness
            .hot
            .get_quota_cache(profile_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(entry.failure_count, 0);
        assert_eq!(
            entry.next_allowed_probe_unix_ms,
            success_at + QUOTA_PROBE_FLOOR_MS
        );
    }

    #[test]
    fn backoff_delay_is_capped_and_honors_retry_after() {
        assert_eq!(quota_backoff_ms(1, None), 60_000);
        assert_eq!(quota_backoff_ms(2, None), 120_000);
        assert_eq!(quota_backoff_ms(3, None), 240_000);
        assert_eq!(quota_backoff_ms(6, None), 1_800_000);
        assert_eq!(
            quota_backoff_ms(30, None),
            soramux_core::orchestration::QUOTA_BACKOFF_MAX_MS
        );
        assert_eq!(quota_backoff_ms(1, Some(500_000)), 500_000);
        assert_eq!(quota_backoff_ms(5, Some(10_000)), 960_000);
    }

    #[tokio::test]
    async fn retry_after_is_persisted_in_redb() {
        let harness = harness().await;
        let probe = FakeProbe::new(vec![QuotaProbeOutcome::RateLimited {
            retry_after_ms: Some(90_000),
            message: "slow down".to_owned(),
        }]);
        let snapshot = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            &harness.profile.profile_id,
            QuotaRefreshTrigger::Manual,
            50_000,
        )
        .await
        .unwrap();
        assert!(snapshot.rate_limited);
        assert_eq!(snapshot.next_allowed_probe_unix_ms, 140_000);
        let entry = harness
            .hot
            .get_quota_cache(&harness.profile.profile_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(entry.failure_count, 1);
        assert_eq!(entry.next_allowed_probe_unix_ms, 140_000);
    }

    #[tokio::test]
    async fn transient_unavailable_probe_backs_off() {
        let harness = harness().await;
        let probe = FakeProbe::new(vec![QuotaProbeOutcome::Unavailable {
            message: "connection reset".to_owned(),
            auth_ready: false,
        }]);
        let profile_id = harness.profile.profile_id.as_str();
        let snapshot = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            profile_id,
            QuotaRefreshTrigger::Manual,
            10_000,
        )
        .await
        .unwrap();
        assert_eq!(snapshot.source, "unavailable");
        assert_eq!(snapshot.error_message, "connection reset");
        let entry = harness
            .hot
            .get_quota_cache(profile_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(entry.failure_count, 1);
        assert_eq!(entry.next_allowed_probe_unix_ms, 70_000);
        let cached = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            profile_id,
            QuotaRefreshTrigger::Manual,
            10_001,
        )
        .await
        .unwrap();
        assert_eq!(cached.source, "unavailable");
        assert_eq!(cached.next_allowed_probe_unix_ms, 70_000);
        assert_eq!(probe.calls(), 1);
    }

    #[tokio::test]
    async fn backoff_state_survives_redb_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let hot_path = dir.path().join("hot.redb");
        let sqlite = SqliteStore::open(&dir.path().join("soramux.db"))
            .await
            .unwrap();
        seed_cluster(&sqlite).await;
        let profile_dir = dir.path().join(PROFILES_DIR).join("profile-1");
        tokio::fs::create_dir_all(&profile_dir).await.unwrap();
        let profile = AccountProfile {
            profile_id: "profile-1".to_owned(),
            cluster_id: "local".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            isolated_config_dir: profile_dir.to_string_lossy().into_owned(),
            ..Default::default()
        };
        sqlite.upsert_profile(&profile, 0).await.unwrap();
        let probe = FakeProbe::new(vec![QuotaProbeOutcome::RateLimited {
            retry_after_ms: None,
            message: "429".to_owned(),
        }]);
        {
            let hot = HotStore::open(&hot_path).unwrap();
            let snapshot = refresh(
                &sqlite,
                &hot,
                &probe,
                "local",
                &profile.profile_id,
                QuotaRefreshTrigger::Manual,
                1_000,
            )
            .await
            .unwrap();
            assert!(snapshot.rate_limited);
        }
        let reopened = HotStore::open(&hot_path).unwrap();
        let entry = reopened
            .get_quota_cache(&profile.profile_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(entry.failure_count, 1);
        assert_eq!(entry.next_allowed_probe_unix_ms, 61_000);
    }

    #[tokio::test]
    async fn successful_probe_updates_auth_ready() {
        let harness = harness().await;
        let probe = FakeProbe::new(vec![ok_outcome(true)]);
        refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            &harness.profile.profile_id,
            QuotaRefreshTrigger::PanelOpen,
            10_000,
        )
        .await
        .unwrap();
        let stored = harness
            .sqlite
            .get_profile(&harness.profile.profile_id)
            .await
            .unwrap()
            .unwrap();
        assert!(stored.auth_ready);
    }

    #[tokio::test]
    async fn auth_ready_refresh_preserves_short_badge() {
        let harness = harness().await;
        let mut profile = harness.profile.clone();
        profile.short_badge = "AB".to_owned();
        harness.sqlite.upsert_profile(&profile, 0).await.unwrap();
        let probe = FakeProbe::new(vec![ok_outcome(true)]);
        refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            &profile.profile_id,
            QuotaRefreshTrigger::Manual,
            10_000,
        )
        .await
        .unwrap();
        let stored = harness
            .sqlite
            .get_profile(&profile.profile_id)
            .await
            .unwrap()
            .unwrap();
        assert!(stored.auth_ready);
        assert_eq!(stored.short_badge, "AB");
    }

    #[tokio::test]
    async fn observing_newer_codex_rate_limits_updates_snapshot_and_cache() {
        let harness = harness().await;
        let ctx = harness_ctx(&harness).await;
        let windows = vec![QuotaWindow {
            window_name: "5h_session".to_owned(),
            used_percent: 30.0,
            resets_at_unix_ms: 2_000_000,
            ..Default::default()
        }];
        record_observed_quota(
            &ctx,
            &harness.profile.profile_id,
            windows,
            1_500_000,
            "codex-jsonl".to_owned(),
        )
        .await
        .unwrap();
        let snapshot = snapshots(&ctx, vec![harness.profile.profile_id.clone()])
            .await
            .unwrap()
            .remove(0);
        assert_eq!(snapshot.source, "codex-jsonl");
        assert_eq!(snapshot.windows.len(), 1);
        assert_eq!(snapshot.fetched_unix_ms, 1_500_000);
        assert_eq!(snapshot.next_allowed_probe_unix_ms, 1_560_000);
    }

    #[tokio::test]
    async fn older_observed_quota_never_overwrites_newer_snapshot() {
        let harness = harness().await;
        let ctx = harness_ctx(&harness).await;
        let window = || {
            vec![QuotaWindow {
                window_name: "5h_session".to_owned(),
                used_percent: 10.0,
                ..Default::default()
            }]
        };
        record_observed_quota(
            &ctx,
            &harness.profile.profile_id,
            window(),
            2_000_000,
            "codex-jsonl".to_owned(),
        )
        .await
        .unwrap();
        record_observed_quota(
            &ctx,
            &harness.profile.profile_id,
            window(),
            1_000_000,
            "codex-jsonl".to_owned(),
        )
        .await
        .unwrap();
        let snapshot = snapshots(&ctx, vec![harness.profile.profile_id.clone()])
            .await
            .unwrap()
            .remove(0);
        assert_eq!(snapshot.fetched_unix_ms, 2_000_000);
    }

    #[tokio::test]
    async fn observed_quota_is_served_from_cache_by_passive_refresh() {
        let harness = harness().await;
        let ctx = harness_ctx(&harness).await;
        record_observed_quota(
            &ctx,
            &harness.profile.profile_id,
            vec![QuotaWindow {
                window_name: "5h_session".to_owned(),
                used_percent: 30.0,
                ..Default::default()
            }],
            1_500_000,
            "codex-jsonl".to_owned(),
        )
        .await
        .unwrap();
        let probe = FakeProbe::new(Vec::new());
        let snapshot = refresh(
            &ctx.sqlite,
            &ctx.hot,
            &probe,
            "local",
            &harness.profile.profile_id,
            QuotaRefreshTrigger::PanelOpen,
            1_500_000 + 30_000,
        )
        .await
        .unwrap();
        assert_eq!(probe.calls(), 0);
        assert_eq!(snapshot.source, "codex-jsonl");
        assert_eq!(snapshot.fetched_unix_ms, 1_500_000);
    }

    #[tokio::test]
    async fn post_turn_refresh_uses_ttl_and_skips_backoff() {
        let harness = harness().await;
        let probe = FakeProbe::new(vec![ok_outcome(true), ok_outcome(true)]);
        let ctx = harness_ctx(&harness).await;
        let profile_id = harness.profile.profile_id.clone();
        let first = refresh(
            &ctx.sqlite,
            &ctx.hot,
            &probe,
            "local",
            &profile_id,
            QuotaRefreshTrigger::Manual,
            1_000,
        )
        .await
        .unwrap();
        let cached = refresh(
            &ctx.sqlite,
            &ctx.hot,
            &probe,
            "local",
            &profile_id,
            QuotaRefreshTrigger::PostTurn,
            1_000 + 300_000,
        )
        .await
        .unwrap();
        assert_eq!(cached.fetched_unix_ms, first.fetched_unix_ms);
        assert_eq!(probe.calls(), 1);

        let refreshed = refresh(
            &ctx.sqlite,
            &ctx.hot,
            &probe,
            "local",
            &profile_id,
            QuotaRefreshTrigger::PostTurn,
            1_000 + 600_000,
        )
        .await
        .unwrap();
        assert_eq!(refreshed.fetched_unix_ms, 1_000 + 600_000);
        assert_eq!(probe.calls(), 2);
    }

    #[tokio::test]
    async fn panel_open_ttl_is_provider_specific() {
        let harness = harness().await;
        let mut codex = harness.profile.clone();
        codex.profile_id = "profile-codex".to_owned();
        codex.provider = AgentProvider::AGENT_PROVIDER_CODEX.into();
        codex.isolated_config_dir = harness
            .dir
            .path()
            .join(PROFILES_DIR)
            .join("profile-codex")
            .to_string_lossy()
            .into_owned();
        harness.sqlite.upsert_profile(&codex, 0).await.unwrap();
        let probe = FakeProbe::new(Vec::new());
        let t0 = 1_000;

        for profile in [&harness.profile, &codex] {
            refresh(
                &harness.sqlite,
                &harness.hot,
                &probe,
                "local",
                &profile.profile_id,
                QuotaRefreshTrigger::PanelOpen,
                t0,
            )
            .await
            .unwrap();
        }
        assert_eq!(probe.calls(), 2);

        // 5 min is fresh for Claude (10 min TTL) but stale for Codex.
        let claude = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            &harness.profile.profile_id,
            QuotaRefreshTrigger::PanelOpen,
            t0 + 300_000,
        )
        .await
        .unwrap();
        assert_eq!(claude.fetched_unix_ms, t0);
        assert_eq!(probe.calls(), 2);
        let codex_snapshot = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            &codex.profile_id,
            QuotaRefreshTrigger::PanelOpen,
            t0 + 300_000,
        )
        .await
        .unwrap();
        assert_eq!(codex_snapshot.fetched_unix_ms, t0 + 300_000);
        assert_eq!(probe.calls(), 3);

        let claude = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            &harness.profile.profile_id,
            QuotaRefreshTrigger::PanelOpen,
            t0 + 600_000,
        )
        .await
        .unwrap();
        assert_eq!(claude.fetched_unix_ms, t0 + 600_000);
        assert_eq!(probe.calls(), 4);
    }

    #[tokio::test]
    async fn maybe_refresh_after_turn_message_probes_and_publishes_snapshot() {
        let harness = harness().await;
        let ctx = harness_ctx(&harness).await;
        let probe = Arc::new(FakeProbe::new(vec![ok_outcome(true)]));
        let (actor, join) = Actor::spawn(
            None,
            AccountQuotaActor::with_probe(probe.clone()),
            Arc::clone(&ctx),
        )
        .await
        .unwrap();

        actor
            .send_message(AccountQuotaMsg::MaybeRefreshAfterTurn {
                profile_id: harness.profile.profile_id.clone(),
            })
            .unwrap();
        let snapshots = crate::context::call(
            &actor,
            |reply| AccountQuotaMsg::Snapshots {
                profile_ids: vec![harness.profile.profile_id.clone()],
                reply,
            },
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
        assert_eq!(probe.calls(), 1);
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].source, "fake");

        actor.stop(None);
        join.await.unwrap();
    }

    #[tokio::test]
    async fn background_tick_only_probes_auth_ready_profiles() {
        let harness = harness().await;
        let ctx = harness_ctx(&harness).await;
        let probe = Arc::new(FakeProbe::new(vec![ok_outcome(true)]));
        let (actor, join) = Actor::spawn(
            None,
            AccountQuotaActor::with_probe(probe.clone()),
            Arc::clone(&ctx),
        )
        .await
        .unwrap();

        // Not signed in: the background ticker must leave this profile alone.
        actor.send_message(AccountQuotaMsg::BackgroundTick).unwrap();
        let snapshots = crate::context::call(
            &actor,
            |reply| AccountQuotaMsg::Snapshots {
                profile_ids: vec![harness.profile.profile_id.clone()],
                reply,
            },
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
        assert_eq!(snapshots, Vec::new());
        assert_eq!(probe.calls(), 0);

        let mut profile = harness.profile.clone();
        profile.auth_ready = true;
        harness.sqlite.upsert_profile(&profile, 0).await.unwrap();
        actor.send_message(AccountQuotaMsg::BackgroundTick).unwrap();
        let snapshots = crate::context::call(
            &actor,
            |reply| AccountQuotaMsg::Snapshots {
                profile_ids: vec![harness.profile.profile_id.clone()],
                reply,
            },
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
        assert_eq!(probe.calls(), 1);
        assert_eq!(snapshots.len(), 1);
        assert_eq!(snapshots[0].source, "fake");

        actor.stop(None);
        join.await.unwrap();
    }

    #[tokio::test]
    async fn background_tick_caps_concurrency_at_two() {
        let harness = harness().await;
        let ctx = harness_ctx(&harness).await;
        for index in 0..5 {
            let dir = harness
                .dir
                .path()
                .join(PROFILES_DIR)
                .join(format!("p{index}"));
            tokio::fs::create_dir_all(&dir).await.unwrap();
            harness
                .sqlite
                .upsert_profile(
                    &AccountProfile {
                        profile_id: format!("p{index}"),
                        cluster_id: "local".to_owned(),
                        name: format!("p{index}"),
                        provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                        isolated_config_dir: dir.to_string_lossy().into_owned(),
                        auth_ready: true,
                        enabled: true,
                        usage_access_enabled: true,
                        ..Default::default()
                    },
                    0,
                )
                .await
                .unwrap();
        }
        let probe = Arc::new(FakeProbe::new(Vec::new()));
        let (actor, join) = Actor::spawn(
            None,
            AccountQuotaActor::with_probe(probe.clone()),
            Arc::clone(&ctx),
        )
        .await
        .unwrap();

        actor.send_message(AccountQuotaMsg::BackgroundTick).unwrap();
        let snapshots = crate::context::call(
            &actor,
            |reply| AccountQuotaMsg::Snapshots {
                profile_ids: Vec::new(),
                reply,
            },
            Some(Duration::from_secs(10)),
        )
        .await
        .unwrap();
        assert_eq!(probe.calls(), 5);
        assert!(probe.max_active() <= QUOTA_BACKGROUND_MAX_CONCURRENCY);
        assert_eq!(snapshots.len(), 5);

        actor.stop(None);
        join.await.unwrap();
    }

    #[test]
    fn background_change_detection_ignores_fetch_timestamps() {
        let base = QuotaSnapshot {
            profile_id: "p".to_owned(),
            windows: vec![QuotaWindow {
                window_name: "5h_session".to_owned(),
                used_percent: 10.0,
                ..Default::default()
            }],
            fetched_unix_ms: 1_000,
            next_allowed_probe_unix_ms: 61_000,
            ..Default::default()
        };
        let mut newer = base.clone();
        newer.fetched_unix_ms = 120_000;
        newer.next_allowed_probe_unix_ms = 180_000;
        assert!(!snapshot_payload_changed(&base, &newer));
        newer.windows[0].used_percent = 11.0;
        assert!(snapshot_payload_changed(&base, &newer));
    }

    #[tokio::test]
    async fn codex_config_toml_only_is_not_authenticated() {
        let harness = harness().await;
        let profile = AccountProfile {
            profile_id: ProfileId::new().to_string(),
            cluster_id: "local".to_owned(),
            name: "codex".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
            provider_id: "codex".to_owned(),
            isolated_config_dir: harness
                .dir
                .path()
                .join(PROFILES_DIR)
                .join("codex")
                .to_string_lossy()
                .into_owned(),
            enabled: true,
            usage_access_enabled: true,
            ..Default::default()
        };
        tokio::fs::create_dir_all(&profile.isolated_config_dir)
            .await
            .unwrap();
        tokio::fs::write(
            PathBuf::from(&profile.isolated_config_dir).join("config.toml"),
            "cli_auth_credentials_store = \"file\"\n",
        )
        .await
        .unwrap();
        assert!(!crate::quota::detect_auth_ready(&profile).await);

        tokio::fs::write(
            PathBuf::from(&profile.isolated_config_dir).join("auth.json"),
            br#"{"tokens":{"id_token":"header.payload.signature"}}"#,
        )
        .await
        .unwrap();
        assert!(crate::quota::detect_auth_ready(&profile).await);
    }

    #[tokio::test]
    async fn disabled_profile_reports_disabled_without_probing_binary() {
        let harness = harness().await;
        let mut profile = harness.profile.clone();
        profile.enabled = false;
        let status = LocalAccountStatusProber.probe(&profile, 1_000).await;
        assert_eq!(
            status.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_DISABLED)
        );
        assert_eq!(status.binary_version, "");
    }

    #[tokio::test]
    async fn update_profile_applies_fields_and_invalidates_status() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(tmp.path()).await;
        let profile = create_profile(
            &ctx,
            CreateAccountProfileRequest {
                name: "work".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let cached = AccountStatus {
            profile_id: profile.profile_id.clone(),
            auth_state: AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED.into(),
            ..Default::default()
        };
        ctx.hot
            .put_account_status_bytes(&profile.profile_id, &cached.encode_to_vec())
            .await
            .unwrap();
        let updated = update_profile(
            &ctx,
            UpdateAccountProfileRequest {
                profile_id: profile.profile_id.clone(),
                name: Some("personal".to_owned()),
                short_badge: Some("pl".to_owned()),
                enabled: Some(false),
                usage_access_enabled: Some(false),
                executable_path: Some("/opt/claude".to_owned()),
                provider_home_dir: Some("/home/test/.claude".to_owned()),
                isolated_config_dir: Some("~/custom-claude".to_owned()),
                replace_launch_args: true,
                launch_args: vec!["--debug".to_owned()],
                replace_extra_env: true,
                extra_env: [("FOO".to_owned(), "bar".to_owned())].into_iter().collect(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(updated.name, "personal");
        assert_eq!(updated.short_badge, "PL");
        assert!(!updated.enabled);
        assert!(!updated.usage_access_enabled);
        assert_eq!(updated.executable_path, "/opt/claude");
        assert_eq!(updated.provider_home_dir, "/home/test/.claude");
        assert_eq!(
            PathBuf::from(&updated.isolated_config_dir),
            tmp.path().join("custom-claude")
        );
        assert_eq!(updated.launch_args, vec!["--debug"]);
        assert_eq!(
            updated.extra_env.get("FOO").map(String::as_str),
            Some("bar")
        );
        assert!(
            ctx.hot
                .get_account_status_bytes(&profile.profile_id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(updated.status.as_option().is_none());
        assert!(
            ctx.sqlite
                .get_profile(&profile.profile_id)
                .await
                .unwrap()
                .is_some_and(|stored| stored.name == "personal")
        );
    }

    #[tokio::test]
    async fn update_profile_rejects_duplicate_name_within_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(tmp.path()).await;
        let first = create_profile(
            &ctx,
            CreateAccountProfileRequest {
                name: "one".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let second = create_profile(
            &ctx,
            CreateAccountProfileRequest {
                name: "two".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            update_profile(
                &ctx,
                UpdateAccountProfileRequest {
                    profile_id: second.profile_id,
                    name: Some(first.name),
                    ..Default::default()
                },
            )
            .await,
            Err(DaemonError::AlreadyExists(_))
        ));
    }

    #[tokio::test]
    async fn check_status_caches_status_and_broadcasts_event() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(tmp.path()).await;
        let profile = create_profile(
            &ctx,
            CreateAccountProfileRequest {
                name: "claude".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let prober = Arc::new(FakeStatusProber::new(
            AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED,
        ));
        let (actor, _join) = Actor::spawn(
            None,
            AccountQuotaActor::with_test_dependencies(
                Arc::new(FakeProbe::new(Vec::new())),
                prober.clone(),
                Arc::new(FakeDiscoverer(Vec::new())),
            ),
            Arc::clone(&ctx),
        )
        .await
        .unwrap();
        let first = actor
            .call(
                |reply| AccountQuotaMsg::CheckStatus {
                    profile_id: profile.profile_id.clone(),
                    force: false,
                    reply,
                },
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            first.auth_state.as_known(),
            Some(AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED)
        );
        assert_eq!(prober.calls.load(Ordering::SeqCst), 1);
        assert!(
            ctx.hot
                .get_account_status_bytes(&profile.profile_id)
                .await
                .unwrap()
                .is_some()
        );
        let stored = ctx
            .sqlite
            .get_profile(&profile.profile_id)
            .await
            .unwrap()
            .unwrap();
        assert!(stored.auth_ready);

        let cached = actor
            .call(
                |reply| AccountQuotaMsg::CheckStatus {
                    profile_id: profile.profile_id.clone(),
                    force: false,
                    reply,
                },
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(cached.last_checked_unix_ms, first.last_checked_unix_ms);
        assert_eq!(prober.calls.load(Ordering::SeqCst), 1);
        actor.stop(None);
    }

    #[tokio::test]
    async fn check_all_statuses_probes_every_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(tmp.path()).await;
        for (name, provider) in [
            ("claude", AgentProvider::AGENT_PROVIDER_CLAUDE_CODE),
            ("codex", AgentProvider::AGENT_PROVIDER_CODEX),
            ("gemini", AgentProvider::AGENT_PROVIDER_ANTIGRAVITY),
        ] {
            create_profile(
                &ctx,
                CreateAccountProfileRequest {
                    name: name.to_owned(),
                    provider: provider.into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        let prober = Arc::new(FakeStatusProber::new(
            AccountAuthState::ACCOUNT_AUTH_STATE_UNAUTHENTICATED,
        ));
        let (actor, _join) = Actor::spawn(
            None,
            AccountQuotaActor::with_test_dependencies(
                Arc::new(FakeProbe::new(Vec::new())),
                prober.clone(),
                Arc::new(FakeDiscoverer(Vec::new())),
            ),
            Arc::clone(&ctx),
        )
        .await
        .unwrap();
        let statuses = actor
            .call(
                |reply| AccountQuotaMsg::CheckAllStatuses {
                    profile_ids: Vec::new(),
                    force: true,
                    reply,
                },
                Some(Duration::from_secs(5)),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(statuses.len(), 3);
        assert_eq!(prober.calls.load(Ordering::SeqCst), 3);
        actor.stop(None);
    }

    fn detected(provider: AgentProvider, provider_id: &str, name: &str) -> DetectedLocalProvider {
        DetectedLocalProvider {
            provider,
            provider_id: provider_id.to_owned(),
            default_name: name.to_owned(),
            provider_home_dir: Some("/home/test/.codex".to_owned()),
            executable_path: Some("/usr/local/bin/codex".to_owned()),
        }
    }

    #[tokio::test]
    async fn import_local_providers_is_dry_run_then_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(tmp.path()).await;
        let discoverer = FakeDiscoverer(vec![detected(
            AgentProvider::AGENT_PROVIDER_CODEX,
            "codex",
            "Codex",
        )]);
        let dry = import_local_providers(&ctx, &discoverer, true)
            .await
            .unwrap();
        assert_eq!(dry.imported.len(), 1);
        assert_eq!(dry.imported[0].name, "Codex");
        assert_eq!(dry.imported[0].isolated_config_dir, "");
        assert_eq!(ctx.sqlite.list_profiles(None).await.unwrap().len(), 0);

        let imported = import_local_providers(&ctx, &discoverer, false)
            .await
            .unwrap();
        assert_eq!(imported.imported.len(), 1);
        assert_eq!(imported.skipped_provider_ids.len(), 0);
        let profiles = ctx.sqlite.list_profiles(None).await.unwrap();
        assert_eq!(profiles.len(), 1);
        assert!(profiles[0].enabled);
        assert!(profiles[0].usage_access_enabled);
        assert_eq!(profiles[0].provider_id, "codex");
        assert_eq!(profiles[0].provider_home_dir, "/home/test/.codex");
        assert_eq!(profiles[0].executable_path, "/usr/local/bin/codex");

        let again = import_local_providers(&ctx, &discoverer, false)
            .await
            .unwrap();
        assert_eq!(again.imported.len(), 0);
        assert_eq!(again.skipped_provider_ids, vec!["codex"]);
        assert_eq!(ctx.sqlite.list_profiles(None).await.unwrap().len(), 1);
    }

    #[test]
    fn cursor_api_key_counts_as_a_credential() {
        let mut profile = AccountProfile::default();
        assert!(!crate::quota::has_env_credentials(&profile));
        profile
            .extra_env
            .insert("CURSOR_API_KEY".to_owned(), "sk-cursor-test".to_owned());
        assert!(crate::quota::has_env_credentials(&profile));
    }

    #[tokio::test]
    async fn find_default_profile_is_read_only_and_never_creates_rows_or_dirs() {
        let harness = harness().await;
        // `harness.profile` is named `"test"`, not `"default"`.
        let found =
            find_default_profile(&harness.sqlite, AgentProvider::AGENT_PROVIDER_CLAUDE_CODE)
                .await
                .unwrap();
        assert!(found.is_none());
        // Still only the single seeded profile exists; no new default profile was created.
        assert_eq!(harness.sqlite.list_profiles(None).await.unwrap().len(), 1);

        let default_profile = AccountProfile {
            profile_id: "profile-default".to_owned(),
            cluster_id: "local".to_owned(),
            name: "default".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            isolated_config_dir: harness
                .dir
                .path()
                .join(PROFILES_DIR)
                .join("profile-default")
                .to_string_lossy()
                .into_owned(),
            ..Default::default()
        };
        harness
            .sqlite
            .upsert_profile(&default_profile, 0)
            .await
            .unwrap();
        let found =
            find_default_profile(&harness.sqlite, AgentProvider::AGENT_PROVIDER_CLAUDE_CODE)
                .await
                .unwrap();
        assert_eq!(
            found.as_ref().map(|p| p.profile_id.as_str()),
            Some("profile-default")
        );
    }

    #[tokio::test]
    async fn delete_profile_clears_capability_cache_entries_for_that_profile() {
        use soramux_core::capability::CachedCapabilityEnvelopeV1;
        use soramux_core::proto::RuntimeKind;

        let harness = harness().await;
        let sibling = AccountProfile {
            profile_id: "profile-2".to_owned(),
            cluster_id: "local".to_owned(),
            name: "sibling".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
            isolated_config_dir: harness
                .dir
                .path()
                .join(PROFILES_DIR)
                .join("profile-2")
                .to_string_lossy()
                .into_owned(),
            ..Default::default()
        };
        harness.sqlite.upsert_profile(&sibling, 0).await.unwrap();

        let env_host = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &harness.profile.profile_id,
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        let env_podman = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            &harness.profile.profile_id,
            RuntimeKind::RUNTIME_KIND_PODMAN,
        );
        let env_sibling = CachedCapabilityEnvelopeV1::new(
            AgentProvider::AGENT_PROVIDER_CODEX,
            &sibling.profile_id,
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        harness.hot.put_capability_cache(&env_host).await.unwrap();
        harness.hot.put_capability_cache(&env_podman).await.unwrap();
        harness
            .hot
            .put_capability_cache(&env_sibling)
            .await
            .unwrap();

        delete_profile_stores(&harness.sqlite, &harness.hot, &harness.profile.profile_id)
            .await
            .unwrap();

        assert!(
            harness
                .hot
                .get_capability_cache(
                    &harness.profile.profile_id,
                    RuntimeKind::RUNTIME_KIND_HOST,
                    "claude_code",
                )
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            harness
                .hot
                .get_capability_cache(
                    &harness.profile.profile_id,
                    RuntimeKind::RUNTIME_KIND_PODMAN,
                    "claude_code",
                )
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            harness
                .hot
                .get_capability_cache(&sibling.profile_id, RuntimeKind::RUNTIME_KIND_HOST, "codex",)
                .await
                .unwrap(),
            Some(env_sibling)
        );
    }
}
