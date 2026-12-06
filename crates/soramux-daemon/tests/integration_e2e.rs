//! ADR 0015 daemon integration RPC E2E: provider status/apply roundtrips and the
//! host-scope skill lifecycle. Host-scope tests use an injected temp home (`DaemonConfig::home_dir`)
//! and never touch the real `$HOME`.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests panic on unexpected failures"
)]
#![allow(
    clippy::too_many_lines,
    reason = "each test is one end-to-end scenario asserted step by step"
)]

mod common;

use std::path::Path;

use common::{TestDaemon, assert_code};
use connectrpc::ErrorCode;
use soramux_proto::v1::{
    AgentProvider, ApplyProviderIntegrationRequest, CreateAccountProfileRequest,
    GetProviderIntegrationRequest, IntegrationAction, IntegrationArtifactState, IntegrationScope,
    McpSurface, ToolIntegrationMode,
};

async fn create_profile(daemon: &TestDaemon, provider: AgentProvider, name: &str) -> String {
    daemon
        .account(None)
        .create_account_profile(CreateAccountProfileRequest {
            name: name.to_owned(),
            provider: provider.into(),
            ..Default::default()
        })
        .await
        .expect("CreateAccountProfile")
        .into_owned()
        .profile_id
}

fn bundled_artifacts_all_installed(
    artifacts: &[soramux_proto::v1::IntegrationArtifactStatus],
) -> bool {
    artifacts.iter().all(|a| {
        a.state == IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED
            && a.name.starts_with("soramux-")
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_integration_status_apply_mode_dry_run_and_uninstall() {
    let daemon = TestDaemon::start_with_test_home(|config| {
        // Keep the host CLI unset so status resolution exercises the honest degradation path.
        config.mcp_command = None;
    })
    .await
    .0;
    let profile_id = create_profile(
        &daemon,
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
        "claude-a",
    )
    .await;

    let status = daemon
        .account(None)
        .get_provider_integration(GetProviderIntegrationRequest {
            profile_id: profile_id.clone(),
            ..Default::default()
        })
        .await
        .expect("GetProviderIntegration")
        .into_owned();
    assert_eq!(status.profile_id, profile_id);
    assert_eq!(status.provider_id, "claude_code");
    assert_eq!(
        status.recommended_mode.as_known(),
        Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID)
    );
    assert_eq!(
        status.recommended_mcp_surface.as_known(),
        Some(McpSurface::MCP_SURFACE_CORE)
    );
    assert_ne!(status.supported_modes.len(), 0);
    assert_ne!(status.recommendation_reason.len(), 0);
    assert_eq!(
        status.bundle_hash,
        soramux_core::integration::SKILL_BUNDLE_HASH
    );
    assert_ne!(status.profile_artifacts.len(), 0);
    assert!(!status.host_overlap, "fresh daemon profiles are isolated");

    // APPLY_MODE persists the profile preference (and materializes managed skills).
    let applied = daemon
        .account(None)
        .apply_provider_integration(ApplyProviderIntegrationRequest {
            profile_id: profile_id.clone(),
            action: IntegrationAction::INTEGRATION_ACTION_APPLY_MODE.into(),
            mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI.into(),
            mcp_surface: Some(McpSurface::MCP_SURFACE_CORE.into()),
            ..Default::default()
        })
        .await
        .expect("ApplyProviderIntegration APPLY_MODE")
        .into_owned();
    assert_eq!(
        applied.configured_mode.as_known(),
        Some(ToolIntegrationMode::TOOL_INTEGRATION_MODE_SKILL_CLI)
    );
    assert_eq!(
        applied.configured_mcp_surface.as_known(),
        Some(McpSurface::MCP_SURFACE_CORE)
    );
    assert!(bundled_artifacts_all_installed(&applied.profile_artifacts));

    // Dry-run on a second profile must not create skill directories.
    let dry_profile = create_profile(
        &daemon,
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
        "claude-dry",
    )
    .await;
    let dry = daemon
        .account(None)
        .apply_provider_integration(ApplyProviderIntegrationRequest {
            profile_id: dry_profile.clone(),
            action: IntegrationAction::INTEGRATION_ACTION_INSTALL_RECOMMENDED.into(),
            dry_run: true,
            ..Default::default()
        })
        .await
        .expect("InstallRecommended dry-run")
        .into_owned();
    assert!(!dry.planned_actions.is_empty(), "dry run plans actions");
    let profile_dir = daemon
        .account(None)
        .list_accounts(soramux_proto::v1::ListAccountsRequest::default())
        .await
        .unwrap()
        .into_owned()
        .accounts
        .into_iter()
        .find(|p| p.profile_id == dry_profile)
        .unwrap()
        .isolated_config_dir;
    assert!(
        !Path::new(&profile_dir).join("skills").exists(),
        "dry run must not materialize skills"
    );

    // UNINSTALL removes only managed bundles and reports unmanaged conflicts safely.
    // A user-authored directory using a bundle name (no ownership marker) is never deleted.
    std::fs::create_dir_all(Path::new(&profile_dir).join("skills/soramux-tasks")).unwrap();
    std::fs::write(
        Path::new(&profile_dir).join("skills/soramux-tasks/SKILL.md"),
        "user",
    )
    .unwrap();
    let uninstalled = daemon
        .account(None)
        .apply_provider_integration(ApplyProviderIntegrationRequest {
            profile_id: dry_profile.clone(),
            action: IntegrationAction::INTEGRATION_ACTION_UNINSTALL.into(),
            ..Default::default()
        })
        .await
        .expect("UNINSTALL")
        .into_owned();
    assert!(
        std::fs::read(Path::new(&profile_dir).join("skills/soramux-tasks/SKILL.md")).is_ok(),
        "uninstall must preserve unmanaged user skills"
    );
    assert!(
        uninstalled
            .profile_artifacts
            .iter()
            .any(|a| a.state
                == IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_UNMANAGED_CONFLICT),
        "user-authored soramux-* dir is reported as a conflict"
    );

    // Invalid actions are rejected.
    assert_code(
        daemon
            .account(None)
            .apply_provider_integration(ApplyProviderIntegrationRequest {
                profile_id: profile_id.clone(),
                action: IntegrationAction::INTEGRATION_ACTION_UNSPECIFIED.into(),
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_scope_install_uninstall_and_dry_run_use_injected_home() {
    let (daemon, home) = TestDaemon::start_with_test_home(|config| {
        config.mcp_command = None;
    })
    .await;
    let profile_id = create_profile(
        &daemon,
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
        "claude-host",
    )
    .await;

    let host_dir = home.join(".claude/skills");
    let dry = daemon
        .account(None)
        .apply_provider_integration(ApplyProviderIntegrationRequest {
            profile_id: profile_id.clone(),
            action: IntegrationAction::INTEGRATION_ACTION_INSTALL_RECOMMENDED.into(),
            scope: IntegrationScope::INTEGRATION_SCOPE_HOST.into(),
            dry_run: true,
            ..Default::default()
        })
        .await
        .expect("host dry-run install")
        .into_owned();
    assert_ne!(dry.planned_actions.len(), 0);
    assert!(
        !host_dir.exists(),
        "host-scope dry run must not write the injected home"
    );

    let installed = daemon
        .account(None)
        .apply_provider_integration(ApplyProviderIntegrationRequest {
            profile_id: profile_id.clone(),
            action: IntegrationAction::INTEGRATION_ACTION_INSTALL_RECOMMENDED.into(),
            scope: IntegrationScope::INTEGRATION_SCOPE_HOST.into(),
            ..Default::default()
        })
        .await
        .expect("host install")
        .into_owned();
    assert!(
        bundled_artifacts_all_installed(&installed.host_artifacts),
        "host artifacts installed under the injected home: {:?}",
        installed.host_artifacts
    );
    assert!(host_dir.join("soramux-orchestration/SKILL.md").is_file());
    assert!(!Path::new(&profile_id).exists(), "profile id is not a path");

    // A user-authored bundle name survives both install and uninstall.
    std::fs::create_dir_all(host_dir.join("soramux-user")).unwrap();
    std::fs::write(host_dir.join("soramux-user/SKILL.md"), "user").unwrap();
    let uninstalled = daemon
        .account(None)
        .apply_provider_integration(ApplyProviderIntegrationRequest {
            profile_id: profile_id.clone(),
            action: IntegrationAction::INTEGRATION_ACTION_UNINSTALL.into(),
            scope: IntegrationScope::INTEGRATION_SCOPE_HOST.into(),
            ..Default::default()
        })
        .await
        .expect("host uninstall")
        .into_owned();
    assert!(host_dir.join("soramux-user/SKILL.md").is_file());
    assert!(
        !host_dir.join("soramux-orchestration").exists(),
        "managed host bundle removed"
    );
    assert!(
        uninstalled
            .host_artifacts
            .iter()
            .all(|a| { a.state != IntegrationArtifactState::INTEGRATION_ARTIFACT_STATE_INSTALLED }),
        "managed host bundle is gone: {:?}",
        uninstalled.host_artifacts
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn player_scope_status_never_writes_host_home_when_profile_overlaps() {
    let (daemon, home) = TestDaemon::start_with_test_home(|config| {
        config.mcp_command = None;
    })
    .await;
    let host_claude = home.join(".claude");
    let profile = daemon
        .account(None)
        .create_account_profile(CreateAccountProfileRequest {
            name: "overlap".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            isolated_config_dir: host_claude.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .await
        .expect("overlap profile")
        .into_owned();
    let status = daemon
        .account(None)
        .get_provider_integration(GetProviderIntegrationRequest {
            profile_id: profile.profile_id.clone(),
            ..Default::default()
        })
        .await
        .expect("overlap status")
        .into_owned();
    assert!(status.host_overlap, "direct host home is detected");
    assert!(
        status
            .warnings
            .iter()
            .any(|w| w.contains("host provider directory")),
        "warning points at the explicit host-scope action: {:?}",
        status.warnings
    );
    assert!(
        !host_claude.join("skills/soramux-orchestration").exists(),
        "profile-scope operations never write the overlapping host home"
    );
    daemon.stop().await;
}
