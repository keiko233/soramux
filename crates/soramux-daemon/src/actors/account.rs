//! `AccountQuotaActor`: isolated account profiles, the 5-minute quota cache and the 60 s
//! probe floor with exponential 429 backoff (docs/SPEC.md §2.2, §5,
//! docs/architecture/actor-supervision.md).
//!
//! Each profile owns `<data_dir>/profiles/<profile_id>`, injected as `CLAUDE_CONFIG_DIR`,
//! `CODEX_HOME`, `XDG_CONFIG_HOME` or `agy --gemini-dir/--app-data-dir` at spawn time.
//! Probes go through the injectable [`QuotaProbe`] abstraction so provider-specific probing
//! (and deterministic tests) never leaks into the actor's cache/backoff state machine.

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use buffa::Message as _;
use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::capability::CapabilityCacheStore as _;
use soramux_core::ids::ProfileId;
use soramux_core::proto::{
    AccountProfile, AgentProvider, CreateAccountProfileRequest, QuotaSnapshot, QuotaWindow,
    UsageSummaryResponse,
};
use soramux_core::storage::{
    AccountStore as _, QuotaCacheEntry, QuotaCacheStore as _, SessionStore as _, UsageStore as _,
};
use soramux_storage::{HotStore, SqliteStore};

use crate::context::{SharedCtx, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Hard floor between two quota probes for one profile (docs/SPEC.md §5).
pub const QUOTA_PROBE_FLOOR_MS: i64 = 60_000;
/// Cached snapshots younger than this are served without probing.
pub const QUOTA_CACHE_TTL_MS: i64 = 300_000;
/// First 429 / transient-failure backoff delay.
pub const QUOTA_BACKOFF_BASE_MS: i64 = 60_000;
/// Upper bound for exponential 429 backoff.
pub const QUOTA_BACKOFF_MAX_MS: i64 = 1_800_000;
/// Directory (under the data dir) holding per-profile config dirs.
pub const PROFILES_DIR: &str = "profiles";
/// Local marker a provider hook may write to signal a rate limit without a probe.
pub const RATE_LIMIT_MARKER_FILE: &str = ".soramux-rate-limit.json";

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

/// Default probe: provider auth-artifact detection plus local-ledger aggregation.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalQuotaProbe;

impl QuotaProbe for LocalQuotaProbe {
    fn probe<'a>(
        &'a self,
        profile: &'a AccountProfile,
        sqlite: &'a SqliteStore,
        now_unix_ms: i64,
    ) -> Pin<Box<dyn Future<Output = QuotaProbeOutcome> + Send + 'a>> {
        Box::pin(local_probe(profile, sqlite, now_unix_ms))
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
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<AccountProfile>>>,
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
        /// Bypass the 300 s TTL (never the 60 s floor).
        force: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<QuotaSnapshot>>,
    },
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
}

/// The account/quota actor.
pub struct AccountQuotaActor {
    probe: Arc<dyn QuotaProbe>,
}

impl AccountQuotaActor {
    /// Builds an actor with an explicit probe (used by tests and provider-specific probes).
    #[must_use]
    #[allow(
        dead_code,
        reason = "injectable probe constructor for tests and future provider probes"
    )]
    pub fn with_probe(probe: Arc<dyn QuotaProbe>) -> Self {
        Self { probe }
    }
}

impl Default for AccountQuotaActor {
    fn default() -> Self {
        Self {
            probe: Arc::new(LocalQuotaProbe),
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

    let profile_id = ProfileId::new().to_string();
    let dir = profiles_root(ctx).join(&profile_id);
    create_private_dir(&dir).await?;
    if provider == AgentProvider::AGENT_PROVIDER_CODEX {
        // docs/SPEC.md §6.4: keep Codex credentials in the isolated CODEX_HOME.
        tokio::fs::write(
            dir.join("config.toml"),
            "cli_auth_credentials_store = \"file\"\n",
        )
        .await
        .map_err(|e| DaemonError::Internal(format!("write codex config.toml: {e}")))?;
    }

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
        ..Default::default()
    };
    ctx.sqlite.upsert_profile(&profile, now).await?;
    tracing::info!(profile_id = %profile.profile_id, ?provider, "created account profile");
    Ok(profile)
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
        .list_sessions(true)
        .await?
        .iter()
        .any(|s| s.profile_id == profile_id);
    if referenced {
        return Err(DaemonError::precondition(
            "profile is referenced by sessions; stop and archive them first",
        ));
    }
    sqlite.delete_profile(profile_id).await?;
    hot.delete_quota_cache(profile_id).await?;
    hot.delete_capabilities_cache_for_profile(profile_id)
        .await?;
    Ok(profile)
}

async fn delete_profile(ctx: &SharedCtx, profile_id: &str, wipe: bool) -> DaemonResult<()> {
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
    QuotaSnapshot::decode_from_slice(&entry.encoded_snapshot)
        .map_err(|e| DaemonError::Internal(format!("corrupt quota cache entry: {e}")))
}

/// Exponential backoff for consecutive probe failures, capped at
/// [`QUOTA_BACKOFF_MAX_MS`] and overridden by a larger `retry_after_ms`.
#[must_use]
pub fn backoff_delay_ms(failure_count: u32, retry_after_ms: Option<i64>) -> i64 {
    let exponent = failure_count.saturating_sub(1).min(31);
    let exponential = QUOTA_BACKOFF_BASE_MS.saturating_mul(1_i64 << exponent);
    let capped = exponential.min(QUOTA_BACKOFF_MAX_MS);
    retry_after_ms.unwrap_or(0).max(capped).max(0)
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

#[expect(
    clippy::too_many_lines,
    reason = "the cache, backoff and auth-update state machine is kept together for auditability"
)]
async fn refresh(
    sqlite: &SqliteStore,
    hot: &HotStore,
    probe: &dyn QuotaProbe,
    cluster_id: &str,
    profile_id: &str,
    force: bool,
    now: i64,
) -> DaemonResult<QuotaSnapshot> {
    let profile = sqlite
        .get_profile(profile_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("profile `{profile_id}` not found")))?;
    let previous = hot.get_quota_cache(profile_id).await?;
    if let Some(entry) = &previous {
        if entry.failure_count > 0 && now < entry.next_allowed_probe_unix_ms {
            return Err(DaemonError::ResourceExhausted(format!(
                "quota probe for profile `{profile_id}` is backing off; retry in {} ms",
                entry.next_allowed_probe_unix_ms - now
            )));
        }
        let fresh = now.saturating_sub(entry.fetched_unix_ms) < QUOTA_CACHE_TTL_MS;
        if !force && fresh {
            return decode_snapshot(entry);
        }
        let floor = entry
            .fetched_unix_ms
            .saturating_add(QUOTA_PROBE_FLOOR_MS)
            .max(entry.next_allowed_probe_unix_ms);
        if now < floor {
            return Err(DaemonError::ResourceExhausted(format!(
                "quota for profile `{profile_id}` may not be probed yet; retry in {} ms",
                floor - now
            )));
        }
    }

    let outcome = probe.probe(&profile, sqlite, now).await;
    match outcome {
        QuotaProbeOutcome::Ok {
            windows,
            source,
            auth_ready,
        } => {
            let snapshot = QuotaSnapshot {
                profile_id: profile.profile_id.clone(),
                cluster_id: cluster_id.to_owned(),
                provider: profile.provider,
                windows,
                fetched_unix_ms: now,
                source,
                rate_limited: false,
                error_message: String::new(),
                ..Default::default()
            };
            hot.put_quota_cache(
                profile_id,
                &QuotaCacheEntry {
                    encoded_snapshot: snapshot.encode_to_vec(),
                    fetched_unix_ms: now,
                    failure_count: 0,
                    next_allowed_probe_unix_ms: now.saturating_add(QUOTA_PROBE_FLOOR_MS),
                },
            )
            .await?;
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
            let delay_ms = backoff_delay_ms(failure_count, retry_after_ms);
            let next_allowed_probe_unix_ms = now.saturating_add(delay_ms);
            let snapshot = QuotaSnapshot {
                profile_id: profile.profile_id.clone(),
                cluster_id: cluster_id.to_owned(),
                provider: profile.provider,
                windows: Vec::new(),
                fetched_unix_ms: now,
                source: "rate-limited".to_owned(),
                rate_limited: true,
                error_message: message.clone(),
                ..Default::default()
            };
            hot.put_quota_cache(
                profile_id,
                &QuotaCacheEntry {
                    encoded_snapshot: snapshot.encode_to_vec(),
                    fetched_unix_ms: now,
                    failure_count,
                    next_allowed_probe_unix_ms,
                },
            )
            .await?;
            Err(DaemonError::ResourceExhausted(format!(
                "quota probe for profile `{profile_id}` was rate limited; retry in {delay_ms} ms: {message}"
            )))
        }
        QuotaProbeOutcome::Unavailable {
            message,
            auth_ready,
        } => {
            let failure_count = previous
                .as_ref()
                .map_or(0, |entry| entry.failure_count)
                .saturating_add(1);
            let delay_ms = backoff_delay_ms(failure_count, None);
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
                ..Default::default()
            };
            hot.put_quota_cache(
                profile_id,
                &QuotaCacheEntry {
                    encoded_snapshot: snapshot.encode_to_vec(),
                    fetched_unix_ms: now,
                    failure_count,
                    next_allowed_probe_unix_ms,
                },
            )
            .await?;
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

impl Actor for AccountQuotaActor {
    type Msg = AccountQuotaMsg;
    type State = SharedCtx;
    type Arguments = SharedCtx;

    fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        ctx: SharedCtx,
    ) -> impl Future<Output = Result<Self::State, ActorProcessingErr>> + Send {
        std::future::ready(Ok(ctx))
    }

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
                reply: port,
            } => reply(
                port,
                ctx.sqlite
                    .list_profiles(provider_filter)
                    .await
                    .map_err(Into::into),
            ),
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
                    force,
                    now_ms(),
                )
                .await;
                if let Ok(snapshot) = &result {
                    ctx.publish(snapshot.clone().into());
                }
                reply(port, result);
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

const LOCAL_WINDOW_BUDGETS: [(&str, i64, f64); 3] = [
    ("5h_session", 5 * 60 * 60 * 1_000, 25.0),
    ("24h_session", 24 * 60 * 60 * 1_000, 100.0),
    ("7d_weekly", 7 * 24 * 60 * 60 * 1_000, 400.0),
];

#[derive(Debug, serde::Deserialize)]
struct RateLimitMarker {
    #[serde(default)]
    retry_after_ms: Option<i64>,
    #[serde(default)]
    message: Option<::std::string::String>,
}

fn has_env_credentials(profile: &AccountProfile) -> bool {
    profile.extra_env.iter().any(|(key, value)| {
        !value.trim().is_empty()
            && CREDENTIAL_ENV_KEYS
                .iter()
                .any(|candidate| key.eq_ignore_ascii_case(candidate))
    })
}

async fn any_entry(dir: &Path, names: &[&str], want_dir: bool) -> bool {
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

async fn detect_auth_ready(profile: &AccountProfile) -> bool {
    if has_env_credentials(profile) {
        return true;
    }
    let dir = Path::new(&profile.isolated_config_dir);
    let files = match profile.provider.as_known() {
        Some(AgentProvider::AGENT_PROVIDER_CLAUDE_CODE) => {
            any_entry(
                dir,
                &[".credentials.json", "settings.json", ".claude.json"],
                false,
            )
            .await
        }
        Some(AgentProvider::AGENT_PROVIDER_CODEX) => {
            any_entry(dir, &["auth.json", "config.toml"], false).await
        }
        Some(AgentProvider::AGENT_PROVIDER_ANTIGRAVITY) => {
            any_entry(dir, &[".gemini", "antigravity-cli"], true).await
        }
        Some(AgentProvider::AGENT_PROVIDER_OPENCODE) => {
            any_entry(dir, &["auth.json", "config.json"], false).await
        }
        Some(AgentProvider::AGENT_PROVIDER_CURSOR) => {
            any_entry(dir, &["auth.json", ".cursor"], false).await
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

async fn read_rate_limit_marker(dir: &Path) -> Result<Option<RateLimitMarker>, String> {
    let path = dir.join(RATE_LIMIT_MARKER_FILE);
    match tokio::fs::read(&path).await {
        Ok(bytes) => serde_json::from_slice::<RateLimitMarker>(&bytes)
            .map(Some)
            .map_err(|error| format!("parse `{}`: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read `{}`: {error}", path.display())),
    }
}

async fn local_probe(
    profile: &AccountProfile,
    sqlite: &SqliteStore,
    now_unix_ms: i64,
) -> QuotaProbeOutcome {
    let dir = PathBuf::from(&profile.isolated_config_dir);
    let auth_ready = detect_auth_ready(profile).await;
    if tokio::fs::metadata(&dir).await.is_err() {
        return QuotaProbeOutcome::Unavailable {
            message: format!("profile directory `{}` is missing", dir.display()),
            auth_ready,
        };
    }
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
        Err(message) => {
            return QuotaProbeOutcome::Unavailable {
                message,
                auth_ready,
            };
        }
    }

    let mut windows = Vec::with_capacity(LOCAL_WINDOW_BUDGETS.len());
    for (window_name, span_ms, budget_usd) in LOCAL_WINDOW_BUDGETS {
        let from_unix_ms = now_unix_ms.saturating_sub(span_ms);
        let summary = match sqlite
            .summarize_usage(from_unix_ms, now_unix_ms, Some(&profile.profile_id))
            .await
        {
            Ok(summary) => summary,
            Err(error) => {
                return QuotaProbeOutcome::Unavailable {
                    message: format!("summarize local usage for `{window_name}`: {error}"),
                    auth_ready,
                };
            }
        };
        let used_percent = (summary.total_estimated_api_usd / budget_usd * 100.0).clamp(0.0, 100.0);
        windows.push(QuotaWindow {
            window_name: window_name.to_owned(),
            used_percent,
            resets_at_unix_ms: now_unix_ms.saturating_add(span_ms),
            ..Default::default()
        });
    }
    QuotaProbeOutcome::Ok {
        windows,
        source: if auth_ready {
            "local-ledger".to_owned()
        } else {
            "unauthenticated".to_owned()
        },
        auth_ready,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use soramux_core::proto::ClusterRef;
    use soramux_core::storage::{ClusterRecord, ClusterStore as _};
    use tempfile::TempDir;

    use super::*;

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
        outcomes: Mutex<VecDeque<QuotaProbeOutcome>>,
        default: QuotaProbeOutcome,
    }

    impl FakeProbe {
        fn new(outcomes: Vec<QuotaProbeOutcome>) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                outcomes: Mutex::new(outcomes.into()),
                default: ok_outcome(true),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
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
            Box::pin(async move { outcome })
        }
    }

    fn assert_resource_exhausted(result: DaemonResult<QuotaSnapshot>) {
        match result {
            Err(DaemonError::ResourceExhausted(_)) => {}
            other => panic!("expected ResourceExhausted, got {other:?}"),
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
            false,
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
            false,
            1_000 + QUOTA_CACHE_TTL_MS - 1,
        )
        .await
        .unwrap();
        assert_eq!(cached.fetched_unix_ms, first.fetched_unix_ms);
        assert_eq!(probe.calls(), 1);

        // Force bypasses the TTL but never the 60 s hard floor.
        assert_resource_exhausted(
            refresh(
                &harness.sqlite,
                &harness.hot,
                &probe,
                "local",
                profile_id,
                true,
                1_000 + QUOTA_PROBE_FLOOR_MS - 1,
            )
            .await,
        );
        assert_eq!(probe.calls(), 1);

        let second = refresh(
            &harness.sqlite,
            &harness.hot,
            &probe,
            "local",
            profile_id,
            true,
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
            assert_resource_exhausted(
                refresh(
                    &harness.sqlite,
                    &harness.hot,
                    &probe,
                    "local",
                    profile_id,
                    true,
                    now,
                )
                .await,
            );
            let entry = harness
                .hot
                .get_quota_cache(profile_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(entry.failure_count, u32::try_from(index + 1).unwrap());
            assert_eq!(entry.next_allowed_probe_unix_ms, now + delay);
            if index == 0 {
                assert_resource_exhausted(
                    refresh(
                        &harness.sqlite,
                        &harness.hot,
                        &probe,
                        "local",
                        profile_id,
                        false,
                        now + 1,
                    )
                    .await,
                );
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
            true,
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
        assert_eq!(backoff_delay_ms(1, None), 60_000);
        assert_eq!(backoff_delay_ms(2, None), 120_000);
        assert_eq!(backoff_delay_ms(3, None), 240_000);
        assert_eq!(backoff_delay_ms(6, None), 1_800_000);
        assert_eq!(backoff_delay_ms(12, None), 1_800_000);
        assert_eq!(backoff_delay_ms(1, Some(500_000)), 500_000);
        assert_eq!(backoff_delay_ms(5, Some(10_000)), 960_000);
    }

    #[tokio::test]
    async fn retry_after_is_persisted_in_redb() {
        let harness = harness().await;
        let probe = FakeProbe::new(vec![QuotaProbeOutcome::RateLimited {
            retry_after_ms: Some(90_000),
            message: "slow down".to_owned(),
        }]);
        assert_resource_exhausted(
            refresh(
                &harness.sqlite,
                &harness.hot,
                &probe,
                "local",
                &harness.profile.profile_id,
                true,
                50_000,
            )
            .await,
        );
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
            true,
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
        assert_resource_exhausted(
            refresh(
                &harness.sqlite,
                &harness.hot,
                &probe,
                "local",
                profile_id,
                true,
                10_001,
            )
            .await,
        );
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
            assert_resource_exhausted(
                refresh(
                    &sqlite,
                    &hot,
                    &probe,
                    "local",
                    &profile.profile_id,
                    true,
                    1_000,
                )
                .await,
            );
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
            false,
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

    #[test]
    fn cursor_api_key_counts_as_a_credential() {
        let mut profile = AccountProfile::default();
        assert!(!has_env_credentials(&profile));
        profile
            .extra_env
            .insert("CURSOR_API_KEY".to_owned(), "sk-cursor-test".to_owned());
        assert!(has_env_credentials(&profile));
    }

    #[tokio::test]
    async fn local_probe_reports_auth_windows_and_rate_limit_marker() {
        let harness = harness().await;
        let profile_dir = PathBuf::from(&harness.profile.isolated_config_dir);

        let outcome = LocalQuotaProbe
            .probe(&harness.profile, &harness.sqlite, 1_000_000)
            .await;
        match outcome {
            QuotaProbeOutcome::Ok {
                windows,
                source,
                auth_ready,
            } => {
                assert!(!auth_ready);
                assert_eq!(source, "unauthenticated");
                assert_eq!(windows.len(), 3);
                assert_eq!(windows[0].window_name, "5h_session");
            }
            other => panic!("expected Ok, got {other:?}"),
        }

        tokio::fs::write(profile_dir.join(".credentials.json"), b"{}")
            .await
            .unwrap();
        let outcome = LocalQuotaProbe
            .probe(&harness.profile, &harness.sqlite, 1_000_000)
            .await;
        match outcome {
            QuotaProbeOutcome::Ok {
                source, auth_ready, ..
            } => {
                assert!(auth_ready);
                assert_eq!(source, "local-ledger");
            }
            other => panic!("expected Ok, got {other:?}"),
        }

        tokio::fs::write(
            profile_dir.join(RATE_LIMIT_MARKER_FILE),
            br#"{"retry_after_ms":120000,"message":"slow down"}"#,
        )
        .await
        .unwrap();
        match LocalQuotaProbe
            .probe(&harness.profile, &harness.sqlite, 1_000_000)
            .await
        {
            QuotaProbeOutcome::RateLimited {
                retry_after_ms,
                message,
            } => {
                assert_eq!(retry_after_ms, Some(120_000));
                assert_eq!(message, "slow down");
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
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
