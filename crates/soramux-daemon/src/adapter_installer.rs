//! Asynchronous `InstallAgentAdapter` job manager and single-flight coordinator
//! (docs/architecture/acp-provider-resolution-and-terminal-mode.md §4.2, ADR 0010).
//!
//! Installations run in background Tokio tasks so large downloads (`@agentclientprotocol/codex-acp`
//! bundles a native binary) and archive extraction never hit `CALL_TIMEOUT` (60 s). Progress
//! streams over `DaemonEvent.adapter_install_updated`, and completion persists the adapter via
//! `AgentCatalogActor` (`AgentCatalogMsg::AdapterInstalled`), which publishes a new `AgentCatalog`
//! snapshot and triggers `CapabilityRegistryMsg::CatalogChanged`.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use buffa::MessageField;
use sha2::{Digest as _, Sha256};
use soramux_core::agent::{
    AdapterDistributionKind, InstalledAdapterRecord, PINNED_CLAUDE_ADAPTER_PACKAGE,
    PINNED_CLAUDE_ADAPTER_VERSION, PINNED_CODEX_ADAPTER_PACKAGE, PINNED_CODEX_ADAPTER_VERSION,
    validate_identifier_segment,
};
use soramux_core::proto::{
    AdapterInstallEvent, AdapterInstallState, AgentProvider, AgentTransport,
    InstallAgentAdapterRequest, InstallAgentAdapterResponse,
};
use soramux_core::runtime::{AccountEnvSpec, EMPTY_ENV, SpawnSpec, build_sanitized_env};
use soramux_runtime::archive::{ArchiveFormat, ExtractOptions, extract_archive_atomically};
use soramux_runtime::host::{HostDriver, find_on_path};
use soramux_runtime::resolver::{
    build_npm_runner_env, build_uv_runner_env, is_valid_exact_pin_version,
};
use tokio::sync::Mutex;

use crate::actors::catalog::AgentCatalogMsg;
use crate::agent_config::{current_registry_target, ensure_isolated_npm_cache};
use crate::context::{SharedCtx, call, now_ms};
use crate::error::{DaemonError, DaemonResult};
use crate::registry::{
    BinaryDistribution, MAX_ARCHIVE_BYTES, PackageDistribution, RegistryHttpFetcher,
    load_cached_registry, validate_https_url,
};

/// Upper bound for `npm ci` / `npm install` / `uv pip install` during `InstallAgentAdapter`.
const DEP_INSTALL_TIMEOUT: Duration = Duration::from_secs(300);
/// Maximum captured stdout/stderr bytes from `npm` / `uv` during adapter installation.
const DEP_INSTALL_MAX_OUTPUT: usize = 1024 * 1024;

/// Bundled lockfile pair (`package.json` + `package-lock.json`) shipped for a built-in pinned
/// npm adapter (ADR 0010 §3.1, §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundledLockfile {
    /// Minimal `package.json` pinning the exact adapter version.
    pub package_json: &'static str,
    /// Deterministic `package-lock.json` for `npm ci`.
    pub package_lock_json: &'static str,
}

/// Returns a bundled lockfile for `(agent_id, version)` **only** when `version` matches the
/// compiled-in pin and a real lockfile asset is bundled under
/// `crates/soramux-daemon/assets/locks/` (ADR 0010 §4.2).
///
/// When `None`, the installer falls back to `npm install --prefix <dir> --save-exact <pkg>@<ver>`
/// and keeps the generated `package-lock.json` inside `<data_dir>/tools/<id>/<version>/npm/`.
#[must_use]
pub fn bundled_lockfile(agent_id: &str, version: &str) -> Option<BundledLockfile> {
    // Only compiled-in pins are ever eligible for bundled lockfiles.
    let matches_compiled_pin = (agent_id == "claude_code"
        && version == PINNED_CLAUDE_ADAPTER_VERSION)
        || (agent_id == "codex" && version == PINNED_CODEX_ADAPTER_VERSION);
    if !matches_compiled_pin {
        return None;
    }
    // See `crates/soramux-daemon/assets/locks/README.md`: lockfiles are generated online during
    // release/pin bumps and wired here via `include_str!`. Offline builds fall back to
    // `npm install --save-exact`.
    None
}

#[derive(Debug, Clone)]
enum InstallMethod {
    Binary {
        target: String,
        dist: BinaryDistribution,
        format: ArchiveFormat,
        allow_unverified: bool,
    },
    Npx {
        package: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        bundled_lock: Option<BundledLockfile>,
    },
    Uvx {
        package: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone)]
struct InstallPlan {
    agent_id: String,
    provider_id: String,
    display_name: String,
    version: String,
    method: InstallMethod,
}

/// Single-flight coordinator and runner for `ClusterService.InstallAgentAdapter` and
/// `ClusterService.SyncAcpRegistry`.
#[derive(Debug)]
pub struct AdapterInstaller {
    fetcher: Arc<dyn RegistryHttpFetcher>,
    in_flight: Arc<Mutex<HashMap<(String, String), AdapterInstallEvent>>>,
}

impl AdapterInstaller {
    /// Creates an installer backed by `fetcher`.
    #[must_use]
    pub fn new(fetcher: Arc<dyn RegistryHttpFetcher>) -> Self {
        Self {
            fetcher,
            in_flight: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns the injected HTTPS fetcher (shared with `SyncAcpRegistry`).
    #[must_use]
    pub fn fetcher(&self) -> &dyn RegistryHttpFetcher {
        self.fetcher.as_ref()
    }

    /// Validates `request`, deduplicates single-flight per `(agent_id, version)`, spawns the
    /// background installation task, and returns immediately with the job handle (ADR 0010 §4.2).
    ///
    /// # Errors
    /// Returns `InvalidArgument`, `NotFound`, or `FailedPrecondition` for bad ids/versions,
    /// unknown agents, unsupported distributions, or missing SHA-256 without `allow_unverified`.
    pub async fn start_install(
        &self,
        ctx: &SharedCtx,
        request: InstallAgentAdapterRequest,
    ) -> DaemonResult<InstallAgentAdapterResponse> {
        self.start_install_for_target(ctx, request, current_registry_target())
            .await
    }

    /// Like [`Self::start_install`] with an explicit binary target for deterministic testing.
    ///
    /// # Errors
    /// Same validation errors as [`Self::start_install`].
    pub async fn start_install_for_target(
        &self,
        ctx: &SharedCtx,
        request: InstallAgentAdapterRequest,
        target: &str,
    ) -> DaemonResult<InstallAgentAdapterResponse> {
        let plan = build_install_plan(ctx, &request, target)?;
        let key = (plan.agent_id.clone(), plan.version.clone());

        let mut guard = self.in_flight.lock().await;
        if let Some(existing) = guard.get(&key) {
            return Ok(InstallAgentAdapterResponse {
                job: MessageField::some(existing.clone()),
                ..Default::default()
            });
        }

        let job = AdapterInstallEvent {
            job_id: uuid::Uuid::now_v7().to_string(),
            agent_id: plan.agent_id.clone(),
            version: plan.version.clone(),
            state: AdapterInstallState::ADAPTER_INSTALL_STATE_QUEUED.into(),
            message: "queued".to_owned(),
            ..Default::default()
        };
        guard.insert(key.clone(), job.clone());
        drop(guard);

        ctx.publish(job.clone().into());

        let ctx_clone = Arc::clone(ctx);
        let fetcher = Arc::clone(&self.fetcher);
        let in_flight = Arc::clone(&self.in_flight);
        let job_id = job.job_id.clone();

        tokio::spawn(async move {
            run_install_job(ctx_clone, fetcher, in_flight, key, job_id, plan).await;
        });

        Ok(InstallAgentAdapterResponse {
            job: MessageField::some(job),
            ..Default::default()
        })
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "resolves built-in and registry install plans across binary, npx, and uvx distributions"
)]
fn build_install_plan(
    ctx: &SharedCtx,
    request: &InstallAgentAdapterRequest,
    target: &str,
) -> DaemonResult<InstallPlan> {
    let raw_id = request.agent_id.trim();
    let stripped_id = raw_id.strip_prefix("registry:").unwrap_or(raw_id);
    validate_identifier_segment("agent id", stripped_id)?;
    let agent_id = stripped_id.to_owned();

    let requested_version = request.version.trim();
    if !requested_version.is_empty() && !is_valid_exact_pin_version(requested_version) {
        return Err(DaemonError::invalid(format!(
            "version `{requested_version}` must be an exact version pin (never @latest or ranges)"
        )));
    }

    let catalog = ctx.catalog();

    // Built-in official npm adapters (`claude_code` and `codex`).
    if matches!(agent_id.as_str(), "claude_code" | "codex") {
        let (package, compiled_pin) = if agent_id == "claude_code" {
            (PINNED_CLAUDE_ADAPTER_PACKAGE, PINNED_CLAUDE_ADAPTER_VERSION)
        } else {
            (PINNED_CODEX_ADAPTER_PACKAGE, PINNED_CODEX_ADAPTER_VERSION)
        };
        let version = if requested_version.is_empty() {
            catalog
                .get(&agent_id)
                .and_then(|e| e.adapter_version_pin.clone())
                .unwrap_or_else(|| compiled_pin.to_owned())
        } else {
            requested_version.to_owned()
        };
        if !is_valid_exact_pin_version(&version) {
            return Err(DaemonError::invalid(format!(
                "resolved adapter version `{version}` for `{agent_id}` is not an exact pin"
            )));
        }
        let display_name = catalog
            .get(&agent_id)
            .map_or_else(|| agent_id.clone(), |e| e.display_name.clone());
        let bundled_lock = bundled_lockfile(&agent_id, &version);
        return Ok(InstallPlan {
            provider_id: agent_id.clone(),
            agent_id,
            display_name,
            version,
            method: InstallMethod::Npx {
                package: package.to_owned(),
                args: Vec::new(),
                env: BTreeMap::new(),
                bundled_lock,
            },
        });
    }

    // Registry agent lookup from `<data_dir>/cache/acp-registry/registry.json`.
    let (entries, _synced) = load_cached_registry(&ctx.data_dir)?;
    let entry = entries
        .into_iter()
        .find(|e| e.id == agent_id)
        .ok_or_else(|| {
            DaemonError::not_found(format!(
                "agent `{agent_id}` was not found in the cached ACP registry; run SyncAcpRegistry first"
            ))
        })?;

    let version = if requested_version.is_empty() {
        entry.version.clone()
    } else {
        requested_version.to_owned()
    };
    validate_identifier_segment("registry version", &version)?;

    let method = if let Some(bin) = entry.distribution.binary.get(target) {
        validate_identifier_segment("binary target", target)?;
        validate_https_url(&bin.archive)?;
        let format = ArchiveFormat::from_name(&bin.archive)?;
        let has_sha = bin.sha256.as_deref().is_some_and(|s| !s.trim().is_empty());
        if !has_sha && !request.allow_unverified {
            return Err(DaemonError::precondition(format!(
                "binary distribution for `{agent_id}` ({target}) omits sha256; pass allow_unverified=true to override"
            )));
        }
        InstallMethod::Binary {
            target: target.to_owned(),
            dist: bin.clone(),
            format,
            allow_unverified: request.allow_unverified,
        }
    } else if let Some(npx) = entry.distribution.npx {
        let package = extract_npm_package_name(&npx)?;
        InstallMethod::Npx {
            package,
            args: npx.args,
            env: npx.env,
            bundled_lock: None,
        }
    } else if let Some(uvx) = entry.distribution.uvx {
        let package = extract_uv_package_name(&uvx)?;
        InstallMethod::Uvx {
            package,
            args: uvx.args,
            env: uvx.env,
        }
    } else {
        return Err(DaemonError::precondition(format!(
            "agent `{agent_id}` has no supported distribution for host target `{target}`"
        )));
    };

    Ok(InstallPlan {
        provider_id: format!("registry:{agent_id}"),
        agent_id,
        display_name: entry.name,
        version,
        method,
    })
}

fn extract_npm_package_name(dist: &PackageDistribution) -> DaemonResult<String> {
    let raw = dist.package.trim();
    if raw.is_empty() || raw.chars().any(char::is_whitespace) {
        return Err(DaemonError::invalid(format!(
            "invalid npx package coordinate `{raw}`"
        )));
    }
    let name = if let Some(rest) = raw.strip_prefix('@') {
        match rest.rfind('@') {
            Some(idx) => &raw[..=idx],
            None => raw,
        }
    } else {
        raw.split_once('@').map_or(raw, |(pkg, _)| pkg)
    };
    if name.is_empty() {
        return Err(DaemonError::invalid(format!(
            "invalid npx package coordinate `{raw}`"
        )));
    }
    Ok(name.to_owned())
}

fn extract_uv_package_name(dist: &PackageDistribution) -> DaemonResult<String> {
    let raw = dist.package.trim();
    if raw.is_empty() || raw.chars().any(char::is_whitespace) {
        return Err(DaemonError::invalid(format!(
            "invalid uvx package coordinate `{raw}`"
        )));
    }
    let name = raw
        .split_once("==")
        .or_else(|| raw.split_once(">="))
        .or_else(|| raw.split_once("<="))
        .map_or(raw, |(pkg, _)| pkg);
    if name.is_empty() {
        return Err(DaemonError::invalid(format!(
            "invalid uvx package coordinate `{raw}`"
        )));
    }
    Ok(name.to_owned())
}

async fn emit_event(
    ctx: &SharedCtx,
    in_flight: &Mutex<HashMap<(String, String), AdapterInstallEvent>>,
    key: &(String, String),
    job_id: &str,
    plan: &InstallPlan,
    state: AdapterInstallState,
    message: impl Into<String>,
) {
    let event = AdapterInstallEvent {
        job_id: job_id.to_owned(),
        agent_id: plan.agent_id.clone(),
        version: plan.version.clone(),
        state: state.into(),
        message: message.into(),
        ..Default::default()
    };
    {
        let mut guard = in_flight.lock().await;
        if matches!(
            state,
            AdapterInstallState::ADAPTER_INSTALL_STATE_COMPLETED
                | AdapterInstallState::ADAPTER_INSTALL_STATE_FAILED
        ) {
            guard.remove(key);
        } else {
            guard.insert(key.clone(), event.clone());
        }
    }
    ctx.publish(event.into());
}

#[expect(
    clippy::too_many_lines,
    reason = "install job lifecycle orchestrates distribution execution, catalog notification, and terminal event cleanup"
)]
async fn run_install_job(
    ctx: SharedCtx,
    fetcher: Arc<dyn RegistryHttpFetcher>,
    in_flight: Arc<Mutex<HashMap<(String, String), AdapterInstallEvent>>>,
    key: (String, String),
    job_id: String,
    plan: InstallPlan,
) {
    let result = match &plan.method {
        InstallMethod::Binary {
            target,
            dist,
            format,
            allow_unverified,
        } => {
            install_binary(
                &ctx,
                fetcher.as_ref(),
                &in_flight,
                &key,
                &job_id,
                &plan,
                target,
                dist,
                *format,
                *allow_unverified,
            )
            .await
        }
        InstallMethod::Npx {
            package,
            args,
            env,
            bundled_lock,
        } => {
            install_npx(
                &ctx,
                &in_flight,
                &key,
                &job_id,
                &plan,
                package,
                args,
                env,
                *bundled_lock,
            )
            .await
        }
        InstallMethod::Uvx { package, args, env } => {
            install_uvx(&ctx, &in_flight, &key, &job_id, &plan, package, args, env).await
        }
    };

    match result {
        Ok(record) => {
            // Persist via AgentCatalogActor BEFORE emitting COMPLETED so callers observing
            // COMPLETED immediately see the new Tier 3 catalog snapshot (ADR 0010 §4.2).
            let catalog_res = match ctx.agent_catalog() {
                Ok(catalog_actor) => {
                    call(
                        &catalog_actor,
                        |reply| AgentCatalogMsg::AdapterInstalled {
                            record,
                            reply: Some(reply),
                        },
                        None,
                    )
                    .await
                }
                Err(err) => Err(err),
            };
            match catalog_res {
                Ok(_) => {
                    emit_event(
                        &ctx,
                        &in_flight,
                        &key,
                        &job_id,
                        &plan,
                        AdapterInstallState::ADAPTER_INSTALL_STATE_COMPLETED,
                        format!("installed {}@{}", plan.agent_id, plan.version),
                    )
                    .await;
                }
                Err(err) => {
                    tracing::error!(
                        agent_id = %plan.agent_id,
                        version = %plan.version,
                        %err,
                        "adapter installed on disk but failed to register in catalog"
                    );
                    emit_event(
                        &ctx,
                        &in_flight,
                        &key,
                        &job_id,
                        &plan,
                        AdapterInstallState::ADAPTER_INSTALL_STATE_FAILED,
                        format!("failed to update catalog: {err}"),
                    )
                    .await;
                }
            }
        }
        Err(err) => {
            tracing::warn!(
                agent_id = %plan.agent_id,
                version = %plan.version,
                %err,
                "adapter installation failed"
            );
            emit_event(
                &ctx,
                &in_flight,
                &key,
                &job_id,
                &plan,
                AdapterInstallState::ADAPTER_INSTALL_STATE_FAILED,
                err.to_string(),
            )
            .await;
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "binary install pipeline takes explicit validated distribution parameters and stages download, sha256, extraction, and atomic commit"
)]
async fn install_binary(
    ctx: &SharedCtx,
    fetcher: &dyn RegistryHttpFetcher,
    in_flight: &Mutex<HashMap<(String, String), AdapterInstallEvent>>,
    key: &(String, String),
    job_id: &str,
    plan: &InstallPlan,
    target: &str,
    dist: &BinaryDistribution,
    format: ArchiveFormat,
    allow_unverified: bool,
) -> DaemonResult<InstalledAdapterRecord> {
    let tools_root = ctx.data_dir.join("tools");
    let version_dir = tools_root.join(&plan.agent_id).join(&plan.version);
    tokio::fs::create_dir_all(&version_dir)
        .await
        .map_err(|e| DaemonError::Internal(format!("create tools dir: {e}")))?;

    let tmp_archive = version_dir.join(format!(
        ".download-{}.tmp",
        uuid::Uuid::now_v7().hyphenated()
    ));

    emit_event(
        ctx,
        in_flight,
        key,
        job_id,
        plan,
        AdapterInstallState::ADAPTER_INSTALL_STATE_DOWNLOADING,
        format!("downloading {}", dist.archive),
    )
    .await;

    let downloaded = fetcher
        .fetch_to_file(&dist.archive, &tmp_archive, MAX_ARCHIVE_BYTES)
        .await;
    if let Err(err) = downloaded {
        let _ = tokio::fs::remove_file(&tmp_archive).await;
        return Err(err);
    }

    emit_event(
        ctx,
        in_flight,
        key,
        job_id,
        plan,
        AdapterInstallState::ADAPTER_INSTALL_STATE_VERIFYING,
        "verifying SHA-256 checksum",
    )
    .await;

    let hash_path = tmp_archive.clone();
    let actual_sha256 = tokio::task::spawn_blocking(move || compute_file_sha256(&hash_path))
        .await
        .map_err(|e| DaemonError::Internal(format!("sha256 task failed: {e}")))?
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp_archive);
            DaemonError::Internal(format!("compute sha256: {e}"))
        })?;

    let expected_sha = dist
        .sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match expected_sha {
        Some(expected) => {
            if !actual_sha256.eq_ignore_ascii_case(expected) {
                let _ = tokio::fs::remove_file(&tmp_archive).await;
                return Err(DaemonError::precondition(format!(
                    "SHA-256 mismatch for {}@{}: expected {expected}, got {actual_sha256}",
                    plan.agent_id, plan.version
                )));
            }
        }
        None if !allow_unverified => {
            let _ = tokio::fs::remove_file(&tmp_archive).await;
            return Err(DaemonError::precondition(format!(
                "binary distribution for `{}` omits sha256; pass allow_unverified=true to override",
                plan.agent_id
            )));
        }
        None => {
            tracing::warn!(
                agent_id = %plan.agent_id,
                version = %plan.version,
                sha256 = %actual_sha256,
                "installing unverified binary adapter because allow_unverified=true was passed"
            );
        }
    }

    emit_event(
        ctx,
        in_flight,
        key,
        job_id,
        plan,
        AdapterInstallState::ADAPTER_INSTALL_STATE_EXTRACTING,
        "extracting adapter archive",
    )
    .await;

    let clean_cmd = sanitize_relative_cmd(&dist.cmd)?;
    let raw_filename = if format == ArchiveFormat::Raw {
        clean_cmd
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
    } else {
        None
    };

    let final_dir = version_dir.join(target);
    let archive_for_extract = tmp_archive.clone();
    let final_for_extract = final_dir.clone();
    let extract_res = tokio::task::spawn_blocking(move || {
        extract_archive_atomically(
            &archive_for_extract,
            format,
            &final_for_extract,
            &ExtractOptions {
                raw_filename,
                ..ExtractOptions::default()
            },
        )
    })
    .await
    .map_err(|e| DaemonError::Internal(format!("archive extraction task failed: {e}")))?;
    let _ = tokio::fs::remove_file(&tmp_archive).await;
    extract_res?;

    let entry_abs = final_dir.join(&clean_cmd);
    if !entry_abs.is_file() {
        return Err(DaemonError::precondition(format!(
            "extracted archive does not contain declared command `{}`",
            clean_cmd.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Ok(meta) = std::fs::metadata(&entry_abs)
            && meta.permissions().mode() & 0o111 == 0
        {
            let _ = std::fs::set_permissions(&entry_abs, std::fs::Permissions::from_mode(0o755));
        }
    }

    let entry_rel = PathBuf::from(&plan.agent_id)
        .join(&plan.version)
        .join(target)
        .join(&clean_cmd)
        .to_string_lossy()
        .replace('\\', "/");

    Ok(InstalledAdapterRecord {
        agent_id: plan.agent_id.clone(),
        provider_id: plan.provider_id.clone(),
        display_name: plan.display_name.clone(),
        version: plan.version.clone(),
        distribution_kind: AdapterDistributionKind::Binary,
        target: target.to_owned(),
        entry_rel_path: entry_rel,
        args: dist.args.clone(),
        env: dist.env.clone(),
        sha256: Some(actual_sha256),
        installed_unix_ms: now_ms(),
    })
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "npx install pipeline takes explicit validated package parameters and stages npm install + bin resolution + atomic commit"
)]
async fn install_npx(
    ctx: &SharedCtx,
    in_flight: &Mutex<HashMap<(String, String), AdapterInstallEvent>>,
    key: &(String, String),
    job_id: &str,
    plan: &InstallPlan,
    package: &str,
    args: &[String],
    extra_env: &BTreeMap<String, String>,
    bundled_lock: Option<BundledLockfile>,
) -> DaemonResult<InstalledAdapterRecord> {
    emit_event(
        ctx,
        in_flight,
        key,
        job_id,
        plan,
        AdapterInstallState::ADAPTER_INSTALL_STATE_INSTALLING_DEPS,
        format!("installing {package}@{}", plan.version),
    )
    .await;

    let catalog = ctx.catalog();
    let data_dir = ctx.data_dir.clone();
    let npm_registry = catalog.acp.npm_registry.clone();
    tokio::task::spawn_blocking(move || {
        ensure_isolated_npm_cache(&data_dir, npm_registry.as_deref())
    })
    .await
    .map_err(|e| DaemonError::Internal(format!("prepare npm cache: {e}")))?
    .map_err(|e| DaemonError::Internal(format!("prepare npm cache: {e}")))?;

    let tools_root = ctx.data_dir.join("tools");
    let version_dir = tools_root.join(&plan.agent_id).join(&plan.version);
    tokio::fs::create_dir_all(&version_dir)
        .await
        .map_err(|e| DaemonError::Internal(format!("create tools version dir: {e}")))?;

    let staging_dir = version_dir.join(format!(
        ".staging-npm-{}",
        uuid::Uuid::now_v7().hyphenated()
    ));
    tokio::fs::create_dir_all(&staging_dir)
        .await
        .map_err(|e| DaemonError::Internal(format!("create npm staging dir: {e}")))?;

    let runner_env = build_npm_runner_env(&ctx.data_dir, catalog.acp.npm_registry.as_deref());
    let env = build_sanitized_env(
        &AccountEnvSpec {
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
            isolated_config_dir: None,
            runner_env: &runner_env,
            override_env: &EMPTY_ENV,
            extra_env: &EMPTY_ENV,
            soramux_env: None,
            node_bin_dir: catalog.acp.node_bin_dir.as_deref(),
            soramux_bin_dir: None,
            provider_slug: None,
            config_dir_env: None,
            is_macos: cfg!(target_os = "macos"),
        },
        |k| std::env::var(k).ok(),
    );

    let search_path = env.get("PATH").map_or_default(std::ffi::OsString::from);
    let pathext = std::env::var_os("PATHEXT");
    let npm_bin = find_on_path("npm", &search_path, pathext.as_deref()).ok_or_else(|| {
        let _ = std::fs::remove_dir_all(&staging_dir);
        DaemonError::precondition(
            "npm was not found on PATH (or [acp].node_bin_dir); install Node.js/npm first",
        )
    })?;

    let npm_cmd_args = if let Some(lock) = bundled_lock {
        tokio::fs::write(staging_dir.join("package.json"), lock.package_json)
            .await
            .map_err(|e| DaemonError::Internal(format!("write package.json: {e}")))?;
        tokio::fs::write(
            staging_dir.join("package-lock.json"),
            lock.package_lock_json,
        )
        .await
        .map_err(|e| DaemonError::Internal(format!("write package-lock.json: {e}")))?;
        vec![npm_bin.to_string_lossy().into_owned(), "ci".to_owned()]
    } else {
        tokio::fs::write(staging_dir.join("package.json"), "{\"private\":true}\n")
            .await
            .map_err(|e| DaemonError::Internal(format!("write package.json: {e}")))?;
        vec![
            npm_bin.to_string_lossy().into_owned(),
            "install".to_owned(),
            "--prefix".to_owned(),
            staging_dir.to_string_lossy().into_owned(),
            "--save-exact".to_owned(),
            format!("{package}@{}", plan.version),
        ]
    };

    let spec = SpawnSpec {
        argv: npm_cmd_args,
        cwd: staging_dir.clone(),
        env,
        transport: AgentTransport::AGENT_TRANSPORT_ACP,
        pty_size: (80, 24),
    };
    let output = HostDriver::new()
        .run_helper_bounded(spec, DEP_INSTALL_TIMEOUT, DEP_INSTALL_MAX_OUTPUT)
        .await;
    let output = match output {
        Ok(out) if out.exit_code == 0 => out,
        Ok(out) => {
            let _ = tokio::fs::remove_dir_all(&staging_dir).await;
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(DaemonError::precondition(format!(
                "npm install failed (exit {}): {}",
                out.exit_code,
                stderr.trim()
            )));
        }
        Err(err) => {
            let _ = tokio::fs::remove_dir_all(&staging_dir).await;
            return Err(err.into());
        }
    };
    let _ = output;

    let pkg_bin_rel = resolve_npm_package_bin_rel(&staging_dir, package).inspect_err(|_err| {
        let _ = std::fs::remove_dir_all(&staging_dir);
    })?;

    let final_dir = version_dir.join("npm");
    atomic_replace_dir_async(&staging_dir, &final_dir).await?;

    let entry_rel = PathBuf::from(&plan.agent_id)
        .join(&plan.version)
        .join("npm")
        .join(pkg_bin_rel)
        .to_string_lossy()
        .replace('\\', "/");

    Ok(InstalledAdapterRecord {
        agent_id: plan.agent_id.clone(),
        provider_id: plan.provider_id.clone(),
        display_name: plan.display_name.clone(),
        version: plan.version.clone(),
        distribution_kind: AdapterDistributionKind::Npx,
        target: "npm".to_owned(),
        entry_rel_path: entry_rel,
        args: args.to_vec(),
        env: extra_env.clone(),
        sha256: None,
        installed_unix_ms: now_ms(),
    })
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "uvx install pipeline takes explicit validated package parameters and stages uv venv, pip install, entrypoint detection, and atomic commit"
)]
async fn install_uvx(
    ctx: &SharedCtx,
    in_flight: &Mutex<HashMap<(String, String), AdapterInstallEvent>>,
    key: &(String, String),
    job_id: &str,
    plan: &InstallPlan,
    package: &str,
    args: &[String],
    extra_env: &BTreeMap<String, String>,
) -> DaemonResult<InstalledAdapterRecord> {
    emit_event(
        ctx,
        in_flight,
        key,
        job_id,
        plan,
        AdapterInstallState::ADAPTER_INSTALL_STATE_INSTALLING_DEPS,
        format!("installing {package}=={} via uv", plan.version),
    )
    .await;

    let tools_root = ctx.data_dir.join("tools");
    let version_dir = tools_root.join(&plan.agent_id).join(&plan.version);
    tokio::fs::create_dir_all(&version_dir)
        .await
        .map_err(|e| DaemonError::Internal(format!("create tools version dir: {e}")))?;

    let staging_dir = version_dir.join(format!(
        ".staging-venv-{}",
        uuid::Uuid::now_v7().hyphenated()
    ));

    let runner_env = build_uv_runner_env(&ctx.data_dir, &plan.agent_id, &plan.version);
    let env = build_sanitized_env(
        &AccountEnvSpec {
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
            isolated_config_dir: None,
            runner_env: &runner_env,
            override_env: &EMPTY_ENV,
            extra_env: &EMPTY_ENV,
            soramux_env: None,
            node_bin_dir: None,
            soramux_bin_dir: None,
            provider_slug: None,
            config_dir_env: None,
            is_macos: cfg!(target_os = "macos"),
        },
        |k| std::env::var(k).ok(),
    );

    let search_path = env.get("PATH").map_or_default(std::ffi::OsString::from);
    let pathext = std::env::var_os("PATHEXT");
    let uv_bin = find_on_path("uv", &search_path, pathext.as_deref())
        .ok_or_else(|| DaemonError::precondition("`uv` was not found on PATH; install uv first"))?;

    let driver = HostDriver::new();
    let venv_out = driver
        .run_helper_bounded(
            SpawnSpec {
                argv: vec![
                    uv_bin.to_string_lossy().into_owned(),
                    "venv".to_owned(),
                    staging_dir.to_string_lossy().into_owned(),
                ],
                cwd: version_dir.clone(),
                env: env.clone(),
                transport: AgentTransport::AGENT_TRANSPORT_ACP,
                pty_size: (80, 24),
            },
            DEP_INSTALL_TIMEOUT,
            DEP_INSTALL_MAX_OUTPUT,
        )
        .await?;
    if venv_out.exit_code != 0 {
        let _ = tokio::fs::remove_dir_all(&staging_dir).await;
        return Err(DaemonError::precondition(format!(
            "uv venv failed (exit {}): {}",
            venv_out.exit_code,
            String::from_utf8_lossy(&venv_out.stderr).trim()
        )));
    }

    let venv_python = if cfg!(windows) {
        staging_dir.join("Scripts/python.exe")
    } else {
        staging_dir.join("bin/python")
    };
    let pip_out = driver
        .run_helper_bounded(
            SpawnSpec {
                argv: vec![
                    uv_bin.to_string_lossy().into_owned(),
                    "pip".to_owned(),
                    "install".to_owned(),
                    "--python".to_owned(),
                    venv_python.to_string_lossy().into_owned(),
                    format!("{package}=={}", plan.version),
                ],
                cwd: version_dir.clone(),
                env,
                transport: AgentTransport::AGENT_TRANSPORT_ACP,
                pty_size: (80, 24),
            },
            DEP_INSTALL_TIMEOUT,
            DEP_INSTALL_MAX_OUTPUT,
        )
        .await;
    match pip_out {
        Ok(out) if out.exit_code == 0 => {}
        Ok(out) => {
            let _ = tokio::fs::remove_dir_all(&staging_dir).await;
            return Err(DaemonError::precondition(format!(
                "uv pip install failed (exit {}): {}",
                out.exit_code,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Err(err) => {
            let _ = tokio::fs::remove_dir_all(&staging_dir).await;
            return Err(err.into());
        }
    }

    let bin_subdir = if cfg!(windows) { "Scripts" } else { "bin" };
    let exe_name = if cfg!(windows) {
        format!("{package}.exe")
    } else {
        package.to_owned()
    };
    let candidate = staging_dir.join(bin_subdir).join(&exe_name);
    if !candidate.is_file() {
        let _ = tokio::fs::remove_dir_all(&staging_dir).await;
        return Err(DaemonError::precondition(format!(
            "uv install succeeded but executable `{bin_subdir}/{exe_name}` was not found"
        )));
    }

    let final_dir = version_dir.join("venv");
    atomic_replace_dir_async(&staging_dir, &final_dir).await?;

    let entry_rel = PathBuf::from(&plan.agent_id)
        .join(&plan.version)
        .join("venv")
        .join(bin_subdir)
        .join(&exe_name)
        .to_string_lossy()
        .replace('\\', "/");

    Ok(InstalledAdapterRecord {
        agent_id: plan.agent_id.clone(),
        provider_id: plan.provider_id.clone(),
        display_name: plan.display_name.clone(),
        version: plan.version.clone(),
        distribution_kind: AdapterDistributionKind::Uvx,
        target: "uvx".to_owned(),
        entry_rel_path: entry_rel,
        args: args.to_vec(),
        env: extra_env.clone(),
        sha256: None,
        installed_unix_ms: now_ms(),
    })
}

/// Computes lowercase hex SHA-256 of a file using streaming 64 KiB reads.
///
/// # Errors
/// Returns an I/O error if `path` cannot be opened or read.
pub fn compute_file_sha256(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024].into_boxed_slice();
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(hex_encode(&digest))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

fn sanitize_relative_cmd(raw: &str) -> DaemonResult<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\\') {
        return Err(DaemonError::invalid(format!(
            "invalid binary distribution cmd `{raw}`"
        )));
    }
    let path = Path::new(trimmed);
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(seg) => clean.push(seg),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(DaemonError::invalid(format!(
                    "unsafe binary distribution cmd `{raw}`"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(DaemonError::invalid(format!(
            "empty binary distribution cmd `{raw}`"
        )));
    }
    Ok(clean)
}

fn resolve_npm_package_bin_rel(staging_dir: &Path, package: &str) -> DaemonResult<PathBuf> {
    let pkg_dir = staging_dir.join("node_modules").join(package);
    let pkg_json_path = pkg_dir.join("package.json");
    let raw = std::fs::read_to_string(&pkg_json_path).map_err(|e| {
        DaemonError::precondition(format!(
            "cannot read `{}` after npm install: {e}",
            pkg_json_path.display()
        ))
    })?;
    let val: serde_json::Value = serde_json::from_str(&raw).map_err(|e| {
        DaemonError::precondition(format!("invalid package.json for {package}: {e}"))
    })?;
    let bin_rel_str = match val.get("bin") {
        Some(serde_json::Value::String(s)) => s.as_str(),
        Some(serde_json::Value::Object(map)) => map
            .values()
            .find_map(serde_json::Value::as_str)
            .ok_or_else(|| {
                DaemonError::precondition(format!("package `{package}` has empty `bin` map"))
            })?,
        _ => val
            .get("main")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                DaemonError::precondition(format!(
                    "package `{package}` declares neither `bin` nor `main` entrypoint"
                ))
            })?,
    };
    let clean_bin = sanitize_relative_cmd(bin_rel_str)?;
    let full = pkg_dir.join(&clean_bin);
    if !full.is_file() {
        return Err(DaemonError::precondition(format!(
            "declared npm entrypoint `{}` does not exist",
            full.display()
        )));
    }
    Ok(PathBuf::from("node_modules").join(package).join(clean_bin))
}

async fn atomic_replace_dir_async(staging: &Path, final_dir: &Path) -> DaemonResult<()> {
    let staging = staging.to_path_buf();
    let final_dir = final_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        if !final_dir.exists() {
            return std::fs::rename(&staging, &final_dir).map_err(|e| {
                DaemonError::Internal(format!(
                    "promote `{}` -> `{}`: {e}",
                    staging.display(),
                    final_dir.display()
                ))
            });
        }
        let parent = final_dir.parent().ok_or_else(|| {
            DaemonError::Internal(format!("`{}` has no parent dir", final_dir.display()))
        })?;
        let backup = parent.join(format!(".old-{}", uuid::Uuid::now_v7().hyphenated()));
        std::fs::rename(&final_dir, &backup)
            .map_err(|e| DaemonError::Internal(format!("backup `{}`: {e}", final_dir.display())))?;
        if let Err(err) = std::fs::rename(&staging, &final_dir) {
            let _ = std::fs::rename(&backup, &final_dir);
            return Err(DaemonError::Internal(format!(
                "promote `{}` -> `{}`: {err}",
                staging.display(),
                final_dir.display()
            )));
        }
        let _ = std::fs::remove_dir_all(&backup);
        Ok(())
    })
    .await
    .map_err(|e| DaemonError::Internal(format!("atomic replace task failed: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::AtomicBool;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use ractor::Actor;
    use soramux_core::agent::AgentCatalog;
    use soramux_core::proto::__buffa::oneof::daemon_event::Payload;
    use soramux_core::proto::{ClusterRef, DaemonEvent};
    use soramux_core::storage::{ClusterRecord, ClusterStore as _};
    use soramux_storage::{HotStore, SqliteStore};
    use soramux_transport::{LocalEndpoint, PeerIdentity, SessionTokenAuthority};
    use tokio::sync::{mpsc, watch};
    use tokio_util::sync::CancellationToken;

    use crate::actors::catalog::{AgentCatalogActor, AgentCatalogArgs};
    use crate::actors::event_bus::{EventBusActor, EventBusMsg};
    use crate::context::{ActorKind, Ctx, Federation, OciSettings, Tunables};
    use crate::registry::registry_cache_path;

    #[derive(Debug)]
    struct FixtureFetcher {
        files: HashMap<String, Vec<u8>>,
    }

    impl RegistryHttpFetcher for FixtureFetcher {
        fn fetch_to_file<'a>(
            &'a self,
            url: &'a str,
            dest: &'a Path,
            max_bytes: u64,
        ) -> Pin<Box<dyn Future<Output = DaemonResult<u64>> + Send + 'a>> {
            let data = self.files.get(url).cloned();
            let dest = dest.to_path_buf();
            let url = url.to_owned();
            Box::pin(async move {
                let bytes = data.ok_or_else(|| {
                    DaemonError::unavailable(format!("fixture URL not found: {url}"))
                })?;
                if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
                    return Err(DaemonError::precondition("fixture exceeds max_bytes"));
                }
                tokio::fs::write(&dest, &bytes)
                    .await
                    .map_err(|e| DaemonError::Internal(e.to_string()))?;
                Ok(u64::try_from(bytes.len()).unwrap_or(u64::MAX))
            })
        }
    }

    fn build_tar_gz_bytes(filename: &str, contents: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let enc = GzEncoder::new(&mut buf, Compression::default());
            let mut tar = tar::Builder::new(enc);
            let mut header = tar::Header::new_gnu();
            header.set_size(u64::try_from(contents.len()).unwrap());
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, filename, contents).unwrap();
            let enc = tar.into_inner().unwrap();
            enc.finish().unwrap();
        }
        buf
    }

    async fn start_installer_rig(
        registry_json: &str,
        fixture_files: HashMap<String, Vec<u8>>,
    ) -> (
        tempfile::TempDir,
        SharedCtx,
        Arc<AdapterInstaller>,
        mpsc::Receiver<DaemonEvent>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = registry_cache_path(dir.path());
        std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
        std::fs::write(&cache_path, registry_json).unwrap();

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
        let (catalog_tx, catalog_rx) = watch::channel(Arc::new(AgentCatalog::builtin_default()));
        let fetcher: Arc<dyn RegistryHttpFetcher> = Arc::new(FixtureFetcher {
            files: fixture_files,
        });
        let installer = Arc::new(AdapterInstaller::new(fetcher));

        let ctx: SharedCtx = Arc::new(Ctx {
            ns: soramux_core::ids::SessionId::new().to_string(),
            cluster: ClusterRef {
                cluster_id: "local".to_owned(),
                ..Default::default()
            },
            data_dir: dir.path().to_path_buf(),
            browse_roots: Vec::new(),
            home_dir: None,
            endpoint: LocalEndpoint::Unix(dir.path().join("test.sock")),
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
            adapter_installer: Arc::clone(&installer),
            profile_fs_locks: std::sync::Mutex::new(HashMap::new()),
        });

        let (event_bus, _) = Actor::spawn(
            Some(ctx.actor_name(ActorKind::EventBus)),
            EventBusActor,
            Arc::clone(&ctx),
        )
        .await
        .unwrap();
        let (_catalog_actor, _) = Actor::spawn(
            Some(ctx.actor_name(ActorKind::AgentCatalog)),
            AgentCatalogActor,
            AgentCatalogArgs {
                ctx: Arc::clone(&ctx),
                publisher: catalog_tx,
                verify_cursor_on_start: false,
            },
        )
        .await
        .unwrap();

        let (tx, rx) = mpsc::channel(64);
        let _ = call(
            &event_bus,
            |r| EventBusMsg::Subscribe {
                after_seq: 0,
                session_ids: Vec::new(),
                sink: tx,
                lagged: Arc::new(AtomicBool::new(false)),
                reply: r,
            },
            None,
        )
        .await
        .unwrap();

        (dir, ctx, installer, rx)
    }

    async fn drain_until_terminal(
        rx: &mut mpsc::Receiver<DaemonEvent>,
    ) -> Vec<AdapterInstallEvent> {
        let mut out = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let ev = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("timed out waiting for AdapterInstallEvent")
                .expect("event stream closed");
            if let Some(Payload::AdapterInstallUpdated(item)) = ev.payload {
                let terminal = matches!(
                    item.state.as_known(),
                    Some(
                        AdapterInstallState::ADAPTER_INSTALL_STATE_COMPLETED
                            | AdapterInstallState::ADAPTER_INSTALL_STATE_FAILED
                    )
                );
                out.push(*item);
                if terminal {
                    return out;
                }
            }
        }
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end fixture test exercises verified install, idempotent re-run, and unverified gate"
    )]
    async fn binary_archive_install_verifies_sha256_updates_catalog_and_handles_unverified() {
        let archive_bytes = build_tar_gz_bytes("goose", b"#!/bin/sh\necho acp\n");
        let sha = {
            let mut h = Sha256::new();
            h.update(&archive_bytes);
            hex_encode(&h.finalize())
        };
        let url = "https://releases.example.com/goose-1.2.0.tar.gz";
        let unverified_url = "https://releases.example.com/unverified-1.0.0.tar.gz";
        let bad_sha_url = "https://releases.example.com/badsha-1.0.0.tar.gz";

        let registry_json = format!(
            r#"{{
                "version": "1.0.0",
                "agents": [
                    {{
                        "id": "goose",
                        "name": "Goose",
                        "version": "1.2.0",
                        "distribution": {{
                            "binary": {{
                                "linux-x86_64": {{
                                    "archive": "{url}",
                                    "cmd": "./goose",
                                    "args": ["acp"],
                                    "sha256": "{sha}"
                                }}
                            }}
                        }}
                    }},
                    {{
                        "id": "unverified-agent",
                        "name": "Unverified",
                        "version": "1.0.0",
                        "distribution": {{
                            "binary": {{
                                "linux-x86_64": {{
                                    "archive": "{unverified_url}",
                                    "cmd": "./goose"
                                }}
                            }}
                        }}
                    }},
                    {{
                        "id": "badsha-agent",
                        "name": "BadSha",
                        "version": "1.0.0",
                        "distribution": {{
                            "binary": {{
                                "linux-x86_64": {{
                                    "archive": "{bad_sha_url}",
                                    "cmd": "./goose",
                                    "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
                                }}
                            }}
                        }}
                    }}
                ]
            }}"#
        );
        let mut files = HashMap::new();
        files.insert(url.to_owned(), archive_bytes.clone());
        files.insert(unverified_url.to_owned(), archive_bytes.clone());
        files.insert(bad_sha_url.to_owned(), archive_bytes);

        let (_dir, ctx, installer, mut rx) = start_installer_rig(&registry_json, files).await;

        // 1. Optional `registry:` prefix is stripped; install emits full progress and updates catalog.
        let resp = installer
            .start_install_for_target(
                &ctx,
                InstallAgentAdapterRequest {
                    agent_id: "registry:goose".to_owned(),
                    version: String::new(),
                    allow_unverified: false,
                    ..Default::default()
                },
                "linux-x86_64",
            )
            .await
            .unwrap();
        let job = resp.job.into_option().unwrap();
        assert_eq!(job.agent_id, "goose");
        assert_eq!(job.version, "1.2.0");

        let events = drain_until_terminal(&mut rx).await;
        let states: Vec<_> = events.iter().filter_map(|e| e.state.as_known()).collect();
        assert!(states.contains(&AdapterInstallState::ADAPTER_INSTALL_STATE_QUEUED));
        assert!(states.contains(&AdapterInstallState::ADAPTER_INSTALL_STATE_DOWNLOADING));
        assert!(states.contains(&AdapterInstallState::ADAPTER_INSTALL_STATE_VERIFYING));
        assert!(states.contains(&AdapterInstallState::ADAPTER_INSTALL_STATE_EXTRACTING));
        assert_eq!(
            states.last().copied(),
            Some(AdapterInstallState::ADAPTER_INSTALL_STATE_COMPLETED)
        );
        let goose_entry = ctx.catalog().get("registry:goose").cloned().unwrap();
        assert_eq!(
            goose_entry
                .installed_adapter
                .as_ref()
                .map(|r| r.entry_rel_path.as_str()),
            Some("goose/1.2.0/linux-x86_64/goose")
        );

        // 2. Missing sha256 fails without allow_unverified, succeeds with allow_unverified=true.
        let err = installer
            .start_install_for_target(
                &ctx,
                InstallAgentAdapterRequest {
                    agent_id: "unverified-agent".to_owned(),
                    allow_unverified: false,
                    ..Default::default()
                },
                "linux-x86_64",
            )
            .await
            .unwrap_err();
        assert!(matches!(err, DaemonError::FailedPrecondition(_)), "{err}");

        let _ = installer
            .start_install_for_target(
                &ctx,
                InstallAgentAdapterRequest {
                    agent_id: "unverified-agent".to_owned(),
                    allow_unverified: true,
                    ..Default::default()
                },
                "linux-x86_64",
            )
            .await
            .unwrap();
        let unverified_events = drain_until_terminal(&mut rx).await;
        assert_eq!(
            unverified_events.last().unwrap().state.as_known(),
            Some(AdapterInstallState::ADAPTER_INSTALL_STATE_COMPLETED)
        );

        // 3. SHA-256 mismatch emits FAILED and never writes to catalog.
        let _ = installer
            .start_install_for_target(
                &ctx,
                InstallAgentAdapterRequest {
                    agent_id: "badsha-agent".to_owned(),
                    allow_unverified: false,
                    ..Default::default()
                },
                "linux-x86_64",
            )
            .await
            .unwrap();
        let bad_events = drain_until_terminal(&mut rx).await;
        let last = bad_events.last().unwrap();
        assert_eq!(
            last.state.as_known(),
            Some(AdapterInstallState::ADAPTER_INSTALL_STATE_FAILED)
        );
        assert!(
            last.message.contains("SHA-256 mismatch"),
            "{}",
            last.message
        );
        assert!(ctx.catalog().get("registry:badsha-agent").is_none());

        ctx.shutdown.cancel();
    }
}
