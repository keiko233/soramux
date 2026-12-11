//! Operator-only Git write loop, viewed-file tracking, and optimistic-locked file editing (ADR 0016).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use connectrpc::{ConnectError, ErrorCode, RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    CreatePullRequestRequest, DiscardGitChangesRequest, GetGitStatusResponse, GetPrStatusResponse,
    GitCommitRequest, GitCommitResponse, GitPushRequest, GitPushResponse, ListViewedFilesRequest,
    ListViewedFilesResponse, SetFileViewedRequest, SetFileViewedResponse, StageGitChangesRequest,
    UnstageGitChangesRequest, WorkspaceInvalidated, WorkspaceInvalidationKind, WriteFileRequest,
    WriteFileResponse,
};
use soramux_runtime::{RuntimeError, workspace};
use tokio::sync::Mutex as AsyncMutex;

use crate::context::{SharedCtx, now_ms};
use crate::error::DaemonError;
use crate::rpc::Caller;
use crate::rpc::workspace::WorkspaceRpc;

/// Per-worktree serialization table so concurrent operator file writes, Git staging/commits,
/// and PR pushes on the same working tree never race on `.git/index.lock` (ADR 0016 §2.2).
fn worktree_write_lock(working_dir: &Path) -> Arc<AsyncMutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>> = OnceLock::new();
    let canonical =
        std::fs::canonicalize(working_dir).unwrap_or_else(|_| working_dir.to_path_buf());
    let mut table = LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        table
            .entry(canonical)
            .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
    )
}

fn map_write_file_error(err: RuntimeError) -> ConnectError {
    if workspace::is_optimistic_lock_conflict(&err) {
        return ConnectError::new(ErrorCode::Aborted, err.to_string());
    }
    if workspace::is_already_exists_error(&err) {
        return ConnectError::new(ErrorCode::AlreadyExists, err.to_string());
    }
    ConnectError::from(DaemonError::from(err))
}

fn publish_workspace_invalidated(
    ctx: &SharedCtx,
    session_id: &str,
    kinds: &[WorkspaceInvalidationKind],
    reason: &str,
) {
    ctx.publish(
        WorkspaceInvalidated {
            session_id: session_id.to_owned(),
            kinds: kinds.iter().copied().map(Into::into).collect(),
            reason: reason.to_owned(),
            ..Default::default()
        }
        .into(),
    );
}

impl WorkspaceRpc {
    pub(crate) fn require_operator(ctx: &RequestContext) -> Result<(), ConnectError> {
        match Caller::of(ctx) {
            Caller::Operator | Caller::Peer(_) => Ok(()),
            Caller::Agent(_) | Caller::PairingPeer { .. } => Err(ConnectError::permission_denied(
                "procedure is restricted to operators",
            )),
        }
    }

    pub(crate) async fn handle_write_file(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, WriteFileRequest>,
    ) -> ServiceResult<WriteFileResponse> {
        let request = request.to_owned_message();
        self.exec_write_file(ctx, request).await
    }

    pub(crate) async fn exec_write_file(
        &self,
        ctx: &RequestContext,
        request: WriteFileRequest,
    ) -> ServiceResult<WriteFileResponse> {
        Self::require_operator(ctx)?;
        let session = self
            .scoped_session(&Caller::of(ctx), &request.session_id)
            .await
            .map_err(ConnectError::from)?;
        let working_dir = PathBuf::from(&session.working_dir);
        let lock = worktree_write_lock(&working_dir);
        let _guard = lock.lock().await;

        let response = workspace::write_file(&working_dir, &request)
            .await
            .map_err(map_write_file_error)?;

        publish_workspace_invalidated(
            &self.ctx,
            &session.session_id,
            &[
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_FILES,
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_GIT_STATUS,
            ],
            "file_written",
        );

        Ok(connectrpc::Response::new(response))
    }

    pub(crate) async fn handle_set_file_viewed(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, SetFileViewedRequest>,
    ) -> ServiceResult<SetFileViewedResponse> {
        let request = request.to_owned_message();
        self.exec_set_file_viewed(ctx, request).await
    }

    pub(crate) async fn exec_set_file_viewed(
        &self,
        ctx: &RequestContext,
        request: SetFileViewedRequest,
    ) -> ServiceResult<SetFileViewedResponse> {
        Self::require_operator(ctx)?;
        let session = self
            .scoped_session(&Caller::of(ctx), &request.session_id)
            .await
            .map_err(ConnectError::from)?;
        let path = request.path.trim();
        if path.is_empty() {
            return Err(ConnectError::invalid_argument("path is required"));
        }

        if request.viewed {
            let provided_hash = request.content_hash.trim();
            let resolved_hash = if provided_hash.is_empty() {
                let working_dir = PathBuf::from(&session.working_dir);
                match workspace::read_file_bounded(&working_dir, path, 0).await {
                    Ok(read) if !read.sha256.is_empty() => read.sha256,
                    Ok(read) => workspace::sha256_hex(&read.content),
                    Err(RuntimeError::NotFound(_)) => "deleted".to_owned(),
                    Err(err) => return Err(ConnectError::from(DaemonError::from(err))),
                }
            } else {
                provided_hash.to_owned()
            };

            let record = self
                .ctx
                .sqlite
                .set_file_viewed(&session.session_id, path, &resolved_hash, now_ms())
                .await
                .map_err(|e| ConnectError::from(DaemonError::from(e)))?;

            Ok(connectrpc::Response::new(SetFileViewedResponse {
                record: record.into(),
                ..Default::default()
            }))
        } else {
            self.ctx
                .sqlite
                .remove_file_viewed(&session.session_id, path)
                .await
                .map_err(|e| ConnectError::from(DaemonError::from(e)))?;
            Ok(connectrpc::Response::new(SetFileViewedResponse::default()))
        }
    }

    pub(crate) async fn handle_list_viewed_files(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, ListViewedFilesRequest>,
    ) -> ServiceResult<ListViewedFilesResponse> {
        let request = request.to_owned_message();
        self.exec_list_viewed_files(ctx, request).await
    }

    pub(crate) async fn exec_list_viewed_files(
        &self,
        ctx: &RequestContext,
        request: ListViewedFilesRequest,
    ) -> ServiceResult<ListViewedFilesResponse> {
        Self::require_operator(ctx)?;
        let session = self
            .scoped_session(&Caller::of(ctx), &request.session_id)
            .await
            .map_err(ConnectError::from)?;
        let files = self
            .ctx
            .sqlite
            .list_viewed_files(&session.session_id)
            .await
            .map_err(|e| ConnectError::from(DaemonError::from(e)))?;

        Ok(connectrpc::Response::new(ListViewedFilesResponse {
            files,
            ..Default::default()
        }))
    }

    pub(crate) async fn handle_stage_git_changes(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, StageGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        let request = request.to_owned_message();
        self.exec_stage_git_changes(ctx, request).await
    }

    pub(crate) async fn exec_stage_git_changes(
        &self,
        ctx: &RequestContext,
        request: StageGitChangesRequest,
    ) -> ServiceResult<GetGitStatusResponse> {
        Self::require_operator(ctx)?;
        let session = self
            .scoped_session(&Caller::of(ctx), &request.session_id)
            .await
            .map_err(ConnectError::from)?;
        let working_dir = PathBuf::from(&session.working_dir);
        let lock = worktree_write_lock(&working_dir);
        let _guard = lock.lock().await;

        let status = workspace::stage_git_changes(&working_dir, session.is_worktree, &request)
            .await
            .map_err(|e| ConnectError::from(DaemonError::from(e)))?;

        publish_workspace_invalidated(
            &self.ctx,
            &session.session_id,
            &[WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_GIT_STATUS],
            "git_staged",
        );

        Ok(connectrpc::Response::new(status))
    }

    pub(crate) async fn handle_unstage_git_changes(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, UnstageGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        let request = request.to_owned_message();
        self.exec_unstage_git_changes(ctx, request).await
    }

    pub(crate) async fn exec_unstage_git_changes(
        &self,
        ctx: &RequestContext,
        request: UnstageGitChangesRequest,
    ) -> ServiceResult<GetGitStatusResponse> {
        Self::require_operator(ctx)?;
        let session = self
            .scoped_session(&Caller::of(ctx), &request.session_id)
            .await
            .map_err(ConnectError::from)?;
        let working_dir = PathBuf::from(&session.working_dir);
        let lock = worktree_write_lock(&working_dir);
        let _guard = lock.lock().await;

        let status = workspace::unstage_git_changes(&working_dir, session.is_worktree, &request)
            .await
            .map_err(|e| ConnectError::from(DaemonError::from(e)))?;

        publish_workspace_invalidated(
            &self.ctx,
            &session.session_id,
            &[WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_GIT_STATUS],
            "git_unstaged",
        );

        Ok(connectrpc::Response::new(status))
    }

    pub(crate) async fn handle_discard_git_changes(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, DiscardGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        let request = request.to_owned_message();
        self.exec_discard_git_changes(ctx, request).await
    }

    pub(crate) async fn exec_discard_git_changes(
        &self,
        ctx: &RequestContext,
        request: DiscardGitChangesRequest,
    ) -> ServiceResult<GetGitStatusResponse> {
        Self::require_operator(ctx)?;
        let session = self
            .scoped_session(&Caller::of(ctx), &request.session_id)
            .await
            .map_err(ConnectError::from)?;
        let working_dir = PathBuf::from(&session.working_dir);
        let lock = worktree_write_lock(&working_dir);
        let _guard = lock.lock().await;

        let status = workspace::discard_git_changes(&working_dir, session.is_worktree, &request)
            .await
            .map_err(|e| ConnectError::from(DaemonError::from(e)))?;

        publish_workspace_invalidated(
            &self.ctx,
            &session.session_id,
            &[
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_GIT_STATUS,
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_FILES,
            ],
            "git_discarded",
        );

        Ok(connectrpc::Response::new(status))
    }

    pub(crate) async fn handle_git_commit(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, GitCommitRequest>,
    ) -> ServiceResult<GitCommitResponse> {
        let request = request.to_owned_message();
        self.exec_git_commit(ctx, request).await
    }

    pub(crate) async fn exec_git_commit(
        &self,
        ctx: &RequestContext,
        request: GitCommitRequest,
    ) -> ServiceResult<GitCommitResponse> {
        Self::require_operator(ctx)?;
        let session = self
            .scoped_session(&Caller::of(ctx), &request.session_id)
            .await
            .map_err(ConnectError::from)?;
        let working_dir = PathBuf::from(&session.working_dir);
        let lock = worktree_write_lock(&working_dir);
        let _guard = lock.lock().await;

        let response = workspace::git_commit(&working_dir, session.is_worktree, &request)
            .await
            .map_err(|e| ConnectError::from(DaemonError::from(e)))?;

        publish_workspace_invalidated(
            &self.ctx,
            &session.session_id,
            &[WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_GIT_STATUS],
            "git_committed",
        );

        Ok(connectrpc::Response::new(response))
    }

    pub(crate) async fn handle_git_push(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, GitPushRequest>,
    ) -> ServiceResult<GitPushResponse> {
        let request = request.to_owned_message();
        self.exec_git_push(ctx, request).await
    }

    pub(crate) async fn exec_git_push(
        &self,
        ctx: &RequestContext,
        request: GitPushRequest,
    ) -> ServiceResult<GitPushResponse> {
        Self::require_operator(ctx)?;
        let session = self
            .scoped_session(&Caller::of(ctx), &request.session_id)
            .await
            .map_err(ConnectError::from)?;
        let working_dir = PathBuf::from(&session.working_dir);
        let lock = worktree_write_lock(&working_dir);
        let _guard = lock.lock().await;

        let response = workspace::git_push(&working_dir, &request)
            .await
            .map_err(|e| ConnectError::from(DaemonError::from(e)))?;

        publish_workspace_invalidated(
            &self.ctx,
            &session.session_id,
            &[
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_GIT_STATUS,
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_PR_STATUS,
            ],
            "git_pushed",
        );

        Ok(connectrpc::Response::new(response))
    }

    pub(crate) async fn handle_create_pull_request(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, CreatePullRequestRequest>,
    ) -> ServiceResult<GetPrStatusResponse> {
        let request = request.to_owned_message();
        self.exec_create_pull_request(ctx, request).await
    }

    pub(crate) async fn exec_create_pull_request(
        &self,
        ctx: &RequestContext,
        request: CreatePullRequestRequest,
    ) -> ServiceResult<GetPrStatusResponse> {
        Self::require_operator(ctx)?;
        let session = self
            .scoped_session(&Caller::of(ctx), &request.session_id)
            .await
            .map_err(ConnectError::from)?;
        let working_dir = PathBuf::from(&session.working_dir);
        let lock = worktree_write_lock(&working_dir);
        let _guard = lock.lock().await;

        let response = workspace::create_pull_request(&working_dir, &request)
            .await
            .map_err(|e| ConnectError::from(DaemonError::from(e)))?;

        publish_workspace_invalidated(
            &self.ctx,
            &session.session_id,
            &[
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_GIT_STATUS,
                WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_PR_STATUS,
            ],
            "pr_created",
        );

        Ok(connectrpc::Response::new(response))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use ractor::Actor;
    use soramux_core::auth::SessionTokenClaims;
    use soramux_core::proto::__buffa::oneof::daemon_event::Payload;
    use soramux_core::proto::{
        AccountProfile, AgentProvider, AgentTransport, DiscardGitChangesRequest, GitCommitRequest,
        ListViewedFilesRequest, McpSurface, Project, RuntimeKind, RuntimeMode, Session,
        SessionStatus, SetFileViewedRequest, StageGitChangesRequest, ToolIntegrationMode,
        UnstageGitChangesRequest, WriteFileRequest,
    };
    use soramux_core::storage::{AccountStore as _, ProjectStore as _, SessionStore as _};
    use tokio::sync::mpsc;

    use super::*;
    use crate::actors::event_bus::{EventBusActor, EventBusMsg};
    use crate::context::{ActorKind, call};
    use crate::test_support::test_ctx;

    fn run_git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "soramux-test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "soramux-test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .status()
            .expect("git executes");
        assert!(status.success(), "git {args:?} failed");
    }

    async fn setup_session_repo(dir: &Path, session_id: &str) -> (SharedCtx, PathBuf) {
        let ctx = test_ctx(dir).await;
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q", "-b", "main"]);
        run_git(&repo, &["config", "user.name", "soramux-test"]);
        run_git(&repo, &["config", "user.email", "test@example.invalid"]);
        std::fs::write(repo.join("lib.rs"), "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n").unwrap();
        run_git(&repo, &["add", "lib.rs"]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);

        ctx.sqlite
            .upsert_project(
                &Project {
                    project_id: "proj-git".to_owned(),
                    cluster_id: "local".to_owned(),
                    name: "repo".to_owned(),
                    repo_root: repo.to_string_lossy().into_owned(),
                    default_runtime: RuntimeKind::RUNTIME_KIND_HOST.into(),
                    ..Default::default()
                },
                None,
                1_000,
            )
            .await
            .unwrap();
        ctx.sqlite
            .upsert_profile(
                &AccountProfile {
                    profile_id: "prof-git".to_owned(),
                    cluster_id: "local".to_owned(),
                    name: "default".to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                    provider_id: "claude_code".to_owned(),
                    isolated_config_dir: dir.join("prof").to_string_lossy().into_owned(),
                    enabled: true,
                    tool_integration_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID.into(),
                    mcp_surface: McpSurface::MCP_SURFACE_CORE.into(),
                    ..Default::default()
                },
                1_000,
            )
            .await
            .unwrap();
        ctx.sqlite
            .upsert_session(
                &Session {
                    session_id: session_id.to_owned(),
                    cluster_id: "local".to_owned(),
                    title: "Git write test".to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                    provider_id: "claude_code".to_owned(),
                    profile_id: "prof-git".to_owned(),
                    runtime_kind: RuntimeKind::RUNTIME_KIND_HOST.into(),
                    project_id: "proj-git".to_owned(),
                    working_dir: repo.to_string_lossy().into_owned(),
                    git_branch: "main".to_owned(),
                    is_worktree: false,
                    status: SessionStatus::SESSION_STATUS_IDLE.into(),
                    transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                    runtime_mode: RuntimeMode::RUNTIME_MODE_AUTO.into(),
                    tool_integration_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_HYBRID.into(),
                    effective_tool_integration_mode: ToolIntegrationMode::TOOL_INTEGRATION_MODE_MCP
                        .into(),
                    created_unix_ms: 1_000,
                    updated_unix_ms: 1_000,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();

        (ctx, repo)
    }

    #[tokio::test]
    async fn rejects_agent_caller_with_permission_denied_across_adr_0016_rpcs() {
        let tmp = tempfile::tempdir().unwrap();
        let (ctx, _) = setup_session_repo(tmp.path(), "sess-auth").await;
        let rpc = WorkspaceRpc::new(&ctx);

        let mut agent_ctx = RequestContext::default();
        agent_ctx
            .extensions_mut()
            .insert(Caller::Agent(SessionTokenClaims {
                cluster_id: "local".to_owned(),
                session_id: "sess-auth".to_owned(),
                project_id: Some("proj-git".to_owned()),
                expires_unix_ms: i64::MAX,
            }));

        let write_err = rpc
            .exec_write_file(
                &agent_ctx,
                WriteFileRequest {
                    session_id: "sess-auth".to_owned(),
                    relative_path: "new.txt".to_owned(),
                    content: b"x".to_vec(),
                    create_only: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(write_err.code, ErrorCode::PermissionDenied);

        let stage_err = rpc
            .exec_stage_git_changes(
                &agent_ctx,
                StageGitChangesRequest {
                    session_id: "sess-auth".to_owned(),
                    stage_all: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(stage_err.code, ErrorCode::PermissionDenied);

        let discard_err = rpc
            .exec_discard_git_changes(
                &agent_ctx,
                DiscardGitChangesRequest {
                    session_id: "sess-auth".to_owned(),
                    paths: vec!["lib.rs".to_owned()],
                    confirm_destructive: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(discard_err.code, ErrorCode::PermissionDenied);

        let commit_err = rpc
            .exec_git_commit(
                &agent_ctx,
                GitCommitRequest {
                    session_id: "sess-auth".to_owned(),
                    message: "feat: nope".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(commit_err.code, ErrorCode::PermissionDenied);
    }

    #[tokio::test]
    async fn write_file_maps_optimistic_lock_mismatch_to_aborted_and_publishes_invalidation() {
        let tmp = tempfile::tempdir().unwrap();
        let (ctx, repo) = setup_session_repo(tmp.path(), "sess-write").await;
        let (bus, _handle) = Actor::spawn(
            Some(ctx.actor_name(ActorKind::EventBus)),
            EventBusActor,
            Arc::clone(&ctx),
        )
        .await
        .unwrap();
        let (tx, mut rx) = mpsc::channel(16);
        call(
            &bus,
            |reply| EventBusMsg::Subscribe {
                after_seq: 0,
                session_ids: vec!["sess-write".to_owned()],
                sink: tx,
                lagged: Arc::new(AtomicBool::new(false)),
                reply,
            },
            None,
        )
        .await
        .unwrap();

        let rpc = WorkspaceRpc::new(&ctx);
        let op_ctx = RequestContext::default();

        let initial_sha = workspace::sha256_hex(b"l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n");
        let ok_res = rpc
            .exec_write_file(
                &op_ctx,
                WriteFileRequest {
                    session_id: "sess-write".to_owned(),
                    relative_path: "lib.rs".to_owned(),
                    content: b"l1-op\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n".to_vec(),
                    expected_sha256: initial_sha.clone(),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .body;
        assert_ne!(ok_res.sha256, initial_sha);
        assert!(repo.join("lib.rs").exists());

        // Stale SHA-256 returns ErrorCode::Aborted.
        let aborted = rpc
            .exec_write_file(
                &op_ctx,
                WriteFileRequest {
                    session_id: "sess-write".to_owned(),
                    relative_path: "lib.rs".to_owned(),
                    content: b"stale-overwrite".to_vec(),
                    expected_sha256: initial_sha,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(aborted.code, ErrorCode::Aborted);

        let evt = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            evt.payload,
            Some(Payload::WorkspaceInvalidated(_))
        ));
        bus.stop(None);
    }

    #[tokio::test]
    async fn viewed_files_and_hunk_stage_unstage_commit_work_over_rpc() {
        let tmp = tempfile::tempdir().unwrap();
        let (ctx, repo) = setup_session_repo(tmp.path(), "sess-hunk").await;
        let rpc = WorkspaceRpc::new(&ctx);
        let op_ctx = RequestContext::default();

        // Viewed-file roundtrip.
        let set_res = rpc
            .exec_set_file_viewed(
                &op_ctx,
                SetFileViewedRequest {
                    session_id: "sess-hunk".to_owned(),
                    path: "lib.rs".to_owned(),
                    content_hash: "blob-v1".to_owned(),
                    viewed: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .body;
        assert_eq!(set_res.record.unwrap().content_hash, "blob-v1");

        let listed = rpc
            .exec_list_viewed_files(
                &op_ctx,
                ListViewedFilesRequest {
                    session_id: "sess-hunk".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .body;
        assert_eq!(listed.files.len(), 1);

        // Edit two lines far apart, stage hunk 1, unstage hunk 1, re-stage hunk 1, commit!
        std::fs::write(
            repo.join("lib.rs"),
            "l1-changed\nl2\nl3\nl4\nl5\nl6\nl7\nl8-changed\n",
        )
        .unwrap();
        let hunk1 = "--- a/lib.rs\n+++ b/lib.rs\n@@ -1,1 +1,1 @@\n-l1\n+l1-changed\n";

        let st1 = rpc
            .exec_stage_git_changes(
                &op_ctx,
                StageGitChangesRequest {
                    session_id: "sess-hunk".to_owned(),
                    unified_patch: hunk1.to_owned(),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .body;
        let lib_file = st1.files.iter().find(|f| f.path == "lib.rs").unwrap();
        assert!(lib_file.staged && lib_file.unstaged);

        let st2 = rpc
            .exec_unstage_git_changes(
                &op_ctx,
                UnstageGitChangesRequest {
                    session_id: "sess-hunk".to_owned(),
                    unified_patch: hunk1.to_owned(),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .body;
        let lib_file2 = st2.files.iter().find(|f| f.path == "lib.rs").unwrap();
        assert!(!lib_file2.staged && lib_file2.unstaged);

        rpc.exec_stage_git_changes(
            &op_ctx,
            StageGitChangesRequest {
                session_id: "sess-hunk".to_owned(),
                unified_patch: hunk1.to_owned(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let commit_res = rpc
            .exec_git_commit(
                &op_ctx,
                GitCommitRequest {
                    session_id: "sess-hunk".to_owned(),
                    message: "feat(rpc): commit hunk 1".to_owned(),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .body;
        assert_eq!(commit_res.summary, "feat(rpc): commit hunk 1");
        assert_eq!(commit_res.status.unwrap().files.len(), 1);
    }
}
