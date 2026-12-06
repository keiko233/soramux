//! Daemon-side ADR 0015 tool-integration wiring: profile artifact inspection/installation,
//! host-scope skill lifecycle, and the session plan facts.
//!
//! Pure mode resolution lives in [`soramux_core::integration`]; this module supplies the
//! runtime facts (host overlap, skill presence, resolved `soramux` binaries) and performs the
//! serialized filesystem mutations. Every profile mutation runs under
//! [`crate::context::Ctx::profile_fs_lock`].

use std::path::{Path, PathBuf};

use soramux_core::agent::{AgentCatalogEntry, ProviderOverrideConfig};
use soramux_core::integration::{
    CODEX_SANDBOX_WARNING, IntegrationSource, IntegrationTier, ResolvedIntegrationPlan,
    SKILL_BUNDLE_HASH, ToolIntegrationRequest, resolve_tool_integration,
};
use soramux_core::proto::{
    AccountProfile, AgentTransport, ApplyProviderIntegrationRequest, IntegrationAction,
    IntegrationArtifactKind, IntegrationArtifactState, IntegrationArtifactStatus, IntegrationScope,
    McpSurface, ProviderIntegrationStatus, RuntimeKind, RuntimeMode, ToolIntegrationMode,
};
use soramux_core::storage::AccountStore as _;
use soramux_runtime::HostSkillsReport;
use soramux_runtime::profile_home::{
    ProfileSkillsReport, ProfileSkillsSpec, host_skills_dir, prepare_profile_skills,
    profile_skills_status,
};

use crate::context::SharedCtx;
use crate::error::{DaemonError, DaemonResult};

/// Parses the provider id of a profile (falling back to the built-in provider enum).
#[must_use]
pub fn profile_provider_id(profile: &AccountProfile) -> String {
    soramux_core::runtime::resolve_profile_provider_id(profile)
}

/// Everything the session supervisor knows before resolving a session's integration plan.
#[derive(Debug, Clone)]
pub struct SessionIntegrationFacts {
    /// Account profile the session will run under (`None` for standalone Terminal sessions).
    pub profile: Option<AccountProfile>,
    /// Effective provider id (`claude_code`, `codex`, `registry:<id>`, `custom:<slug>`, …).
    pub provider_id: String,
    /// Catalog entry for the provider, when present.
    pub entry: Option<AgentCatalogEntry>,
    /// agents.toml `[providers.<id>]` override, when present.
    pub provider_override: Option<ProviderOverrideConfig>,
    /// `CreateSessionRequest.tool_integration_mode`.
    pub requested_mode: ToolIntegrationMode,
    /// Resolved transport.
    pub transport: AgentTransport,
    /// Session runtime.
    pub runtime_kind: RuntimeKind,
    /// Effective runtime permission mode.
    pub runtime_mode: RuntimeMode,
    /// Parent session id (`""` for top-level sessions).
    pub parent_session_id: String,
    /// Delegation depth (`0` for top-level sessions).
    pub caller_depth: u32,
    /// `true` when the `soramux` CLI binary was resolved for this runtime.
    pub mcp_command_resolved: bool,
    /// `true` when `soramux` is on the ambient PATH (host degradation fallback).
    pub ambient_soramux_cli: bool,
}

/// Resolution output plus the artifact facts the supervisor/actor reuses.
#[derive(Debug, Clone)]
pub struct SessionIntegrationPlan {
    /// The resolved plan.
    pub plan: ResolvedIntegrationPlan,
    /// `true` when `prepare_profile_skills` should run (and would be safe).
    pub prepare_skills: bool,
}

/// Builds a `ProfileSkillsSpec` using the daemon's recorded home directory (never the real
/// process `$HOME`, so tests never touch a user home).
#[must_use]
pub fn profile_skills_spec(ctx: &SharedCtx, profile: &AccountProfile) -> ProfileSkillsSpec {
    let provider = profile
        .provider
        .as_known()
        .unwrap_or(soramux_core::proto::AgentProvider::AGENT_PROVIDER_CUSTOM);
    if provider == soramux_core::proto::AgentProvider::AGENT_PROVIDER_CUSTOM {
        let provider_id = profile_provider_id(profile);
        if let Some(slug) = provider_id.strip_prefix("custom:")
            && let Some(custom) = ctx.catalog().custom_agents.get(slug)
            && let Some(spec) = ProfileSkillsSpec::for_custom_agent(
                &profile.isolated_config_dir,
                slug,
                custom.skill_dir.as_deref().unwrap_or("skills"),
                None,
            )
        {
            return ProfileSkillsSpec {
                home: ctx.home_dir.clone(),
                ..spec
            };
        }
    }
    ProfileSkillsSpec {
        provider,
        custom_skill_subdir: None,
        isolated_config_dir: PathBuf::from(&profile.isolated_config_dir),
        provider_home_dir: Some(PathBuf::from(&profile.provider_home_dir))
            .filter(|p| !p.as_os_str().is_empty()),
        home: ctx.home_dir.clone(),
    }
}

/// Returns the profile's skill directory for a provider (empty when the provider has no
/// isolated skill directory). Custom agents use `<isolated>/agents/<slug>/<skill_dir>`.
#[must_use]
pub fn profile_skills_dir(ctx: &SharedCtx, profile: &AccountProfile) -> PathBuf {
    profile_skills_spec(ctx, profile)
        .isolated_skill_relative()
        .map_or_else(PathBuf::new, |rel| {
            PathBuf::from(&profile.isolated_config_dir).join(rel)
        })
}

/// Whether the resolved plan can use skills from the profile (already installed, or safe to
/// materialize).
pub fn skills_available(ctx: &SharedCtx, profile: &AccountProfile) -> bool {
    let spec = profile_skills_spec(ctx, profile);
    if spec.isolated_skill_relative().is_none() {
        return false;
    }
    let target = profile_skills_dir(ctx, profile);
    if target.as_os_str().is_empty() {
        return false;
    }
    if host_overlap(ctx, profile) {
        return false;
    }
    std::fs::read_dir(&target).is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|entry| {
            entry.file_name().to_string_lossy().starts_with("soramux-")
                && entry.path().join(".soramux-managed.json").is_file()
        })
    })
}

/// Detects whether the profile's isolated config directory overlaps a host provider home.
#[must_use]
pub fn host_overlap(ctx: &SharedCtx, profile: &AccountProfile) -> bool {
    let spec = profile_skills_spec(ctx, profile);
    let isolated = PathBuf::from(&profile.isolated_config_dir);
    if let Some(provider_home) = spec.provider_home_dir.as_deref()
        && paths_overlap(&isolated, provider_home)
    {
        return true;
    }
    if let Some(home) = ctx.home_dir.as_deref()
        && let Some(rel) = soramux_core::runtime::default_provider_home_rel_path(spec.provider)
        && paths_overlap(&isolated, &home.join(rel))
    {
        return true;
    }
    if spec.provider == soramux_core::proto::AgentProvider::AGENT_PROVIDER_ANTIGRAVITY
        && let Some(home) = ctx.home_dir.as_deref()
        && paths_overlap(&isolated, &home.join(".gemini"))
    {
        return true;
    }
    false
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

/// Inspects managed skills in a profile (dry, no writes).
///
/// # Errors
/// Returns a daemon error when the inspection fails.
pub async fn inspect_profile_skills(
    ctx: &SharedCtx,
    profile: &AccountProfile,
) -> DaemonResult<ProfileSkillsReport> {
    let spec = profile_skills_spec(ctx, profile);
    profile_skills_status(&spec)
        .await
        .map_err(|e| DaemonError::Internal(format!("inspect profile skills: {e}")))
}

/// Materializes managed skills into the profile (requires the caller to hold the profile
/// filesystem lock).
///
/// # Errors
/// Returns a daemon error when the materialization fails.
pub async fn prepare_profile_skills_locked(
    ctx: &SharedCtx,
    profile: &AccountProfile,
) -> DaemonResult<ProfileSkillsReport> {
    let spec = profile_skills_spec(ctx, profile);
    prepare_profile_skills(&spec)
        .await
        .map_err(|e| DaemonError::Internal(format!("prepare profile skills: {e}")))
}

/// Removes managed skills from a profile (requires the profile filesystem lock).
///
/// # Errors
/// Returns a daemon error when removal fails.
pub async fn remove_profile_skills_locked(
    ctx: &SharedCtx,
    profile: &AccountProfile,
) -> DaemonResult<ProfileSkillsReport> {
    let spec = profile_skills_spec(ctx, profile);
    soramux_runtime::profile_home::remove_profile_skills(&spec)
        .await
        .map_err(|e| DaemonError::Internal(format!("remove profile skills: {e}")))
}

/// Returns the host skill directory for the profile provider, if the provider has one.
#[must_use]
pub fn host_integration_skills_dir(ctx: &SharedCtx, profile: &AccountProfile) -> Option<PathBuf> {
    let provider = profile
        .provider
        .as_known()
        .unwrap_or(soramux_core::proto::AgentProvider::AGENT_PROVIDER_CUSTOM);
    let home = ctx.home_dir.as_deref()?;
    host_skills_dir(home, provider)
}

/// Whether the operator installed managed skills in the host home for this provider.
#[must_use]
pub fn host_skills_installed(ctx: &SharedCtx, profile: &AccountProfile) -> bool {
    host_integration_skills_dir(ctx, profile).is_some_and(|dir| {
        std::fs::read_dir(&dir).is_ok_and(|entries| {
            entries.filter_map(Result::ok).any(|entry| {
                entry.file_name().to_string_lossy().starts_with("soramux-")
                    && entry.path().join(".soramux-managed.json").is_file()
            })
        })
    })
}

/// Installs managed skills into the host provider home (ADR 0015 §5.4). Never edits MCP
/// configuration.
///
/// # Errors
/// Returns an error when the host directory cannot be resolved or the install fails.
pub async fn install_host_integration_skills(
    ctx: &SharedCtx,
    profile: &AccountProfile,
    dry_run: bool,
) -> DaemonResult<HostSkillsReport> {
    let dir = host_integration_skills_dir(ctx, profile)
        .ok_or_else(|| DaemonError::invalid("this provider has no host skill directory"))?;
    soramux_runtime::integration::install_host_skills(&dir, dry_run)
        .await
        .map_err(|e| DaemonError::Internal(format!("install host skills: {e}")))
}

/// Uninstalls managed skills from the host provider home (marker-verified).
///
/// # Errors
/// Returns an error when the host directory cannot be resolved or the uninstall fails.
pub async fn uninstall_host_integration_skills(
    ctx: &SharedCtx,
    profile: &AccountProfile,
    dry_run: bool,
) -> DaemonResult<HostSkillsReport> {
    let dir = host_integration_skills_dir(ctx, profile)
        .ok_or_else(|| DaemonError::invalid("this provider has no host skill directory"))?;
    soramux_runtime::integration::uninstall_host_skills(&dir, dry_run)
        .await
        .map_err(|e| DaemonError::Internal(format!("uninstall host skills: {e}")))
}

/// Resolved `soramux` binary for the requested runtime (host vs container).
#[must_use]
pub fn mcp_command_for(ctx: &SharedCtx, runtime_kind: RuntimeKind) -> Option<PathBuf> {
    match runtime_kind {
        RuntimeKind::RUNTIME_KIND_HOST => ctx.tunables.mcp_command.clone(),
        RuntimeKind::RUNTIME_KIND_PODMAN
        | RuntimeKind::RUNTIME_KIND_DOCKER
        | RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER => {
            ctx.oci.mcp_command.as_ref().map(PathBuf::from)
        }
        RuntimeKind::RUNTIME_KIND_WSL
        | RuntimeKind::RUNTIME_KIND_UNSPECIFIED
        | RuntimeKind::RUNTIME_KIND_WIN_SANDBOX
        | RuntimeKind::RUNTIME_KIND_KUBERNETES => None,
    }
}

/// True when `soramux` appears on the ambient `PATH` (fallback for host degradations).
#[must_use]
pub fn ambient_soramux_cli() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    soramux_runtime::host::find_on_path("soramux", &path, std::env::var_os("PATHEXT").as_deref())
        .is_some()
}

/// Resolves the session's integration plan from the supplied facts.
///
/// # Errors
/// Returns `INVALID_ARGUMENT` for a non-disabled mode on a Terminal session.
pub fn resolve_session_plan(
    ctx: &SharedCtx,
    facts: &SessionIntegrationFacts,
    catalog: &soramux_core::agent::AgentCatalog,
) -> DaemonResult<ResolvedIntegrationPlan> {
    Ok(resolve_session_plan_with_prepare(ctx, facts, catalog)?.0)
}

/// Resolves the plan and reports whether the caller must materialize profile skills.
///
/// # Errors
/// Returns `INVALID_ARGUMENT` for a non-disabled mode on a Terminal session.
pub fn resolve_session_plan_with_prepare(
    ctx: &SharedCtx,
    facts: &SessionIntegrationFacts,
    catalog: &soramux_core::agent::AgentCatalog,
) -> DaemonResult<(ResolvedIntegrationPlan, bool)> {
    let profile = facts.profile.as_ref();
    let provider_id = facts.provider_id.as_str();
    let mcp_command_resolved = facts.mcp_command_resolved;
    let ambient_soramux_cli = facts.ambient_soramux_cli;
    let host_overlap = profile.as_ref().is_some_and(|p| host_overlap(ctx, p));
    let host_skills_installed = profile
        .as_ref()
        .is_some_and(|p| host_skills_installed(ctx, p));
    let profile_skills_available = profile.as_ref().is_some_and(|p| skills_available(ctx, p));
    let settings = &catalog.integration;
    let custom_agent = provider_id
        .strip_prefix("custom:")
        .and_then(|slug| catalog.custom_agents.get(slug));
    let request = ToolIntegrationRequest {
        provider_id,
        provider: facts.entry.as_ref().map_or(
            soramux_core::proto::AgentProvider::AGENT_PROVIDER_CUSTOM,
            |e| e.provider,
        ),
        transport: facts.transport,
        runtime_kind: facts.runtime_kind,
        runtime_mode: facts.runtime_mode,
        parent_session_id: &facts.parent_session_id,
        requested_mode: facts.requested_mode,
        profile_mode: profile
            .and_then(|p| p.tool_integration_mode.as_known())
            .unwrap_or(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED),
        profile_surface: profile
            .and_then(|p| p.mcp_surface.as_known())
            .unwrap_or(McpSurface::MCP_SURFACE_UNSPECIFIED),
        provider_override: facts.provider_override.as_ref(),
        custom_agent,
        settings,
        mcp_command_resolved,
        ambient_soramux_cli,
        profile_skills_available,
        host_overlap,
        host_skills_installed,
    };
    let plan = resolve_tool_integration(&request)?;
    if matches!(facts.transport, AgentTransport::AGENT_TRANSPORT_TERMINAL) {
        return Ok((plan, false));
    }
    Ok(apply_auto_materialization(ctx, profile, settings, plan))
}

/// Warning appended when a session asked for managed skills but the profile cannot auto-install
/// them (isolated but `auto_install_profile_skills = false`).
pub const SKILLS_NOT_INSTALLED_WARNING: &str = "Managed skills are not installed in this profile; run 'soramux integrate install' or enable auto_install_profile_skills";

/// Records whether the resolved plan still needs the profile skill projection before spawn.
fn apply_auto_materialization(
    ctx: &SharedCtx,
    profile: Option<&AccountProfile>,
    settings: &soramux_core::agent::IntegrationSettings,
    mut plan: ResolvedIntegrationPlan,
) -> (ResolvedIntegrationPlan, bool) {
    let Some(profile) = profile else {
        return (plan, false);
    };
    if !plan.uses_skills || profile_skills_dir(ctx, profile).as_os_str().is_empty() {
        return (plan, false);
    }
    if host_overlap(ctx, profile) {
        return (plan, false);
    }
    if profile_skills_spec(ctx, profile)
        .isolated_skill_relative()
        .is_none()
    {
        return (plan, false);
    }
    if skills_available(ctx, profile) {
        return (plan, false);
    }
    if settings.auto_install_profile_skills {
        return (plan, true);
    }
    degrade(&mut plan);
    plan.push_warning(SKILLS_NOT_INSTALLED_WARNING);
    (plan, false)
}

fn degrade(plan: &mut ResolvedIntegrationPlan) {
    let next = match plan.effective_mode {
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID => {
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP
        }
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI => {
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        }
        other => other,
    };
    plan.set_effective_mode(next);
}

/// Builds the daemon-facing `SessionIntegrationFacts` and plan for a new session.
///
/// The supervisor persists the resulting `plan` fields on `Session`.
///
/// # Errors
/// Returns `INVALID_ARGUMENT` for a non-disabled mode on a Terminal session.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the daemon's prepare pipeline inputs"
)]
pub fn ensure_plan(
    ctx: &SharedCtx,
    profile: Option<&AccountProfile>,
    provider_id: &str,
    entry: Option<&AgentCatalogEntry>,
    requested_mode: ToolIntegrationMode,
    transport: AgentTransport,
    runtime_kind: RuntimeKind,
    runtime_mode: RuntimeMode,
    parent_session_id: &str,
) -> DaemonResult<ResolvedIntegrationPlan> {
    ensure_plan_with_depth(
        ctx,
        profile,
        provider_id,
        entry,
        requested_mode,
        transport,
        runtime_kind,
        runtime_mode,
        parent_session_id,
        0,
    )
}

/// Like [`ensure_plan`] with an explicit `caller_depth` for the prompt renderer.
///
/// # Errors
/// Returns `INVALID_ARGUMENT` for a non-disabled mode on a Terminal session.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the daemon's prepare pipeline inputs"
)]
pub fn ensure_plan_with_depth(
    ctx: &SharedCtx,
    profile: Option<&AccountProfile>,
    provider_id: &str,
    entry: Option<&AgentCatalogEntry>,
    requested_mode: ToolIntegrationMode,
    transport: AgentTransport,
    runtime_kind: RuntimeKind,
    runtime_mode: RuntimeMode,
    parent_session_id: &str,
    caller_depth: u32,
) -> DaemonResult<ResolvedIntegrationPlan> {
    let catalog = ctx.catalog();
    let facts = SessionIntegrationFacts {
        profile: profile.cloned(),
        provider_id: provider_id.to_owned(),
        entry: entry.cloned(),
        provider_override: catalog.provider_overrides.get(provider_id).cloned(),
        requested_mode,
        transport,
        runtime_kind,
        runtime_mode,
        parent_session_id: parent_session_id.to_owned(),
        caller_depth,
        mcp_command_resolved: mcp_command_for(ctx, runtime_kind).is_some(),
        ambient_soramux_cli: ambient_soramux_cli(),
    };
    resolve_session_plan(ctx, &facts, &catalog)
}

/// Full pre-spawn integration preparation: resolve the plan and, under the profile filesystem
/// lock, materialize managed skills when the plan needs them and auto-install is allowed.
///
/// Returns the plan plus the `<data_dir>/bin` shim directory when the plan uses the CLI.
///
/// # Errors
/// Returns the same errors as [`ensure_plan_with_depth`] plus the skill materialization error.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the daemon's prepare pipeline inputs"
)]
pub async fn prepare_session_integration(
    ctx: &SharedCtx,
    profile: Option<&AccountProfile>,
    provider_id: &str,
    entry: Option<&AgentCatalogEntry>,
    requested_mode: ToolIntegrationMode,
    transport: AgentTransport,
    runtime_kind: RuntimeKind,
    runtime_mode: RuntimeMode,
    parent_session_id: &str,
    caller_depth: u32,
) -> DaemonResult<SessionIntegrationPlan> {
    let catalog = ctx.catalog();
    let facts = SessionIntegrationFacts {
        profile: profile.cloned(),
        provider_id: provider_id.to_owned(),
        entry: entry.cloned(),
        provider_override: catalog.provider_overrides.get(provider_id).cloned(),
        requested_mode,
        transport,
        runtime_kind,
        runtime_mode,
        parent_session_id: parent_session_id.to_owned(),
        caller_depth,
        mcp_command_resolved: mcp_command_for(ctx, runtime_kind).is_some(),
        ambient_soramux_cli: ambient_soramux_cli(),
    };
    let (mut plan, prepare_skills) = resolve_session_plan_with_prepare(ctx, &facts, &catalog)?;
    if prepare_skills && let Some(profile) = profile {
        let lock = ctx.profile_fs_lock(&profile.profile_id);
        let _guard = lock.lock().await;
        match prepare_profile_skills_locked(ctx, profile).await {
            Ok(report) => {
                if report.host_overlap {
                    degrade(&mut plan);
                }
                for warning in report.warnings {
                    plan.push_warning(warning);
                }
            }
            Err(error) => {
                degrade(&mut plan);
                plan.push_warning(SKILLS_NOT_INSTALLED_WARNING);
                tracing::warn!(
                    profile_id = %profile.profile_id,
                    %error,
                    "managed skill materialization failed; tool integration degraded"
                );
            }
        }
    }
    Ok(SessionIntegrationPlan {
        plan,
        prepare_skills,
    })
}

/// `<data_dir>/bin` when the plan uses the CLI (Layer 1 PATH prepend, host runtimes only).
#[must_use]
pub fn soramux_bin_dir_for(
    data_dir: &Path,
    plan: &ResolvedIntegrationPlan,
    runtime_kind: RuntimeKind,
) -> Option<PathBuf> {
    if !plan.uses_cli || !matches!(runtime_kind, RuntimeKind::RUNTIME_KIND_HOST) {
        return None;
    }
    soramux_runtime::integration::cli_bin_shim_path(data_dir)
        .parent()
        .map(Path::to_path_buf)
}

/// Ensures the `<data_dir>/bin/soramux` shim when the plan uses the CLI; returns the PATH dir.
///
/// # Errors
/// Returns an internal error when the shim cannot be created.
pub async fn ensure_soramux_bin_dir(
    ctx: &SharedCtx,
    plan: &ResolvedIntegrationPlan,
    runtime_kind: RuntimeKind,
) -> DaemonResult<Option<PathBuf>> {
    let Some(bin_dir) = soramux_bin_dir_for(&ctx.data_dir, plan, runtime_kind) else {
        return Ok(None);
    };
    let Some(resolved) = ctx.tunables.mcp_command.clone() else {
        return Ok(None);
    };
    soramux_runtime::integration::ensure_cli_bin_shim(&ctx.data_dir, &resolved)
        .await
        .map_err(|e| DaemonError::Internal(format!("ensure soramux CLI shim: {e}")))?;
    Ok(Some(bin_dir))
}

/// Computes the daemon's artifact status for the provider of a profile.
///
/// # Errors
/// Returns an error when a skill directory cannot be inspected.
pub async fn provider_artifact_status(
    ctx: &SharedCtx,
    profile: &AccountProfile,
) -> DaemonResult<ProviderArtifacts> {
    let profile_report = inspect_profile_skills(ctx, profile).await?;
    let host_report = host_integration_artifacts(ctx, profile).await?;
    let mut profile_artifacts: Vec<IntegrationArtifactStatus> = profile_report
        .artifacts
        .iter()
        .map(soramux_runtime::SkillArtifact::to_proto)
        .collect();
    if let Some(resolved) = ctx.tunables.mcp_command.as_deref() {
        profile_artifacts.push(cli_shim_artifact(ctx, resolved).await);
    }
    Ok(ProviderArtifacts {
        profile_artifacts,
        host_artifacts: host_report,
        warnings: profile_report.warnings,
        host_overlap: profile_report.host_overlap,
    })
}

/// Artifact status grouped for `ProviderIntegrationStatus`.
#[derive(Debug, Clone, Default)]
pub struct ProviderArtifacts {
    /// Profile-scope artifacts.
    pub profile_artifacts: Vec<IntegrationArtifactStatus>,
    /// Host-scope artifacts.
    pub host_artifacts: Vec<IntegrationArtifactStatus>,
    /// Warnings from the profile inspection.
    pub warnings: Vec<String>,
    /// `true` when the profile is host-overlapping.
    pub host_overlap: bool,
}

async fn host_integration_artifacts(
    ctx: &SharedCtx,
    profile: &AccountProfile,
) -> DaemonResult<Vec<IntegrationArtifactStatus>> {
    let Some(dir) = host_integration_skills_dir(ctx, profile) else {
        return Ok(Vec::new());
    };
    let report = soramux_runtime::integration::inspect_bundled_skills(&dir)
        .await
        .map_err(|e| DaemonError::Internal(format!("inspect host skills: {e}")))?;
    Ok(report.to_proto())
}

/// Planned host-scope actions as human-readable strings for a dry run.
#[must_use]
pub fn planned_host_actions(report: &HostSkillsReport) -> Vec<String> {
    report
        .actions
        .iter()
        .filter(|action| action.changes)
        .map(|action| {
            format!(
                "{}: {} ({})",
                action.detail,
                action.path.display(),
                artifact_state_slug(action.state)
            )
        })
        .collect()
}

/// Planned profile-scope actions as human-readable strings for a dry run.
#[must_use]
pub fn planned_profile_actions(
    plan: &ResolvedIntegrationPlan,
    report: &ProfileSkillsReport,
) -> Vec<String> {
    let mut actions = Vec::new();
    actions.push(format!(
        "effective mode: {} (surface {})",
        soramux_core::integration::tool_integration_mode_slug(plan.effective_mode),
        soramux_core::integration::mcp_surface_slug(plan.mcp_surface)
    ));
    if plan.uses_skills {
        for artifact in &report.artifacts {
            actions.push(format!(
                "{} {}: {} ({})",
                if artifact.state == IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED
                {
                    "keep"
                } else {
                    "write"
                },
                artifact.name,
                artifact.path.display(),
                artifact_state_slug(artifact.state)
            ));
        }
    }
    if plan.uses_mcp {
        actions.push("mcpServers: soramux mcp (configured per session)".to_owned());
    }
    if plan.uses_cli {
        actions.push("PATH: <data_dir>/bin/soramux shim".to_owned());
    }
    actions
}

/// Stable slug for an artifact state (used in dry-run text).
#[must_use]
pub fn artifact_state_slug(state: IntegrationArtifactState) -> &'static str {
    use IntegrationArtifactState as S;
    match state {
        S::INTEGRATION_ARTIFACT_STATE_UNSPECIFIED => "unspecified",
        S::INTEGRATION_ARTIFACT_STATE_INSTALLED => "installed",
        S::INTEGRATION_ARTIFACT_STATE_OUTDATED => "outdated",
        S::INTEGRATION_ARTIFACT_STATE_MISSING => "missing",
        S::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT => "unmanaged-conflict",
        S::INTEGRATION_ARTIFACT_STATE_NOT_APPLICABLE => "not-applicable",
        S::INTEGRATION_ARTIFACT_STATE_SKIPPED_HOST_OVERLAP => "skipped-host-overlap",
    }
}

/// Appends the CLI-shim artifact to a status so operators see whether `<data_dir>/bin/soramux`
/// is present and current.
pub async fn cli_shim_artifact(ctx: &SharedCtx, resolved: &Path) -> IntegrationArtifactStatus {
    let path = soramux_runtime::integration::cli_bin_shim_path(&ctx.data_dir);
    let state =
        match soramux_runtime::integration::cli_bin_shim_state(&ctx.data_dir, resolved).await {
            Ok(report) if report.up_to_date => {
                IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED
            }
            Ok(report) if report.linked_target.is_some() => {
                IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_OUTDATED
            }
            Ok(_) => IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_MISSING,
            Err(_) => IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT,
        };
    IntegrationArtifactStatus {
        kind: IntegrationArtifactKind::INTEGRATION_ARTIFACT_KIND_CLI_SHIM.into(),
        name: "soramux".to_owned(),
        path: path.to_string_lossy().into_owned(),
        state: state.into(),
        detail: String::new(),
        ..Default::default()
    }
}

/// Bundle hash and provider recommendation helpers for `ProviderIntegrationStatus`.
#[must_use]
pub fn bundle_hash() -> &'static str {
    SKILL_BUNDLE_HASH
}

/// Supported modes for a transport (Terminal only supports `DISABLED`).
#[must_use]
pub fn supported_modes(transport: AgentTransport) -> Vec<ToolIntegrationMode> {
    if matches!(transport, AgentTransport::AGENT_TRANSPORT_TERMINAL) {
        return vec![ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED];
    }
    vec![
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED,
    ]
}

/// Scope of an integration request (`UNSPECIFIED` → `PROFILE`).
#[must_use]
pub fn effective_scope(scope: Option<IntegrationScope>) -> IntegrationScope {
    scope
        .filter(|s| !matches!(s, IntegrationScope::INTEGRATION_SCOPE_UNSPECIFIED))
        .unwrap_or(IntegrationScope::INTEGRATION_SCOPE_PROFILE)
}

/// Reason string for a provider recommendation (delegates to core).
#[must_use]
pub fn recommendation_reason(provider_id: &str) -> &'static str {
    soramux_core::integration::recommendation_reason_for(provider_id)
}

/// Warns about Codex CLI modes on a sandboxed host when the plan did not already include the
/// advisory (used by the status RPC).
#[must_use]
pub fn codex_sandbox_warning(
    runtime_kind: RuntimeKind,
    runtime_mode: RuntimeMode,
) -> Option<&'static str> {
    (matches!(runtime_kind, RuntimeKind::RUNTIME_KIND_HOST)
        && !matches!(runtime_mode, RuntimeMode::RUNTIME_MODE_FULL_ACCESS))
    .then_some(CODEX_SANDBOX_WARNING)
}

/// The mode/source pair for a status display.
#[must_use]
pub fn source_slug(source: IntegrationSource) -> &'static str {
    match source {
        IntegrationSource::SessionRequest => "session",
        IntegrationSource::Profile => "profile",
        IntegrationSource::ProviderOverride => "provider-override",
        IntegrationSource::GlobalDefault => "global-default",
        IntegrationSource::ProviderRecommendation => "recommendation",
        IntegrationSource::Fallback => "fallback",
    }
}

fn status_for_profile(
    ctx: &SharedCtx,
    profile: &AccountProfile,
    artifacts: ProviderArtifacts,
    extra_planned_actions: Vec<String>,
    dry_run: bool,
) -> DaemonResult<ProviderIntegrationStatus> {
    let provider_id = profile_provider_id(profile);
    let transport = profile_transport(ctx, profile);
    let recommended_mode = soramux_core::integration::recommended_mode_for(&provider_id, transport);
    let recommended_surface = soramux_core::integration::recommended_surface_for(&provider_id);
    let configured_mode = profile
        .tool_integration_mode
        .as_known()
        .unwrap_or(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED);
    let configured_surface = profile
        .mcp_surface
        .as_known()
        .unwrap_or(McpSurface::MCP_SURFACE_UNSPECIFIED);
    let plan = ensure_plan(
        ctx,
        Some(profile),
        &provider_id,
        ctx.catalog().get(&provider_id),
        configured_mode,
        transport,
        profile_runtime_kind(ctx, profile),
        RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
        "",
    )?;
    let mut warnings = artifacts.warnings;
    for warning in &plan.warnings {
        if !warnings.contains(warning) {
            warnings.push(warning.clone());
        }
    }
    if provider_id == "codex"
        && matches!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI
                | ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI
        )
        && let Some(warning) = codex_sandbox_warning(
            profile_runtime_kind(ctx, profile),
            RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
        )
        && !warnings.contains(&warning.to_owned())
    {
        warnings.push(warning.to_owned());
    }
    let mut planned_actions = extra_planned_actions;
    if dry_run && planned_actions.is_empty() {
        planned_actions.extend(planned_profile_actions(
            &plan,
            &ProfileSkillsReport {
                host_overlap: artifacts.host_overlap,
                artifacts: Vec::new(),
                warnings: Vec::new(),
            },
        ));
    }
    Ok(ProviderIntegrationStatus {
        profile_id: profile.profile_id.clone(),
        provider_id,
        configured_mode: configured_mode.into(),
        recommended_mode: recommended_mode.into(),
        effective_mode: plan.effective_mode.into(),
        configured_mcp_surface: configured_surface.into(),
        recommended_mcp_surface: recommended_surface.into(),
        effective_mcp_surface: plan.mcp_surface.into(),
        supported_modes: supported_modes(transport)
            .into_iter()
            .map(Into::into)
            .collect(),
        recommendation_reason: recommendation_reason(profile_provider_id(profile).as_str())
            .to_owned(),
        bundle_hash: bundle_hash().to_owned(),
        host_overlap: artifacts.host_overlap,
        profile_artifacts: artifacts.profile_artifacts,
        host_artifacts: artifacts.host_artifacts,
        warnings,
        planned_actions,
        ..Default::default()
    })
}

/// Resolved transport for a `provider_id` from the live catalog (ACP when unknown).
#[must_use]
pub fn provider_transport(ctx: &SharedCtx, provider_id: &str) -> AgentTransport {
    ctx.catalog()
        .get(provider_id)
        .map_or(AgentTransport::AGENT_TRANSPORT_ACP, |entry| entry.transport)
}

fn profile_transport(ctx: &SharedCtx, profile: &AccountProfile) -> AgentTransport {
    provider_transport(ctx, &profile_provider_id(profile))
}

fn profile_runtime_kind(_ctx: &SharedCtx, _profile: &AccountProfile) -> RuntimeKind {
    RuntimeKind::RUNTIME_KIND_HOST
}

/// Loads and returns the provider integration status for `profile_id`.
///
/// # Errors
/// `INVALID_ARGUMENT` for an empty id and `NOT_FOUND` for an unknown profile.
pub async fn get_provider_integration(
    ctx: &SharedCtx,
    profile_id: &str,
) -> DaemonResult<ProviderIntegrationStatus> {
    if profile_id.trim().is_empty() {
        return Err(DaemonError::invalid("profile_id is required"));
    }
    let profile = ctx
        .sqlite
        .get_profile(profile_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("profile `{profile_id}` not found")))?;
    let artifacts = provider_artifact_status(ctx, &profile).await?;
    status_for_profile(ctx, &profile, artifacts, Vec::new(), false)
}

/// Applies a provider integration action for `profile_id`.
///
/// `scope = UNSPECIFIED` means `PROFILE`. `HOST` installs/uninstalls managed skills in
/// `$HOME/<provider home>/<host skill dir>` only; it never edits MCP configuration.
///
/// # Errors
/// `INVALID_ARGUMENT` for unknown actions/scopes or a missing `APPLY_MODE` payload,
/// `NOT_FOUND` for an unknown profile, and provider/IO failures as `INTERNAL`.
#[expect(
    clippy::too_many_lines,
    reason = "single operator action dispatch with explicit dry-run branches"
)]
pub async fn apply_provider_integration(
    ctx: &SharedCtx,
    request: ApplyProviderIntegrationRequest,
) -> DaemonResult<ProviderIntegrationStatus> {
    if request.profile_id.trim().is_empty() {
        return Err(DaemonError::invalid("profile_id is required"));
    }
    // Serialize the read-modify-write window with skill projection for the same profile.
    let lock = ctx.profile_fs_lock(&request.profile_id);
    let _guard = lock.lock().await;
    let mut profile = ctx
        .sqlite
        .get_profile(&request.profile_id)
        .await?
        .ok_or_else(|| {
            DaemonError::not_found(format!("profile `{}` not found", request.profile_id))
        })?;
    let action = request
        .action
        .as_known()
        .unwrap_or(IntegrationAction::INTEGRATION_ACTION_UNSPECIFIED);
    let scope = effective_scope(request.scope.as_known());
    let provider_id = profile_provider_id(&profile);
    let transport = profile_transport(ctx, &profile);
    let recommended_mode = soramux_core::integration::recommended_mode_for(&provider_id, transport);
    let recommended_surface = soramux_core::integration::recommended_surface_for(&provider_id);

    if matches!(action, IntegrationAction::INTEGRATION_ACTION_UNSPECIFIED) {
        return Err(DaemonError::invalid(
            "action must be INSTALL_RECOMMENDED, APPLY_MODE or UNINSTALL",
        ));
    }

    if scope == IntegrationScope::INTEGRATION_SCOPE_HOST {
        // v1 host scope is Skills only: INSTALL_RECOMMENDED materializes host skills,
        // APPLY_MODE persists the profile preference (skills projection stays
        // profile-scoped), and UNINSTALL removes marker-owned host skills. Host scope
        // never edits MCP configuration.
        let extra_actions = match action {
            IntegrationAction::INTEGRATION_ACTION_INSTALL_RECOMMENDED => {
                let report =
                    install_host_integration_skills(ctx, &profile, request.dry_run).await?;
                let mut actions = planned_host_actions(&report);
                actions.push("host scope never edits MCP configuration (v1)".to_owned());
                actions
            }
            IntegrationAction::INTEGRATION_ACTION_APPLY_MODE => {
                let requested_mode = request
                    .mode
                    .as_known()
                    .unwrap_or(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED);
                validate_apply_mode(
                    ctx,
                    &profile,
                    transport,
                    requested_mode,
                    request.mcp_surface,
                )?;
                let mut actions;
                if request.dry_run {
                    let report = install_host_integration_skills(ctx, &profile, true).await?;
                    actions = planned_host_actions(&report);
                    actions.push("apply mode persists the profile preference; host scope only previews installed skills".to_owned());
                } else {
                    apply_mode_to_profile(
                        ctx,
                        &mut profile,
                        transport,
                        requested_mode,
                        request.mcp_surface,
                    )
                    .await?;
                    let report = install_host_integration_skills(ctx, &profile, false).await?;
                    actions = planned_host_actions(&report);
                }
                actions.push("host scope never edits MCP configuration (v1)".to_owned());
                actions
            }
            IntegrationAction::INTEGRATION_ACTION_UNINSTALL => {
                let report =
                    uninstall_host_integration_skills(ctx, &profile, request.dry_run).await?;
                let mut actions = planned_host_actions(&report);
                actions.push("host scope never edits MCP configuration (v1)".to_owned());
                actions
            }
            IntegrationAction::INTEGRATION_ACTION_UNSPECIFIED => unreachable!("validated above"),
        };
        let artifacts = provider_artifact_status(ctx, &profile).await?;
        return status_for_profile(ctx, &profile, artifacts, extra_actions, request.dry_run);
    }

    let mut extra_actions = Vec::new();
    let mut artifacts = provider_artifact_status(ctx, &profile).await?;
    match action {
        IntegrationAction::INTEGRATION_ACTION_INSTALL_RECOMMENDED => {
            if request.dry_run {
                let plan = ensure_plan(
                    ctx,
                    Some(&profile),
                    &provider_id,
                    ctx.catalog().get(&provider_id),
                    recommended_mode,
                    transport,
                    RuntimeKind::RUNTIME_KIND_HOST,
                    RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
                    "",
                )?;
                let report = inspect_profile_skills(ctx, &profile).await?;
                extra_actions = planned_profile_actions(&plan, &report);
            } else {
                profile.tool_integration_mode = recommended_mode.into();
                profile.mcp_surface = recommended_surface.into();
                ctx.sqlite
                    .upsert_profile(&profile, crate::context::now_ms())
                    .await?;
                materialize_profile_skills_if_needed(
                    ctx,
                    &profile,
                    recommended_mode,
                    &mut extra_actions,
                )
                .await?;
                artifacts = provider_artifact_status(ctx, &profile).await?;
            }
        }
        IntegrationAction::INTEGRATION_ACTION_APPLY_MODE => {
            let requested_mode = request
                .mode
                .as_known()
                .unwrap_or(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED);
            validate_apply_mode(
                ctx,
                &profile,
                transport,
                requested_mode,
                request.mcp_surface,
            )?;
            let new_mode = resolve_apply_mode(&profile, requested_mode);
            let new_surface = resolve_apply_surface(&profile, request.mcp_surface);
            if request.dry_run {
                let plan = ensure_plan(
                    ctx,
                    Some(&profile),
                    &provider_id,
                    ctx.catalog().get(&provider_id),
                    new_mode,
                    transport,
                    RuntimeKind::RUNTIME_KIND_HOST,
                    RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
                    "",
                )?;
                let report = inspect_profile_skills(ctx, &profile).await?;
                extra_actions = planned_profile_actions(&plan, &report);
            } else {
                profile.tool_integration_mode = new_mode.into();
                profile.mcp_surface = new_surface.into();
                ctx.sqlite
                    .upsert_profile(&profile, crate::context::now_ms())
                    .await?;
                if plan_uses_skills(new_mode) {
                    materialize_profile_skills_if_needed(
                        ctx,
                        &profile,
                        new_mode,
                        &mut extra_actions,
                    )
                    .await?;
                }
                artifacts = provider_artifact_status(ctx, &profile).await?;
            }
        }
        IntegrationAction::INTEGRATION_ACTION_UNINSTALL => {
            if request.dry_run {
                let report = inspect_profile_skills(ctx, &profile).await?;
                extra_actions.extend(report.artifacts.iter().map(|artifact| {
                    format!(
                        "remove {}: {} ({})",
                        artifact.name,
                        artifact.path.display(),
                        artifact_state_slug(artifact.state)
                    )
                }));
                extra_actions.insert(0, "dry run: no files were removed".to_owned());
            } else {
                let report = remove_profile_skills_locked(ctx, &profile).await?;
                extra_actions.extend(report.artifacts.iter().map(|artifact| {
                    format!(
                        "remove {}: {} ({})",
                        artifact.name,
                        artifact.path.display(),
                        artifact_state_slug(artifact.state)
                    )
                }));
                artifacts = provider_artifact_status(ctx, &profile).await?;
            }
        }
        IntegrationAction::INTEGRATION_ACTION_UNSPECIFIED => unreachable!("validated above"),
    }
    if request.dry_run && extra_actions.is_empty() {
        extra_actions.push("dry run: no files were written".to_owned());
    }
    status_for_profile(ctx, &profile, artifacts, extra_actions, request.dry_run)
}

fn resolve_apply_mode(
    profile: &AccountProfile,
    requested_mode: ToolIntegrationMode,
) -> ToolIntegrationMode {
    if matches!(
        requested_mode,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED
    ) {
        profile
            .tool_integration_mode
            .as_known()
            .unwrap_or(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED)
    } else {
        requested_mode
    }
}

fn resolve_apply_surface(
    profile: &AccountProfile,
    requested_surface: Option<buffa::EnumValue<McpSurface>>,
) -> McpSurface {
    match requested_surface.and_then(|surface| surface.as_known()) {
        Some(surface) => surface,
        None => profile
            .mcp_surface
            .as_known()
            .unwrap_or(McpSurface::MCP_SURFACE_UNSPECIFIED),
    }
}

fn validate_apply_mode(
    _ctx: &SharedCtx,
    _profile: &AccountProfile,
    transport: AgentTransport,
    requested_mode: ToolIntegrationMode,
    requested_surface: Option<buffa::EnumValue<McpSurface>>,
) -> DaemonResult<()> {
    if matches!(
        requested_mode,
        ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED
    ) && requested_surface
        .and_then(|s| s.as_known())
        .is_none_or(|s| matches!(s, McpSurface::MCP_SURFACE_UNSPECIFIED))
    {
        return Err(DaemonError::invalid(
            "APPLY_MODE requires a mode or mcp_surface",
        ));
    }
    if matches!(transport, AgentTransport::AGENT_TRANSPORT_TERMINAL)
        && !matches!(
            requested_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED
                | ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
        )
    {
        return Err(DaemonError::invalid(
            "Terminal sessions only support DISABLED tool integration",
        ));
    }
    Ok(())
}

async fn apply_mode_to_profile(
    ctx: &SharedCtx,
    profile: &mut AccountProfile,
    transport: AgentTransport,
    requested_mode: ToolIntegrationMode,
    requested_surface: Option<buffa::EnumValue<McpSurface>>,
) -> DaemonResult<()> {
    validate_apply_mode(ctx, profile, transport, requested_mode, requested_surface)?;
    profile.tool_integration_mode = resolve_apply_mode(profile, requested_mode).into();
    profile.mcp_surface = resolve_apply_surface(profile, requested_surface).into();
    ctx.sqlite
        .upsert_profile(profile, crate::context::now_ms())
        .await?;
    Ok(())
}

async fn materialize_profile_skills_if_needed(
    ctx: &SharedCtx,
    profile: &AccountProfile,
    mode: ToolIntegrationMode,
    extra_actions: &mut Vec<String>,
) -> DaemonResult<()> {
    if !plan_uses_skills(mode) {
        return Ok(());
    }
    let skills_dir = profile_skills_dir(ctx, profile);
    if skills_dir.as_os_str().is_empty() {
        extra_actions.push("profile provider has no managed skill directory".to_owned());
        return Ok(());
    }
    if host_overlap(ctx, profile) {
        extra_actions.push(
            "profile uses a host provider directory; managed skills were not written".to_owned(),
        );
        return Ok(());
    }
    let report = prepare_profile_skills_locked(ctx, profile).await?;
    extra_actions.extend(report.artifacts.iter().map(|artifact| {
        format!(
            "{}: {} ({})",
            artifact.name,
            artifact.path.display(),
            artifact_state_slug(artifact.state)
        )
    }));
    Ok(())
}

fn plan_uses_skills(mode: ToolIntegrationMode) -> bool {
    soramux_core::integration::uses_skills(mode)
}

/// MCP tier for a plan (`worker` for delegated children).
#[must_use]
pub fn tier_slug(tier: IntegrationTier) -> &'static str {
    match tier {
        IntegrationTier::Full => "full",
        IntegrationTier::Worker => "worker",
    }
}

/// Tests the session-level plan resolution helpers against the built-in catalog.
#[cfg(test)]
mod tests {
    use soramux_core::agent::AgentCatalog;
    use soramux_core::proto::{AgentProvider, AgentTransport, RuntimeKind, RuntimeMode};

    use super::*;

    fn facts(
        provider_id: &str,
        requested_mode: ToolIntegrationMode,
        transport: AgentTransport,
    ) -> SessionIntegrationFacts {
        SessionIntegrationFacts {
            profile: None,
            provider_id: provider_id.to_owned(),
            entry: None,
            provider_override: None,
            requested_mode,
            transport,
            runtime_kind: RuntimeKind::RUNTIME_KIND_HOST,
            runtime_mode: RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
            parent_session_id: String::new(),
            caller_depth: 0,
            mcp_command_resolved: false,
            ambient_soramux_cli: false,
        }
    }

    #[tokio::test]
    async fn terminal_hard_gate_rejects_active_modes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = crate::test_support::test_ctx(dir.path()).await;
        let catalog = AgentCatalog::builtin_default();
        let error = resolve_session_plan(
            &ctx,
            &facts(
                "claude_code",
                ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID,
                AgentTransport::AGENT_TRANSPORT_TERMINAL,
            ),
            &catalog,
        )
        .expect_err("active Terminal integration is invalid");
        assert!(
            error
                .to_string()
                .contains("cannot be used with AGENT_TRANSPORT_TERMINAL"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn child_sessions_resolve_worker_tierness_and_delegate_disabled_fallback() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = crate::test_support::test_ctx(dir.path()).await;
        let catalog = AgentCatalog::builtin_default();
        let mut child = facts(
            "claude_code",
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED,
            AgentTransport::AGENT_TRANSPORT_ACP,
        );
        child.parent_session_id = "parent".to_owned();
        child.caller_depth = 1;
        let plan = resolve_session_plan(&ctx, &child, &catalog).expect("child plan");
        assert_eq!(plan.tier, IntegrationTier::Worker);
        // No resolved MCP command and no ambient CLI degrades the active child to DISABLED
        // (delegation only guarantees a non-DISABLED *preference*, not a token when the
        // runtime cannot reach the daemon).
        assert_eq!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
        );

        let mut delegate_disabled = facts(
            "claude_code",
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED,
            AgentTransport::AGENT_TRANSPORT_ACP,
        );
        delegate_disabled.parent_session_id = "parent".to_owned();
        delegate_disabled.mcp_command_resolved = true;
        let plan = resolve_session_plan(&ctx, &delegate_disabled, &catalog)
            .expect("delegated child cannot be DISABLED");
        assert_ne!(
            plan.effective_mode,
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED
        );
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("Delegated subagent"))
        );
    }

    #[test]
    fn provider_recommendations_surface_core_and_deferred() {
        assert_eq!(
            soramux_core::integration::recommended_mode_for(
                "claude_code",
                AgentTransport::AGENT_TRANSPORT_ACP
            ),
            ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID
        );
        assert_eq!(
            soramux_core::integration::recommended_surface_for("codex"),
            McpSurface::MCP_SURFACE_DEFERRED
        );
        assert!(tier_slug(IntegrationTier::Worker).eq("worker"));
        assert_eq!(
            profile_provider_id(&AccountProfile {
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                ..Default::default()
            }),
            "claude_code"
        );
    }
}
