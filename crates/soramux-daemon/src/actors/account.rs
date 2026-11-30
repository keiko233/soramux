//! `AccountQuotaActor`: isolated account profiles, the 5-minute quota cache and the 60 s
//! probe floor (docs/SPEC.md §6.4, docs/architecture/actor-supervision.md).
//!
//! Each profile owns `<data_dir>/profiles/<profile_id>`, injected as `CLAUDE_CONFIG_DIR`,
//! `CODEX_HOME`, `XDG_CONFIG_HOME` or `agy --gemini-dir/--app-data-dir` at spawn time.
//! Provider quota probes are Phase 2; `RefreshQuota` already enforces the floor/TTL contract
//! and caches a snapshot that says probing is unavailable.

use std::path::{Path, PathBuf};

use buffa::Message as _;
use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::ids::ProfileId;
use soramux_core::proto::{
    AccountProfile, AgentProvider, CreateAccountProfileRequest, QuotaSnapshot, UsageSummaryResponse,
};
use soramux_core::storage::{
    AccountStore as _, QuotaCacheEntry, QuotaCacheStore as _, SessionStore as _, UsageStore as _,
};

use crate::context::{SharedCtx, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Hard floor between two quota probes for one profile (docs/SPEC.md §5).
pub const QUOTA_PROBE_FLOOR_MS: i64 = 60_000;
/// Cached snapshots younger than this are served without probing.
pub const QUOTA_CACHE_TTL_MS: i64 = 300_000;
/// Directory (under the data dir) holding per-profile config dirs.
pub const PROFILES_DIR: &str = "profiles";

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
        profile_id: Option<String>,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<UsageSummaryResponse>>,
    },
}

/// The account/quota actor.
#[derive(Debug)]
pub struct AccountQuotaActor;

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

async fn default_profile(ctx: &SharedCtx, provider: AgentProvider) -> DaemonResult<AccountProfile> {
    if let Some(found) = ctx
        .sqlite
        .list_profiles(Some(provider))
        .await?
        .into_iter()
        .find(|p| p.name == "default")
    {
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

async fn delete_profile(ctx: &SharedCtx, profile_id: &str, wipe: bool) -> DaemonResult<()> {
    let profile = ctx
        .sqlite
        .get_profile(profile_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("profile `{profile_id}` not found")))?;
    let referenced = ctx
        .sqlite
        .list_sessions(true)
        .await?
        .iter()
        .any(|s| s.profile_id == profile_id);
    if referenced {
        return Err(DaemonError::precondition(
            "profile is referenced by sessions; stop and archive them first",
        ));
    }
    ctx.sqlite.delete_profile(profile_id).await?;
    ctx.hot.delete_quota_cache(profile_id).await?;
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

async fn refresh(ctx: &SharedCtx, profile_id: &str, force: bool) -> DaemonResult<QuotaSnapshot> {
    let profile = ctx
        .sqlite
        .get_profile(profile_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("profile `{profile_id}` not found")))?;
    let now = now_ms();
    if let Some(entry) = ctx.hot.get_quota_cache(profile_id).await? {
        let floor = entry
            .fetched_unix_ms
            .saturating_add(QUOTA_PROBE_FLOOR_MS)
            .max(entry.next_allowed_probe_unix_ms);
        let fresh = now.saturating_sub(entry.fetched_unix_ms) < QUOTA_CACHE_TTL_MS;
        if !force && fresh {
            return decode_snapshot(&entry);
        }
        if now < floor {
            return Err(DaemonError::ResourceExhausted(format!(
                "quota for profile `{profile_id}` was probed less than 60 s ago; retry in {} ms",
                floor - now
            )));
        }
    }

    let snapshot = QuotaSnapshot {
        profile_id: profile.profile_id.clone(),
        cluster_id: ctx.cluster.cluster_id.clone(),
        provider: profile.provider,
        fetched_unix_ms: now,
        source: "unavailable".to_owned(),
        error_message: "provider quota probes are not implemented yet (Phase 2)".to_owned(),
        ..Default::default()
    };
    ctx.hot
        .put_quota_cache(
            profile_id,
            &QuotaCacheEntry {
                encoded_snapshot: snapshot.encode_to_vec(),
                fetched_unix_ms: now,
                failure_count: 0,
                next_allowed_probe_unix_ms: now.saturating_add(QUOTA_PROBE_FLOOR_MS),
            },
        )
        .await?;
    ctx.publish(snapshot.clone().into());
    Ok(snapshot)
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
            } => reply(port, refresh(ctx, &profile_id, force).await),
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
