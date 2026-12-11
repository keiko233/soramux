// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-repo workspace topologies, TOFU `soramux.toml` lifecycle hooks, worktree handoff,
//! and automated quota failover policies (ADR 0019).

#[path = "multi_repo_hooks_engine.rs"]
mod multi_repo_hooks_engine;

use std::path::PathBuf;

use connectrpc::{ConnectError, RequestContext, Response, ServiceRequest, ServiceResult};
use soramux_core::agent::validate_identifier_segment;
use soramux_core::proto::{
    AccountFailoverPolicy, AddProjectRepositoryRequest, ApproveProjectConfigRequest, Empty,
    GetAccountFailoverPoliciesResponse, HandoffToWorktreeRequest, Project, ProjectActionState,
    ProjectRepository, QuotaFailoverTriggered, RemoveProjectRepositoryRequest,
    RunProjectActionRequest, Session, StopProjectActionRequest,
};
use soramux_core::storage::ProjectStore as _;

use crate::context::{SharedCtx, now_ms};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::Caller;
use crate::rpc::account::AccountRpc;
use crate::rpc::session::SessionRpc;
use crate::rpc::workspace::WorkspaceRpc;

pub(crate) use self::multi_repo_hooks_engine::{
    MAX_PROJECT_REPOSITORIES, SORAMUX_TOML_FILE, enrich_project, evaluate_quota_failover,
    handoff_session_worktree, inspect_project_soramux_toml, run_project_action,
    stop_project_action, validate_canonical_git_repo, validate_failover_policy_input,
};

fn require_account_operator(ctx: &RequestContext) -> Result<(), ConnectError> {
    match Caller::of(ctx) {
        Caller::Operator | Caller::Peer(_) => Ok(()),
        Caller::Agent(_) | Caller::PairingPeer { .. } => Err(ConnectError::permission_denied(
            "procedure is restricted to operators",
        )),
    }
}

impl WorkspaceRpc {
    pub(crate) async fn handle_add_project_repository(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, AddProjectRepositoryRequest>,
    ) -> ServiceResult<Project> {
        let owned = request.to_owned_message();
        self.add_project_repository_inner(ctx, owned)
            .await
            .map(Response::new)
    }

    pub(crate) async fn add_project_repository_inner(
        &self,
        ctx: &RequestContext,
        request: AddProjectRepositoryRequest,
    ) -> Result<Project, ConnectError> {
        Self::require_operator(ctx)?;
        let project_id = request.project_id.trim();
        if project_id.is_empty() {
            return Err(ConnectError::invalid_argument("project_id is required"));
        }
        let alias = request.alias.trim();
        validate_identifier_segment("alias", alias)
            .map_err(|err| ConnectError::invalid_argument(format!("invalid alias: {err}")))?;

        let project = self
            .ctx
            .sqlite
            .get_project(project_id)
            .await
            .map_err(DaemonError::from)?
            .ok_or_else(|| ConnectError::not_found(format!("project `{project_id}` not found")))?;

        let existing = self
            .ctx
            .sqlite
            .list_project_repositories(project_id)
            .await
            .map_err(DaemonError::from)?;
        let is_update = existing.iter().any(|r| r.alias == alias);
        if !is_update && existing.len() >= MAX_PROJECT_REPOSITORIES {
            return Err(ConnectError::resource_exhausted(format!(
                "project `{project_id}` already has the maximum of {MAX_PROJECT_REPOSITORIES} repositories"
            )));
        }

        let (canonical_root, default_branch) =
            validate_canonical_git_repo(&request.repo_root).await?;

        self.ctx
            .sqlite
            .upsert_project_repository(
                project_id,
                &ProjectRepository {
                    alias: alias.to_owned(),
                    repo_root: canonical_root.to_string_lossy().into_owned(),
                    default_branch,
                    ..Default::default()
                },
            )
            .await
            .map_err(DaemonError::from)?;

        enrich_project(&self.ctx.sqlite, project)
            .await
            .map_err(ConnectError::from)
    }

    pub(crate) async fn handle_remove_project_repository(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, RemoveProjectRepositoryRequest>,
    ) -> ServiceResult<Project> {
        let owned = request.to_owned_message();
        self.remove_project_repository_inner(ctx, owned)
            .await
            .map(Response::new)
    }

    pub(crate) async fn remove_project_repository_inner(
        &self,
        ctx: &RequestContext,
        request: RemoveProjectRepositoryRequest,
    ) -> Result<Project, ConnectError> {
        Self::require_operator(ctx)?;
        let project_id = request.project_id.trim();
        let alias = request.alias.trim();
        if project_id.is_empty() {
            return Err(ConnectError::invalid_argument("project_id is required"));
        }
        if alias.is_empty() {
            return Err(ConnectError::invalid_argument("alias is required"));
        }

        let project = self
            .ctx
            .sqlite
            .get_project(project_id)
            .await
            .map_err(DaemonError::from)?
            .ok_or_else(|| ConnectError::not_found(format!("project `{project_id}` not found")))?;

        let removed = self
            .ctx
            .sqlite
            .remove_project_repository(project_id, alias)
            .await
            .map_err(DaemonError::from)?;
        if !removed {
            return Err(ConnectError::not_found(format!(
                "repository alias `{alias}` is not attached to project `{project_id}`"
            )));
        }

        enrich_project(&self.ctx.sqlite, project)
            .await
            .map_err(ConnectError::from)
    }

    pub(crate) async fn handle_approve_project_config(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, ApproveProjectConfigRequest>,
    ) -> ServiceResult<Project> {
        let owned = request.to_owned_message();
        self.approve_project_config_inner(ctx, owned)
            .await
            .map(Response::new)
    }

    pub(crate) async fn approve_project_config_inner(
        &self,
        ctx: &RequestContext,
        request: ApproveProjectConfigRequest,
    ) -> Result<Project, ConnectError> {
        Self::require_operator(ctx)?;
        let project_id = request.project_id.trim();
        if project_id.is_empty() {
            return Err(ConnectError::invalid_argument("project_id is required"));
        }

        let project = self
            .ctx
            .sqlite
            .get_project(project_id)
            .await
            .map_err(DaemonError::from)?
            .ok_or_else(|| ConnectError::not_found(format!("project `{project_id}` not found")))?;

        let root_path = PathBuf::from(&project.repo_root);
        let (actual_sha256, parsed_res) = inspect_project_soramux_toml(&root_path)
            .await
            .map_err(ConnectError::from)?
            .ok_or_else(|| {
                ConnectError::not_found(format!(
                    "no `{SORAMUX_TOML_FILE}` found in `{}`",
                    root_path.display()
                ))
            })?;

        let _validated = parsed_res.map_err(ConnectError::invalid_argument)?;

        let expected = request.expected_sha256.trim();
        if !expected.is_empty() && !expected.eq_ignore_ascii_case(&actual_sha256) {
            return Err(ConnectError::failed_precondition(format!(
                "{SORAMUX_TOML_FILE} digest mismatch: expected `{expected}`, found `{actual_sha256}`"
            )));
        }

        self.ctx
            .sqlite
            .set_project_config_approval(project_id, &actual_sha256, now_ms())
            .await
            .map_err(DaemonError::from)?;

        enrich_project(&self.ctx.sqlite, project)
            .await
            .map_err(ConnectError::from)
    }

    pub(crate) async fn handle_run_project_action(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, RunProjectActionRequest>,
    ) -> ServiceResult<ProjectActionState> {
        let owned = request.to_owned_message();
        self.run_project_action_inner(ctx, owned)
            .await
            .map(Response::new)
    }

    pub(crate) async fn run_project_action_inner(
        &self,
        ctx: &RequestContext,
        request: RunProjectActionRequest,
    ) -> Result<ProjectActionState, ConnectError> {
        Self::require_operator(ctx)?;
        run_project_action(&self.ctx, &request.session_id, &request.action_id).await
    }

    pub(crate) async fn handle_stop_project_action(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, StopProjectActionRequest>,
    ) -> ServiceResult<ProjectActionState> {
        let owned = request.to_owned_message();
        self.stop_project_action_inner(ctx, owned)
            .await
            .map(Response::new)
    }

    pub(crate) async fn stop_project_action_inner(
        &self,
        ctx: &RequestContext,
        request: StopProjectActionRequest,
    ) -> Result<ProjectActionState, ConnectError> {
        Self::require_operator(ctx)?;
        stop_project_action(&self.ctx, &request.session_id, &request.action_id).await
    }
}

impl SessionRpc {
    pub(crate) async fn handle_handoff_to_worktree(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, HandoffToWorktreeRequest>,
    ) -> ServiceResult<Session> {
        let owned = request.to_owned_message();
        self.handoff_to_worktree_inner(ctx, owned)
            .await
            .map(Response::new)
    }

    pub(crate) async fn handoff_to_worktree_inner(
        &self,
        ctx: &RequestContext,
        request: HandoffToWorktreeRequest,
    ) -> Result<Session, ConnectError> {
        Self::require_operator(ctx)?;
        handoff_session_worktree(
            &self.ctx,
            &request.session_id,
            request.to_worktree,
            &request.branch_name,
        )
        .await
    }
}

impl AccountRpc {
    pub(crate) async fn handle_get_account_failover_policies(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<GetAccountFailoverPoliciesResponse> {
        self.get_account_failover_policies_inner(ctx)
            .await
            .map(Response::new)
    }

    pub(crate) async fn get_account_failover_policies_inner(
        &self,
        ctx: &RequestContext,
    ) -> Result<GetAccountFailoverPoliciesResponse, ConnectError> {
        require_account_operator(ctx)?;
        let policies = self
            .ctx
            .sqlite
            .list_account_failover_policies()
            .await
            .map_err(DaemonError::from)?;
        Ok(GetAccountFailoverPoliciesResponse {
            policies,
            ..Default::default()
        })
    }

    pub(crate) async fn handle_set_account_failover_policy(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, AccountFailoverPolicy>,
    ) -> ServiceResult<AccountFailoverPolicy> {
        let owned = request.to_owned_message();
        self.set_account_failover_policy_inner(ctx, owned)
            .await
            .map(Response::new)
    }

    pub(crate) async fn set_account_failover_policy_inner(
        &self,
        ctx: &RequestContext,
        mut policy: AccountFailoverPolicy,
    ) -> Result<AccountFailoverPolicy, ConnectError> {
        require_account_operator(ctx)?;
        let provider_id = validate_failover_policy_input(&policy)?;
        policy.provider_id = provider_id;
        let saved = self
            .ctx
            .sqlite
            .upsert_account_failover_policy(&policy, now_ms())
            .await
            .map_err(DaemonError::from)?;
        Ok(saved)
    }
}

/// Evaluates quota auto-failover for `session_id` at the current wall-clock time (`jiff::Timestamp::now`).
#[allow(
    dead_code,
    reason = "exposed as a daemon-internal failover evaluation entrypoint for 429 and quota probe hooks"
)]
pub(crate) async fn trigger_session_quota_failover(
    ctx: &SharedCtx,
    session_id: &str,
    reason: &str,
) -> DaemonResult<Option<QuotaFailoverTriggered>> {
    evaluate_quota_failover(ctx, session_id, reason, jiff::Timestamp::now()).await
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::too_many_lines,
    reason = "integration-style unit tests exercise multi-step TOFU, git handoff, and quota failover scenarios"
)]
mod tests {
    use std::path::Path;
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use buffa::Message as _;
    use connectrpc::{ErrorCode, RequestContext};
    use ractor::{Actor, ActorRef};
    use soramux_core::auth::SessionTokenClaims;
    use soramux_core::proto::__buffa::oneof::daemon_event::Payload;
    use soramux_core::proto::{
        AccountFailoverPolicy, AccountProfile, AddProjectRepositoryRequest, AgentProvider,
        AgentTransport, ApproveProjectConfigRequest, HandoffToWorktreeRequest, Project,
        ProjectKind, QuotaSnapshot, QuotaWindow, RemoveProjectRepositoryRequest,
        RunProjectActionRequest, RuntimeKind, Session, SessionStatus, StopProjectActionRequest,
    };
    use soramux_core::storage::{
        AccountStore as _, ProjectStore as _, QuotaCacheEntry, QuotaCacheStore as _,
        SessionStore as _,
    };
    use tokio::sync::mpsc;

    use super::multi_repo_hooks_engine::{
        UNAPPROVED_CONFIG_ERROR, build_port_env_vars, compute_port_slot, evaluate_quota_failover,
        parse_soramux_toml,
    };
    use crate::actors::event_bus::{EventBusActor, EventBusMsg};
    use crate::context::{ActorKind, SharedCtx, call};
    use crate::rpc::Caller;
    use crate::rpc::account::AccountRpc;
    use crate::rpc::session::SessionRpc;
    use crate::rpc::workspace::WorkspaceRpc;
    use crate::test_support::test_ctx;

    fn git_init_with_commit(repo_dir: &Path, initial_file: (&str, &str)) {
        std::fs::create_dir_all(repo_dir).expect("create repo dir");
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(repo_dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "keiko233")
                .env("GIT_AUTHOR_EMAIL", "i@majokeiko.com")
                .env("GIT_COMMITTER_NAME", "keiko233")
                .env("GIT_COMMITTER_EMAIL", "i@majokeiko.com")
                .status()
                .expect("spawn git");
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-b", "main"]);
        std::fs::write(repo_dir.join(initial_file.0), initial_file.1).expect("write seed file");
        run(&["add", "."]);
        run(&["commit", "-m", "chore: initial commit"]);
    }

    async fn spawn_event_bus(
        ctx: &SharedCtx,
    ) -> (
        ActorRef<EventBusMsg>,
        mpsc::Receiver<soramux_core::proto::DaemonEvent>,
    ) {
        let (bus, _handle) = Actor::spawn(
            Some(ctx.actor_name(ActorKind::EventBus)),
            EventBusActor,
            SharedCtx::clone(ctx),
        )
        .await
        .expect("spawn event bus");
        let (tx, rx) = mpsc::channel(128);
        let _replayed = call(
            &bus,
            |reply| EventBusMsg::Subscribe {
                after_seq: 0,
                session_ids: Vec::new(),
                sink: tx,
                lagged: Arc::new(AtomicBool::new(false)),
                reply,
            },
            None,
        )
        .await
        .expect("subscribe event bus");
        (bus, rx)
    }

    async fn flush_event_bus(bus: &ActorRef<EventBusMsg>) {
        let _seq = call(bus, |reply| EventBusMsg::LatestSeq { reply }, None)
            .await
            .expect("flush event bus");
    }

    async fn seed_profile_and_session(
        ctx: &SharedCtx,
        profile_id: &str,
        session_id: &str,
        project_id: &str,
        working_dir: &Path,
        is_worktree: bool,
    ) {
        ctx.sqlite
            .upsert_profile(
                &AccountProfile {
                    profile_id: profile_id.to_owned(),
                    cluster_id: "local".to_owned(),
                    name: profile_id.to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                    provider_id: "claude_code".to_owned(),
                    isolated_config_dir: ctx
                        .data_dir
                        .join(profile_id)
                        .to_string_lossy()
                        .into_owned(),
                    auth_ready: true,
                    enabled: true,
                    created_unix_ms: 1_000,
                    ..Default::default()
                },
                1_000,
            )
            .await
            .expect("seed profile");

        ctx.sqlite
            .upsert_session(
                &Session {
                    session_id: session_id.to_owned(),
                    cluster_id: "local".to_owned(),
                    title: "PR05 Test Session".to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                    provider_id: "claude_code".to_owned(),
                    profile_id: profile_id.to_owned(),
                    runtime_kind: RuntimeKind::RUNTIME_KIND_HOST.into(),
                    project_id: project_id.to_owned(),
                    working_dir: working_dir.to_string_lossy().into_owned(),
                    git_branch: "main".to_owned(),
                    is_worktree,
                    status: SessionStatus::SESSION_STATUS_IDLE.into(),
                    transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                    created_unix_ms: 1_000,
                    updated_unix_ms: 1_000,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .expect("seed session");
    }

    #[test]
    fn port_slot_is_zero_for_main_checkout_and_deterministic_for_worktrees() {
        assert_eq!(compute_port_slot(false, None), 0);
        assert_eq!(compute_port_slot(false, Some("feat-auth")), 0);

        let slot_a1 = compute_port_slot(true, Some("feat-auth"));
        let slot_a2 = compute_port_slot(true, Some("feat-auth"));
        let slot_b = compute_port_slot(true, Some("feat-billing"));
        assert!((1..=99).contains(&slot_a1));
        assert!((1..=99).contains(&slot_b));
        assert_eq!(slot_a1, slot_a2);
        assert_ne!(slot_a1, slot_b);

        let raw = r"
[ports]
base_offset = 100
stride = 10
PORT = 3000
VITE_PORT = 5173
";
        let cfg = parse_soramux_toml(raw).expect("parse soramux.toml");
        let main_env = build_port_env_vars(&cfg, false, None);
        assert_eq!(
            main_env.get("SORAMUX_PORT_SLOT").map(String::as_str),
            Some("0")
        );
        assert_eq!(main_env.get("PORT").map(String::as_str), Some("3100"));
        assert_eq!(main_env.get("VITE_PORT").map(String::as_str), Some("5273"));

        let wt_env = build_port_env_vars(&cfg, true, Some("feat-auth"));
        let expected_port = 3000 + 100 + u32::from(slot_a1) * 10;
        assert_eq!(
            wt_env.get("SORAMUX_PORT_SLOT").map(String::as_str),
            Some(slot_a1.to_string().as_str())
        );
        assert_eq!(
            wt_env.get("PORT").map(String::as_str),
            Some(expected_port.to_string().as_str())
        );
        assert_eq!(
            wt_env.get("SORAMUX_PORT_PORT").map(String::as_str),
            Some(expected_port.to_string().as_str())
        );
    }

    #[tokio::test]
    async fn tofu_approval_blocks_unapproved_or_edited_soramux_toml_and_runs_actions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_ctx(dir.path()).await;
        let (bus, mut events_rx) = spawn_event_bus(&ctx).await;

        let repo = dir.path().join("app-repo");
        git_init_with_commit(&repo, ("README.md", "# App\n"));
        let out_marker = dir.path().join("port-output.txt");
        let toml_v1 = format!(
            r#"
[ports]
stride = 10
PORT = 4000

[actions.dev]
label = "Dev Server"
command = "printf '%s:%s' \"$SORAMUX_PORT_SLOT\" \"$PORT\" > '{}' && sleep 30"
"#,
            out_marker.display()
        );
        std::fs::write(repo.join("soramux.toml"), &toml_v1).expect("write soramux.toml v1");

        ctx.sqlite
            .upsert_project(
                &Project {
                    project_id: "proj-tofu".to_owned(),
                    cluster_id: "local".to_owned(),
                    name: "App".to_owned(),
                    repo_root: repo.to_string_lossy().into_owned(),
                    default_runtime: RuntimeKind::RUNTIME_KIND_HOST.into(),
                    ..Default::default()
                },
                None,
                1_000,
            )
            .await
            .expect("seed project");

        let wt_dir = repo.join(".worktree").join("feat-slot");
        std::fs::create_dir_all(&wt_dir).expect("create fake wt dir");
        seed_profile_and_session(&ctx, "prof-1", "sess-tofu", "proj-tofu", &wt_dir, true).await;

        let ws_rpc = WorkspaceRpc::new(&ctx);
        let op_ctx = RequestContext::default();

        // 1. Scoped agent tokens MUST be rejected on ApproveProjectConfig with PermissionDenied.
        let mut agent_ctx = RequestContext::default();
        agent_ctx
            .extensions_mut()
            .insert(Caller::Agent(SessionTokenClaims {
                cluster_id: "local".to_owned(),
                session_id: "sess-tofu".to_owned(),
                project_id: Some("proj-tofu".to_owned()),
                expires_unix_ms: i64::MAX,
            }));
        let agent_err = ws_rpc
            .approve_project_config_inner(
                &agent_ctx,
                ApproveProjectConfigRequest {
                    project_id: "proj-tofu".to_owned(),
                    expected_sha256: String::new(),
                    ..Default::default()
                },
            )
            .await
            .expect_err("agent token must be denied");
        assert_eq!(agent_err.code, ErrorCode::PermissionDenied);

        // 2. Unapproved soramux.toml MUST refuse RunProjectAction with exact FailedPrecondition.
        let unapproved_err = ws_rpc
            .run_project_action_inner(
                &op_ctx,
                RunProjectActionRequest {
                    session_id: "sess-tofu".to_owned(),
                    action_id: "dev".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .expect_err("unapproved config must be refused");
        assert_eq!(unapproved_err.code, ErrorCode::FailedPrecondition);
        assert!(
            unapproved_err
                .message
                .as_deref()
                .unwrap_or_default()
                .contains(UNAPPROVED_CONFIG_ERROR),
            "unexpected message: {}",
            unapproved_err.message.as_deref().unwrap_or_default()
        );

        // 3. Operator approves v1 -> project reports config_approval_required == false.
        let approved_proj = ws_rpc
            .approve_project_config_inner(
                &op_ctx,
                ApproveProjectConfigRequest {
                    project_id: "proj-tofu".to_owned(),
                    expected_sha256: String::new(),
                    ..Default::default()
                },
            )
            .await
            .expect("approve v1");
        assert!(!approved_proj.config_approval_required);
        assert_eq!(approved_proj.unapproved_config_sha256, "");

        // 4. RunProjectAction now succeeds, injects SORAMUX_PORT_SLOT + PORT, and StopProjectAction stops it.
        let started = ws_rpc
            .run_project_action_inner(
                &op_ctx,
                RunProjectActionRequest {
                    session_id: "sess-tofu".to_owned(),
                    action_id: "dev".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .expect("run dev action");
        assert!(started.running);
        assert_eq!(started.label, "Dev Server");

        // Wait briefly for shell to write port-output.txt.
        for _ in 0..40 {
            if out_marker.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let recorded = std::fs::read_to_string(&out_marker).expect("read marker file");
        let expected_slot = compute_port_slot(true, Some("feat-slot"));
        let expected_port = 4000 + u32::from(expected_slot) * 10;
        assert_eq!(recorded, format!("{expected_slot}:{expected_port}"));

        let stopped = ws_rpc
            .stop_project_action_inner(
                &op_ctx,
                StopProjectActionRequest {
                    session_id: "sess-tofu".to_owned(),
                    action_id: "dev".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .expect("stop dev action");
        assert!(!stopped.running);

        // Confirm ProjectActionUpdated events were published on the event bus.
        flush_event_bus(&bus).await;
        let mut saw_action_event = false;
        while let Ok(ev) = events_rx.try_recv() {
            if matches!(ev.payload, Some(Payload::ProjectActionUpdated(_))) {
                saw_action_event = true;
            }
        }
        assert!(saw_action_event, "expected ProjectActionUpdated event");

        // 5. Editing soramux.toml invalidates the stored SHA-256 TOFU approval immediately!
        std::fs::write(
            repo.join("soramux.toml"),
            format!("{toml_v1}\n# modified by untrusted commit\n"),
        )
        .expect("modify soramux.toml");

        let invalidated_err = ws_rpc
            .run_project_action_inner(
                &op_ctx,
                RunProjectActionRequest {
                    session_id: "sess-tofu".to_owned(),
                    action_id: "dev".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .expect_err("edited soramux.toml must invalidate TOFU approval");
        assert_eq!(invalidated_err.code, ErrorCode::FailedPrecondition);
        assert!(
            invalidated_err
                .message
                .as_deref()
                .unwrap_or_default()
                .contains(UNAPPROVED_CONFIG_ERROR)
        );
    }

    #[tokio::test]
    async fn multi_repo_topologies_and_handoff_to_worktree_migrate_dirty_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_ctx(dir.path()).await;
        let (bus, mut events_rx) = spawn_event_bus(&ctx).await;

        // Part A: Multi-repo workspace (`AddProjectRepository` / `RemoveProjectRepository` / `MULTI_REPO_DIR`).
        let umbrella = dir.path().join("polyrepo");
        let api_repo = umbrella.join("api");
        let web_repo = umbrella.join("web");
        git_init_with_commit(&api_repo, ("api.rs", "pub fn api() {}\n"));
        git_init_with_commit(&web_repo, ("web.ts", "export const web = 1;\n"));

        ctx.sqlite
            .upsert_project(
                &Project {
                    project_id: "proj-poly".to_owned(),
                    cluster_id: "local".to_owned(),
                    name: "Polyrepo".to_owned(),
                    repo_root: umbrella.to_string_lossy().into_owned(),
                    default_runtime: RuntimeKind::RUNTIME_KIND_HOST.into(),
                    ..Default::default()
                },
                None,
                1_000,
            )
            .await
            .expect("seed polyrepo project");

        let auto_detected = super::enrich_project(
            &ctx.sqlite,
            ctx.sqlite
                .get_project("proj-poly")
                .await
                .expect("get")
                .expect("exists"),
        )
        .await
        .expect("enrich polyrepo");
        assert_eq!(
            auto_detected.kind.as_known(),
            Some(ProjectKind::PROJECT_KIND_MULTI_REPO_DIR)
        );
        assert_eq!(auto_detected.repositories.len(), 2);

        let ext_repo = dir.path().join("shared-contracts");
        git_init_with_commit(&ext_repo, ("schema.proto", "syntax = \"proto3\";\n"));

        let ws_rpc = WorkspaceRpc::new(&ctx);
        let op_ctx = RequestContext::default();
        let workspace_proj = ws_rpc
            .add_project_repository_inner(
                &op_ctx,
                AddProjectRepositoryRequest {
                    project_id: "proj-poly".to_owned(),
                    alias: "contracts".to_owned(),
                    repo_root: ext_repo.to_string_lossy().into_owned(),
                    ..Default::default()
                },
            )
            .await
            .expect("add external repository");
        assert_eq!(
            workspace_proj.kind.as_known(),
            Some(ProjectKind::PROJECT_KIND_WORKSPACE)
        );
        assert_eq!(workspace_proj.repositories.len(), 1);
        assert_eq!(workspace_proj.repositories[0].alias, "contracts");
        assert_eq!(workspace_proj.repositories[0].default_branch, "main");

        let after_remove = ws_rpc
            .remove_project_repository_inner(
                &op_ctx,
                RemoveProjectRepositoryRequest {
                    project_id: "proj-poly".to_owned(),
                    alias: "contracts".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .expect("remove external repository");
        assert_eq!(
            after_remove.kind.as_known(),
            Some(ProjectKind::PROJECT_KIND_MULTI_REPO_DIR)
        );

        // Part B: Single-repo `HandoffToWorktree` dirty tracked + untracked migration round-trip.
        let single_repo = dir.path().join("single-repo");
        git_init_with_commit(&single_repo, ("src.txt", "line 1\n"));
        ctx.sqlite
            .upsert_project(
                &Project {
                    project_id: "proj-single".to_owned(),
                    cluster_id: "local".to_owned(),
                    name: "Single".to_owned(),
                    repo_root: single_repo.to_string_lossy().into_owned(),
                    default_runtime: RuntimeKind::RUNTIME_KIND_HOST.into(),
                    ..Default::default()
                },
                None,
                1_000,
            )
            .await
            .expect("seed single project");
        seed_profile_and_session(
            &ctx,
            "prof-wt",
            "sess-handoff",
            "proj-single",
            &single_repo,
            false,
        )
        .await;

        // Make uncommitted tracked modification + new untracked file in main checkout.
        std::fs::write(single_repo.join("src.txt"), "line 1\ndirty refactor\n")
            .expect("modify tracked file");
        std::fs::create_dir_all(single_repo.join("notes")).expect("mkdir notes");
        std::fs::write(single_repo.join("notes/todo.md"), "untracked note\n")
            .expect("write untracked file");

        let sess_rpc = SessionRpc::new(&ctx);
        let handed_off = sess_rpc
            .handoff_to_worktree_inner(
                &op_ctx,
                HandoffToWorktreeRequest {
                    session_id: "sess-handoff".to_owned(),
                    to_worktree: true,
                    branch_name: "smux/risky-refactor".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .expect("handoff to worktree");
        assert!(handed_off.is_worktree);
        assert_eq!(handed_off.git_branch, "smux/risky-refactor");

        let wt_path = Path::new(&handed_off.working_dir);
        assert_eq!(
            std::fs::read_to_string(wt_path.join("src.txt")).expect("read wt tracked"),
            "line 1\ndirty refactor\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt_path.join("notes/todo.md")).expect("read wt untracked"),
            "untracked note\n"
        );
        // Primary checkout is now clean!
        assert_eq!(
            std::fs::read_to_string(single_repo.join("src.txt")).expect("read main tracked"),
            "line 1\n"
        );
        assert!(!single_repo.join("notes/todo.md").exists());

        // Verify SessionUpserted + WorkspaceInvalidated were emitted.
        flush_event_bus(&bus).await;
        let mut saw_session_upserted = false;
        let mut saw_workspace_invalidated = false;
        while let Ok(ev) = events_rx.try_recv() {
            match ev.payload {
                Some(Payload::SessionUpserted(s)) if s.session_id == "sess-handoff" => {
                    saw_session_upserted = true;
                }
                Some(Payload::WorkspaceInvalidated(w)) if w.session_id == "sess-handoff" => {
                    saw_workspace_invalidated = true;
                }
                _ => {}
            }
        }
        assert!(saw_session_upserted);
        assert!(saw_workspace_invalidated);

        // Handoff back to primary checkout (`to_worktree = false`) brings edits back cleanly!
        let handed_back = sess_rpc
            .handoff_to_worktree_inner(
                &op_ctx,
                HandoffToWorktreeRequest {
                    session_id: "sess-handoff".to_owned(),
                    to_worktree: false,
                    branch_name: String::new(),
                    ..Default::default()
                },
            )
            .await
            .expect("handoff back to local checkout");
        assert!(!handed_back.is_worktree);
        assert_eq!(handed_back.git_branch, "main");
        assert_eq!(
            std::fs::read_to_string(single_repo.join("src.txt")).expect("read main after back"),
            "line 1\ndirty refactor\n"
        );
        assert_eq!(
            std::fs::read_to_string(single_repo.join("notes/todo.md"))
                .expect("read main untracked after back"),
            "untracked note\n"
        );
    }

    #[tokio::test]
    async fn quota_failover_rotates_healthy_profiles_and_schedules_jiff_reset_resume() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_ctx(dir.path()).await;
        let (bus, mut events_rx) = spawn_event_bus(&ctx).await;

        let work_dir = dir.path().join("workspace");
        std::fs::create_dir_all(&work_dir).expect("mkdir work_dir");
        seed_profile_and_session(&ctx, "prof-primary", "sess-quota", "", &work_dir, false).await;

        // Seed two fallback profiles: prof-near-cap (96% used) and prof-healthy (20% used).
        for (pid, auth_ready) in [("prof-near-cap", true), ("prof-healthy", true)] {
            ctx.sqlite
                .upsert_profile(
                    &AccountProfile {
                        profile_id: pid.to_owned(),
                        cluster_id: "local".to_owned(),
                        name: pid.to_owned(),
                        provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                        provider_id: "claude_code".to_owned(),
                        isolated_config_dir: dir.path().join(pid).to_string_lossy().into_owned(),
                        auth_ready,
                        enabled: true,
                        created_unix_ms: 1_500,
                        ..Default::default()
                    },
                    1_500,
                )
                .await
                .expect("seed fallback profile");
        }

        let now_ts = jiff::Timestamp::from_millisecond(1_765_400_000_000).expect("valid timestamp");
        let base_unix_ms = now_ts.as_millisecond();

        let put_snap = |profile_id: &'static str,
                        rate_limited: bool,
                        used_percent: f64,
                        reset_offset_ms: i64| {
            let hot = ctx.hot.clone();
            async move {
                let snap = QuotaSnapshot {
                    profile_id: profile_id.to_owned(),
                    rate_limited,
                    windows: vec![QuotaWindow {
                        window_name: "5h_session".to_owned(),
                        used_percent,
                        resets_at_unix_ms: base_unix_ms + reset_offset_ms,
                        ..Default::default()
                    }],
                    ..Default::default()
                };
                hot.put_quota_cache(
                    profile_id,
                    &QuotaCacheEntry {
                        encoded_snapshot: snap.encode_to_vec(),
                        fetched_unix_ms: base_unix_ms,
                        failure_count: u32::from(rate_limited),
                        next_allowed_probe_unix_ms: if rate_limited {
                            base_unix_ms + 60_000
                        } else {
                            0
                        },
                    },
                )
                .await
                .expect("put quota cache");
            }
        };

        put_snap("prof-primary", true, 100.0, 7_200_000).await;
        put_snap("prof-near-cap", false, 96.0, 3_600_000).await;
        put_snap("prof-healthy", false, 20.0, 10_800_000).await;

        let acct_rpc = AccountRpc::new(&ctx);
        let op_ctx = RequestContext::default();
        acct_rpc
            .set_account_failover_policy_inner(
                &op_ctx,
                AccountFailoverPolicy {
                    provider_id: "claude_code".to_owned(),
                    auto_switch_on_rate_limit: true,
                    fallback_profile_ids: vec![
                        "prof-near-cap".to_owned(),
                        "prof-healthy".to_owned(),
                    ],
                    proactive_threshold_percent: 90.0,
                    auto_resume_on_reset: true,
                    ..Default::default()
                },
            )
            .await
            .expect("save failover policy");

        let listed = acct_rpc
            .get_account_failover_policies_inner(&op_ctx)
            .await
            .expect("get failover policies");
        assert_eq!(listed.policies.len(), 1);

        // 1. Evaluate failover -> skips prof-near-cap (96% >= 90% threshold) and switches to prof-healthy!
        let switched =
            evaluate_quota_failover(&ctx, "sess-quota", "HTTP 429 rate_limit_error", now_ts)
                .await
                .expect("evaluate failover")
                .expect("failover triggered");
        assert_eq!(switched.from_profile_id, "prof-primary");
        assert_eq!(switched.to_profile_id, "prof-healthy");
        assert_eq!(switched.scheduled_resume_unix_ms, 0);

        let updated_session = ctx
            .sqlite
            .get_session("sess-quota")
            .await
            .expect("get session")
            .expect("exists");
        assert_eq!(updated_session.profile_id, "prof-healthy");

        // 2. Now mark prof-healthy as rate-limited too (resets in +1_800_000 ms, earliest of all 3!).
        put_snap("prof-healthy", true, 100.0, 1_800_000).await;

        let paused = evaluate_quota_failover(&ctx, "sess-quota", "all accounts 429", now_ts)
            .await
            .expect("evaluate exhausted failover")
            .expect("scheduled reset resume");
        assert_eq!(paused.from_profile_id, "prof-healthy");
        assert_eq!(paused.to_profile_id, "");
        assert_eq!(paused.scheduled_resume_unix_ms, base_unix_ms + 1_800_000);

        // Confirm QuotaFailoverTriggered events arrived on EventBusActor.
        flush_event_bus(&bus).await;
        let mut failover_events = Vec::new();
        while let Ok(ev) = events_rx.try_recv() {
            if let Some(Payload::QuotaFailoverTriggered(f)) = ev.payload {
                failover_events.push(*f);
            }
        }
        assert_eq!(failover_events.len(), 2);
        assert_eq!(failover_events[0].to_profile_id, "prof-healthy");
        assert_eq!(
            failover_events[1].scheduled_resume_unix_ms,
            base_unix_ms + 1_800_000
        );

        ctx.shutdown.cancel();
    }
}
