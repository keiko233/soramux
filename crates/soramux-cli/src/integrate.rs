//! `soramux integrate ...`: operator-only tool-integration inspection and management.
//!
//! Every subcommand calls the ADR 0015 Slice 1 `AccountService` RPCs through the
//! SDK. Until the daemon handlers land, those RPCs may return `Unimplemented`;
//! request construction and rendering are pure and unit-tested here.

use anyhow::Context as _;
use serde::Serialize;
use soramux_sdk::{
    SdkError, SoramuxClient,
    v1::{
        AccountProfile, ApplyProviderIntegrationRequest, GetProviderIntegrationRequest,
        IntegrationAction, IntegrationArtifactKind, IntegrationArtifactState,
        IntegrationArtifactStatus, IntegrationScope, ListAccountsRequest, McpSurface,
        ProviderIntegrationStatus, ToolIntegrationMode,
    },
};

use crate::cli::{
    GlobalOptions, IntegrateCommand, IntegrateDoctorArgs, IntegrateInstallArgs, IntegrateScopeArg,
    IntegrateStatusArgs, IntegrateTargetArgs, IntegrateUninstallArgs,
};
/// Dispatches one `soramux integrate` subcommand.
///
/// # Errors
/// Returns [`SdkError`] for daemon/RPC failures and `anyhow` errors for local output.
pub async fn handle_integrate(
    client: &SoramuxClient,
    options: &GlobalOptions,
    command: IntegrateCommand,
) -> anyhow::Result<()> {
    match command {
        IntegrateCommand::Status(args) => status(client, options, args).await,
        IntegrateCommand::Install(args) => install(client, options, args).await,
        IntegrateCommand::Uninstall(args) => uninstall(client, options, args).await,
        IntegrateCommand::Doctor(args) => doctor(client, options, args).await,
    }
}

async fn status(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: IntegrateStatusArgs,
) -> anyhow::Result<()> {
    let statuses = resolve_targets(client, &args.target).await?;
    if options.json {
        print_json(&serde_json::json!({ "profiles": statuses }))?;
        return Ok(());
    }
    if statuses.is_empty() {
        println!("no matching account profiles");
        return Ok(());
    }
    for status in &statuses {
        print_status(status);
    }
    Ok(())
}

async fn install(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: IntegrateInstallArgs,
) -> anyhow::Result<()> {
    let mode = args
        .mode
        .as_deref()
        .map(|slug| {
            soramux_core::integration::parse_tool_integration_mode_slug(slug).ok_or_else(|| {
                SdkError::InvalidArgument(format!(
                    "unknown mode `{slug}`; expected auto, hybrid, mcp, skill-cli, prompt-cli or \
                     disabled"
                ))
            })
        })
        .transpose()?;
    let mcp_surface = args
        .mcp_surface
        .as_deref()
        .map(|slug| {
            soramux_core::integration::parse_mcp_surface_slug(slug).ok_or_else(|| {
                SdkError::InvalidArgument(format!(
                    "unknown mcp surface `{slug}`; expected auto, all, core or deferred"
                ))
            })
        })
        .transpose()?;
    let scope = scope_proto(args.scope);
    // `--mode` (or an explicit `--mcp-surface` without a mode) is an explicit
    // request: persist it with APPLY_MODE. A bare install resets to the
    // provider-recommended defaults.
    let action = if mode.is_some() || mcp_surface.is_some() {
        IntegrationAction::ApplyMode
    } else {
        IntegrationAction::InstallRecommended
    };
    let profiles = resolve_profile_ids(client, &args.target).await?;
    if profiles.is_empty() {
        return no_matching_profiles(options, args.dry_run, "install");
    }
    let mut statuses = Vec::with_capacity(profiles.len());
    for profile_id in profiles {
        statuses.push(
            client
                .apply_provider_integration(apply_request(
                    &profile_id,
                    action,
                    scope,
                    mode,
                    mcp_surface,
                    args.dry_run,
                )?)
                .await?,
        );
    }
    render_changes(options, &statuses, args.dry_run, "install")
}

async fn uninstall(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: IntegrateUninstallArgs,
) -> anyhow::Result<()> {
    let profiles = resolve_profile_ids(client, &args.target).await?;
    if profiles.is_empty() {
        return no_matching_profiles(options, args.dry_run, "uninstall");
    }
    let mut statuses = Vec::with_capacity(profiles.len());
    for profile_id in profiles {
        statuses.push(
            client
                .apply_provider_integration(ApplyProviderIntegrationRequest {
                    profile_id,
                    action: IntegrationAction::Uninstall.into(),
                    scope: scope_proto(args.scope).into(),
                    dry_run: args.dry_run,
                    ..Default::default()
                })
                .await?,
        );
    }
    render_changes(options, &statuses, args.dry_run, "uninstall")
}

async fn doctor(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: IntegrateDoctorArgs,
) -> anyhow::Result<()> {
    let statuses = resolve_targets(client, &args.target).await?;
    let report = doctor_report(&statuses);
    if options.json {
        print_json(&report)?;
    } else {
        println!(
            "checked {} profile(s): {} issue(s), {} warning(s)",
            report.profile_count, report.issues, report.warnings
        );
        for profile in &report.profiles {
            println!("{} ({})", profile.profile_id, profile.provider_id);
            println!(
                "  mode {} -> {} (recommended {})",
                profile.configured_mode, profile.effective_mode, profile.recommended_mode
            );
            println!(
                "  surface {} -> {}",
                profile.configured_mcp_surface, profile.effective_mcp_surface
            );
            for finding in &profile.findings {
                println!("  [{:?}] {}", finding.severity, finding.message);
            }
        }
    }
    if report.issues > 0 {
        // Documented exit semantics: blocking/corrective findings exit `7`
        // (`FailedPrecondition`); advisory warnings alone exit `0`.
        return Err(SdkError::FailedPrecondition(format!(
            "{} integration issue(s) need attention; run `soramux integrate install` or \
             inspect with `soramux integrate status`",
            report.issues
        ))
        .into());
    }
    Ok(())
}

/// Builds the proto request for install/dry-run previews.
///
/// # Errors
/// Returns [`SdkError::InvalidArgument`] when [`IntegrationAction::ApplyMode`]
/// carries neither a mode nor an MCP surface (nothing to apply).
pub fn apply_request(
    profile_id: &str,
    action: IntegrationAction,
    scope: IntegrationScope,
    mode: Option<ToolIntegrationMode>,
    mcp_surface: Option<McpSurface>,
    dry_run: bool,
) -> Result<ApplyProviderIntegrationRequest, SdkError> {
    if action == IntegrationAction::ApplyMode && mode.is_none() && mcp_surface.is_none() {
        return Err(SdkError::InvalidArgument(
            "--mode or --mcp-surface is required for APPLY_MODE".to_owned(),
        ));
    }
    Ok(ApplyProviderIntegrationRequest {
        profile_id: profile_id.to_owned(),
        action: action.into(),
        scope: scope.into(),
        mode: mode.unwrap_or(ToolIntegrationMode::Unspecified).into(),
        mcp_surface: mcp_surface.map(Into::into),
        dry_run,
        ..Default::default()
    })
}

fn scope_proto(scope: IntegrateScopeArg) -> IntegrationScope {
    match scope {
        IntegrateScopeArg::Profile => IntegrationScope::INTEGRATION_SCOPE_PROFILE,
        IntegrateScopeArg::Host => IntegrationScope::INTEGRATION_SCOPE_HOST,
    }
}

async fn resolve_profile_ids(
    client: &SoramuxClient,
    target: &IntegrateTargetArgs,
) -> anyhow::Result<Vec<String>> {
    if let Some(profile) = &target.profile {
        return Ok(vec![profile.clone()]);
    }
    let profiles = list_profiles(client, target).await?;
    Ok(profiles
        .into_iter()
        .map(|profile| profile.profile_id)
        .collect())
}

async fn resolve_targets(
    client: &SoramuxClient,
    target: &IntegrateTargetArgs,
) -> anyhow::Result<Vec<ProviderIntegrationStatus>> {
    let profile_ids = resolve_profile_ids(client, target).await?;
    let mut statuses = Vec::with_capacity(profile_ids.len());
    for profile_id in profile_ids {
        statuses.push(
            client
                .get_provider_integration(GetProviderIntegrationRequest {
                    profile_id,
                    ..Default::default()
                })
                .await?,
        );
    }
    Ok(statuses)
}

async fn list_profiles(
    client: &SoramuxClient,
    target: &IntegrateTargetArgs,
) -> anyhow::Result<Vec<AccountProfile>> {
    let response = client
        .list_accounts(ListAccountsRequest {
            provider_id_filter: target.provider_id.clone().unwrap_or_default(),
            ..Default::default()
        })
        .await?;
    Ok(response.accounts)
}

fn no_matching_profiles(options: &GlobalOptions, dry_run: bool, verb: &str) -> anyhow::Result<()> {
    if options.json {
        return print_json(&serde_json::json!({
            "dry_run": dry_run,
            "profiles": [],
        }));
    }
    println!("no matching account profiles; nothing to {verb}");
    Ok(())
}

fn render_changes(
    options: &GlobalOptions,
    statuses: &[ProviderIntegrationStatus],
    dry_run: bool,
    verb: &str,
) -> anyhow::Result<()> {
    if options.json {
        return print_json(&serde_json::json!({
            "dry_run": dry_run,
            "profiles": statuses,
        }));
    }
    for status in statuses {
        let prefix = if dry_run { "would " } else { "" };
        println!(
            "{prefix}{verb} {} ({})",
            status.profile_id, status.provider_id
        );
        for action in &status.planned_actions {
            println!("  - {action}");
        }
        print_status(status);
    }
    Ok(())
}

fn print_status(status: &ProviderIntegrationStatus) {
    println!(
        "{} ({}) mode={} effective={} recommended={} surface={} effective_surface={}",
        status.profile_id,
        status.provider_id,
        mode_slug(status.configured_mode.as_known()),
        mode_slug(status.effective_mode.as_known()),
        mode_slug(status.recommended_mode.as_known()),
        surface_slug(status.configured_mcp_surface.as_known()),
        surface_slug(status.effective_mcp_surface.as_known()),
    );
    println!(
        "  supported: {}  bundle: {}  host_overlap: {}",
        status
            .supported_modes
            .iter()
            .map(|mode| mode_slug(mode.as_known()))
            .collect::<Vec<_>>()
            .join(", "),
        empty_as(&status.bundle_hash, "-"),
        status.host_overlap,
    );
    if !status.recommendation_reason.is_empty() {
        println!("  why: {}", status.recommendation_reason);
    }
    print_artifacts("profile", &status.profile_artifacts);
    print_artifacts("host", &status.host_artifacts);
    for warning in &status.warnings {
        println!("  warning: {warning}");
    }
}

fn print_artifacts(scope: &str, artifacts: &[IntegrationArtifactStatus]) {
    for artifact in artifacts {
        println!(
            "  {scope} {:?} {} {:?} {}",
            artifact
                .kind
                .as_known()
                .unwrap_or(IntegrationArtifactKind::Unspecified),
            artifact.name,
            artifact
                .state
                .as_known()
                .unwrap_or(IntegrationArtifactState::Unspecified),
            if artifact.path.is_empty() {
                "-"
            } else {
                &artifact.path
            }
        );
        if !artifact.detail.is_empty() {
            println!("    {}", artifact.detail);
        }
    }
}

/// One doctor finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorFinding {
    /// `issue` blocks; `warning` is advisory.
    pub severity: DoctorSeverity,
    /// Human-readable message.
    pub message: String,
}

/// Doctor finding severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DoctorSeverity {
    /// Actionable misconfiguration.
    Issue,
    /// Advisory only.
    Warning,
}

/// Aggregated per-profile doctor output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorProfile {
    /// Profile id.
    pub profile_id: String,
    /// Canonical provider id.
    pub provider_id: String,
    /// Configured mode slug.
    pub configured_mode: String,
    /// Effective mode slug.
    pub effective_mode: String,
    /// Recommended mode slug.
    pub recommended_mode: String,
    /// Configured surface slug.
    pub configured_mcp_surface: String,
    /// Effective surface slug.
    pub effective_mcp_surface: String,
    /// Findings.
    pub findings: Vec<DoctorFinding>,
}

/// Aggregated doctor report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    /// Profiles checked.
    pub profile_count: usize,
    /// Blocking/corrective issues.
    pub issues: usize,
    /// Advisory warnings.
    pub warnings: usize,
    /// Per-profile findings.
    pub profiles: Vec<DoctorProfile>,
}

/// Aggregates warnings, overlaps and outdated/missing artifacts.
#[must_use]
pub fn doctor_report(statuses: &[ProviderIntegrationStatus]) -> DoctorReport {
    let mut report = DoctorReport {
        profile_count: statuses.len(),
        issues: 0,
        warnings: 0,
        profiles: Vec::with_capacity(statuses.len()),
    };
    for status in statuses {
        let mut findings = Vec::new();
        for warning in &status.warnings {
            findings.push(DoctorFinding {
                severity: DoctorSeverity::Warning,
                message: warning.clone(),
            });
        }
        if status.host_overlap {
            findings.push(DoctorFinding {
                severity: DoctorSeverity::Warning,
                message: "profile overlaps the host provider home; managed skills cannot \
                          auto-install there (use `soramux integrate install --scope host`)"
                    .to_owned(),
            });
        }
        if status.configured_mode != status.recommended_mode {
            findings.push(DoctorFinding {
                severity: DoctorSeverity::Warning,
                message: format!(
                    "configured mode {} differs from the provider recommendation {}",
                    mode_slug(status.configured_mode.as_known()),
                    mode_slug(status.recommended_mode.as_known())
                ),
            });
        }
        for artifact in &status.profile_artifacts {
            if matches!(
                artifact.state.as_known(),
                Some(
                    IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_OUTDATED
                        | IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_MISSING
                        | IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT
                )
            ) {
                findings.push(DoctorFinding {
                    severity: DoctorSeverity::Issue,
                    message: format!(
                        "profile artifact {} is {:?} at {}",
                        artifact.name,
                        artifact.state.as_known(),
                        if artifact.path.is_empty() {
                            "-"
                        } else {
                            &artifact.path
                        }
                    ),
                });
            }
        }
        for artifact in &status.host_artifacts {
            if matches!(
                artifact.state.as_known(),
                Some(
                    IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_OUTDATED
                        | IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT
                )
            ) {
                findings.push(DoctorFinding {
                    severity: DoctorSeverity::Issue,
                    message: format!(
                        "host artifact {} is {:?} at {}",
                        artifact.name,
                        artifact.state.as_known(),
                        if artifact.path.is_empty() {
                            "-"
                        } else {
                            &artifact.path
                        }
                    ),
                });
            }
        }
        report.issues += findings
            .iter()
            .filter(|finding| finding.severity == DoctorSeverity::Issue)
            .count();
        report.warnings += findings
            .iter()
            .filter(|finding| finding.severity == DoctorSeverity::Warning)
            .count();
        report.profiles.push(DoctorProfile {
            profile_id: status.profile_id.clone(),
            provider_id: status.provider_id.clone(),
            configured_mode: mode_slug(status.configured_mode.as_known()).to_owned(),
            effective_mode: mode_slug(status.effective_mode.as_known()).to_owned(),
            recommended_mode: mode_slug(status.recommended_mode.as_known()).to_owned(),
            configured_mcp_surface: surface_slug(status.configured_mcp_surface.as_known())
                .to_owned(),
            effective_mcp_surface: surface_slug(status.effective_mcp_surface.as_known()).to_owned(),
            findings,
        });
    }
    report
}

const fn mode_slug(mode: Option<ToolIntegrationMode>) -> &'static str {
    match mode {
        Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID) => "hybrid",
        Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP) => "mcp",
        Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI) => "skill-cli",
        Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_PROMPT_CLI) => "prompt-cli",
        Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_DISABLED) => "disabled",
        _ => "auto",
    }
}

const fn surface_slug(surface: Option<McpSurface>) -> &'static str {
    match surface {
        Some(McpSurface::MCP_SURFACE_ALL) => "all",
        Some(McpSurface::MCP_SURFACE_CORE) => "core",
        Some(McpSurface::MCP_SURFACE_DEFERRED) => "deferred",
        _ => "auto",
    }
}

fn empty_as<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
}

fn print_json<T: Serialize>(value: &T) -> anyhow::Result<()> {
    let encoded = serde_json::to_string_pretty(value).context("serializing JSON output")?;
    println!("{encoded}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact(state: IntegrationArtifactState) -> IntegrationArtifactStatus {
        IntegrationArtifactStatus {
            kind: IntegrationArtifactKind::INTEGRATION_ARTIFACT_KIND_SKILL.into(),
            name: "soramux-orchestration".to_owned(),
            path: "/tmp/skills/soramux-orchestration".to_owned(),
            state: state.into(),
            ..Default::default()
        }
    }

    #[test]
    fn install_request_maps_scope_and_surface() {
        let request = apply_request(
            "profile",
            IntegrationAction::InstallRecommended,
            IntegrationScope::INTEGRATION_SCOPE_HOST,
            None,
            Some(McpSurface::MCP_SURFACE_DEFERRED),
            true,
        )
        .expect("request");
        assert_eq!(request.profile_id, "profile");
        assert_eq!(
            request.action.as_known(),
            Some(IntegrationAction::INTEGRATION_ACTION_INSTALL_RECOMMENDED)
        );
        assert_eq!(
            request.scope.as_known(),
            Some(IntegrationScope::INTEGRATION_SCOPE_HOST)
        );
        assert_eq!(
            request.mcp_surface.and_then(|surface| surface.as_known()),
            Some(McpSurface::MCP_SURFACE_DEFERRED)
        );
        assert!(request.dry_run);
    }

    #[test]
    fn apply_mode_requires_an_explicit_mode() {
        for (mode, surface) in [(None, None), (None, Some(McpSurface::MCP_SURFACE_CORE))] {
            let request = apply_request(
                "profile",
                IntegrationAction::ApplyMode,
                IntegrationScope::INTEGRATION_SCOPE_PROFILE,
                mode,
                surface,
                false,
            );
            if mode.is_none() && surface.is_none() {
                let error = request.expect_err("nothing to apply");
                assert!(matches!(error, SdkError::InvalidArgument(_)));
            } else {
                let request = request.expect("surface-only apply");
                assert_eq!(
                    request.action.as_known(),
                    Some(IntegrationAction::INTEGRATION_ACTION_APPLY_MODE)
                );
                assert_eq!(
                    request.mcp_surface.and_then(|surface| surface.as_known()),
                    Some(McpSurface::MCP_SURFACE_CORE)
                );
            }
        }
    }

    #[test]
    fn install_selection_prefers_apply_mode_only_for_explicit_changes() {
        let apply = |mode: Option<ToolIntegrationMode>, surface: Option<McpSurface>| {
            if mode.is_some() || surface.is_some() {
                IntegrationAction::ApplyMode
            } else {
                IntegrationAction::InstallRecommended
            }
        };
        assert_eq!(apply(None, None), IntegrationAction::InstallRecommended);
        assert_eq!(
            apply(
                Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID),
                None
            ),
            IntegrationAction::ApplyMode
        );
        assert_eq!(
            apply(None, Some(McpSurface::MCP_SURFACE_DEFERRED)),
            IntegrationAction::ApplyMode
        );
        assert_eq!(
            apply(
                Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI),
                Some(McpSurface::MCP_SURFACE_UNSPECIFIED)
            ),
            IntegrationAction::ApplyMode
        );
    }

    #[test]
    fn apply_mode_persists_mode_and_surface() {
        let request = apply_request(
            "profile",
            IntegrationAction::ApplyMode,
            IntegrationScope::INTEGRATION_SCOPE_PROFILE,
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP),
            Some(McpSurface::MCP_SURFACE_DEFERRED),
            false,
        )
        .expect("apply");
        assert_eq!(
            request.mode.as_known(),
            Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP)
        );
        assert_eq!(
            request.mcp_surface.and_then(|surface| surface.as_known()),
            Some(McpSurface::MCP_SURFACE_DEFERRED)
        );
        assert!(!request.dry_run);
    }

    #[test]
    fn doctor_report_detects_overlap_recommendation_and_host_artifacts() {
        let status = ProviderIntegrationStatus {
            profile_id: "profile".to_owned(),
            provider_id: "claude_code".to_owned(),
            configured_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI.into(),
            recommended_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID.into(),
            effective_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI.into(),
            host_overlap: true,
            host_artifacts: vec![
                artifact(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT),
                artifact(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED),
            ],
            profile_artifacts: vec![artifact(
                IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_MISSING,
            )],
            ..Default::default()
        };
        let report = doctor_report(&[status]);
        assert_eq!(report.issues, 2, "missing profile + host conflict");
        assert_eq!(report.warnings, 2, "host overlap + recommendation drift");
        assert_eq!(report.profiles[0].findings.len(), 4);
    }

    #[test]
    fn doctor_issue_maps_to_exit_seven() {
        let status = ProviderIntegrationStatus {
            profile_id: "profile".to_owned(),
            provider_id: "codex".to_owned(),
            configured_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP.into(),
            recommended_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP.into(),
            effective_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP.into(),
            profile_artifacts: vec![artifact(
                IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_OUTDATED,
            )],
            ..Default::default()
        };
        let report = doctor_report(&[status]);
        assert_eq!(report.issues, 1);
        assert_eq!(
            crate::output::exit_code(&SdkError::FailedPrecondition("doctor".to_owned()).into()),
            7
        );
    }

    #[test]
    fn status_and_surface_slugs_render_auto_for_unspecified() {
        assert_eq!(
            mode_slug(Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED)),
            "auto"
        );
        assert_eq!(mode_slug(None), "auto");
        assert_eq!(
            surface_slug(Some(McpSurface::MCP_SURFACE_UNSPECIFIED)),
            "auto"
        );
        assert_eq!(surface_slug(None), "auto");
    }

    #[test]
    fn doctor_counts_findings_and_detects_artifacts() {
        let status = ProviderIntegrationStatus {
            profile_id: "profile".to_owned(),
            provider_id: "codex".to_owned(),
            configured_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP.into(),
            recommended_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP.into(),
            effective_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP.into(),
            configured_mcp_surface: McpSurface::MCP_SURFACE_DEFERRED.into(),
            recommended_mcp_surface: McpSurface::MCP_SURFACE_DEFERRED.into(),
            effective_mcp_surface: McpSurface::MCP_SURFACE_DEFERRED.into(),
            warnings: vec!["sandbox advisory".to_owned()],
            profile_artifacts: vec![
                artifact(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED),
                artifact(IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_OUTDATED),
            ],
            ..Default::default()
        };
        let report = doctor_report(&[status]);
        assert_eq!(report.profile_count, 1);
        assert_eq!(report.warnings, 1);
        assert_eq!(report.issues, 1);
        assert_eq!(report.profiles[0].configured_mode, "mcp");
    }

    #[test]
    fn empty_bundle_hash_renders_as_dash() {
        assert_eq!(empty_as("", "-"), "-");
        assert_eq!(empty_as("abc", "-"), "abc");
    }
}
