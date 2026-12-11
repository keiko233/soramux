//! `WorkspaceService`: projects, worktree tools (mutations via `WorktreeManagerActor`) and the
//! read-only explorer (`ListDirectory`, `ReadFile`, `GetGitDiff`) confined to a session's
//! working directory. Agent tokens are pinned to their own project / session.

use std::path::{Path, PathBuf};

use connectrpc::{RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    AnalyzeWorktreesRequest, AnalyzeWorktreesResponse, BrowseHostDirectoryRequest,
    BrowseHostDirectoryResponse, DeleteWorkspaceLayoutRequest, Empty, GetGitDiffRequest,
    GetGitDiffResponse, GetGitStatusRequest, GetGitStatusResponse, GetPrStatusRequest,
    GetPrStatusResponse, ListDirectoryRequest, ListDirectoryResponse, ListProjectsResponse,
    ListWorkspaceLayoutsRequest, ListWorkspaceLayoutsResponse, LockWorktreeRequest, Project,
    PruneWorktreesRequest, PruneWorktreesResponse, ReadFileRequest, ReadFileResponse,
    RegisterProjectRequest, SaveWorkspaceLayoutRequest, SearchWorkspaceFilesRequest,
    SearchWorkspaceFilesResponse, Session, UnlockWorktreeRequest, WorkspaceLayoutChanged,
    WorkspaceLayoutPreset, WorktreeInfo,
};
use soramux_core::storage::{ProjectStore as _, SessionStore as _, WorkspaceLayoutStore as _};
use soramux_core::workspace_layout::{
    WORKSPACE_LAYOUT_CLIENT_WEB, WORKSPACE_LAYOUT_SCOPE_GLOBAL, validate_layout_filters,
    validate_layout_save,
};
use soramux_proto::connect::soramux::v1::WorkspaceService;
use soramux_runtime::{RuntimeError, workspace};

use crate::actors::worktree::WorktreeMsg;
use crate::context::{SharedCtx, call, now_ms};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::{Caller, rpc};

/// `WorkspaceService` implementation.
#[derive(Debug)]
pub struct WorkspaceRpc {
    pub(crate) ctx: SharedCtx,
}

impl WorkspaceRpc {
    pub(crate) fn new(ctx: &SharedCtx) -> Self {
        Self { ctx: ctx.clone() }
    }

    /// Loads the session after scoping the caller to it.
    pub(crate) async fn scoped_session(
        &self,
        caller: &Caller,
        session_id: &str,
    ) -> DaemonResult<Session> {
        let session_id = caller.scope_session(session_id)?;
        if session_id.is_empty() {
            return Err(DaemonError::invalid("session_id is required"));
        }
        self.ctx
            .sqlite
            .get_session(&session_id)
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("session `{session_id}` not found")))
    }

    /// The session's working dir after scoping the caller to it.
    async fn session_dir(&self, caller: &Caller, session_id: &str) -> DaemonResult<PathBuf> {
        Ok(PathBuf::from(
            self.scoped_session(caller, session_id).await?.working_dir,
        ))
    }

    fn require_project(caller: &Caller, project_id: &str) -> DaemonResult<()> {
        if project_id.is_empty() {
            return Err(DaemonError::invalid("project_id is required"));
        }
        caller.scope_project(project_id)
    }

    async fn worktree_call<T: Send + 'static>(
        &self,
        build: impl FnOnce(ractor::RpcReplyPort<DaemonResult<T>>) -> WorktreeMsg,
    ) -> DaemonResult<T> {
        let worktrees = self.ctx.worktrees()?;
        call(&worktrees, build, None).await
    }
}

#[allow(
    refining_impl_trait,
    reason = "handlers return owned response messages, which implement Encodable"
)]
impl WorkspaceService for WorkspaceRpc {
    async fn write_file(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::WriteFileRequest>,
    ) -> ServiceResult<soramux_core::proto::WriteFileResponse> {
        self.handle_write_file(&ctx, request).await
    }

    async fn set_file_viewed(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::SetFileViewedRequest>,
    ) -> ServiceResult<soramux_core::proto::SetFileViewedResponse> {
        self.handle_set_file_viewed(&ctx, request).await
    }

    async fn list_viewed_files(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::ListViewedFilesRequest>,
    ) -> ServiceResult<soramux_core::proto::ListViewedFilesResponse> {
        self.handle_list_viewed_files(&ctx, request).await
    }

    async fn stage_git_changes(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::StageGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        self.handle_stage_git_changes(&ctx, request).await
    }

    async fn unstage_git_changes(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::UnstageGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        self.handle_unstage_git_changes(&ctx, request).await
    }

    async fn discard_git_changes(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::DiscardGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        self.handle_discard_git_changes(&ctx, request).await
    }

    async fn git_commit(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::GitCommitRequest>,
    ) -> ServiceResult<soramux_core::proto::GitCommitResponse> {
        self.handle_git_commit(&ctx, request).await
    }

    async fn git_push(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::GitPushRequest>,
    ) -> ServiceResult<soramux_core::proto::GitPushResponse> {
        self.handle_git_push(&ctx, request).await
    }

    async fn create_pull_request(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::CreatePullRequestRequest>,
    ) -> ServiceResult<GetPrStatusResponse> {
        self.handle_create_pull_request(&ctx, request).await
    }

    async fn list_preview_endpoints(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::ListPreviewEndpointsRequest>,
    ) -> ServiceResult<soramux_core::proto::ListPreviewEndpointsResponse> {
        self.handle_list_preview_endpoints(&ctx, request).await
    }

    async fn open_preview_tunnel(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::OpenPreviewTunnelRequest>,
    ) -> ServiceResult<soramux_core::proto::PreviewEndpoint> {
        self.handle_open_preview_tunnel(&ctx, request).await
    }

    async fn close_preview_tunnel(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::ClosePreviewTunnelRequest>,
    ) -> ServiceResult<Empty> {
        self.handle_close_preview_tunnel(&ctx, request).await
    }

    async fn add_project_repository(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::AddProjectRepositoryRequest>,
    ) -> ServiceResult<Project> {
        self.handle_add_project_repository(&ctx, request).await
    }

    async fn remove_project_repository(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::RemoveProjectRepositoryRequest>,
    ) -> ServiceResult<Project> {
        self.handle_remove_project_repository(&ctx, request).await
    }

    async fn approve_project_config(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::ApproveProjectConfigRequest>,
    ) -> ServiceResult<Project> {
        self.handle_approve_project_config(&ctx, request).await
    }

    async fn run_project_action(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::RunProjectActionRequest>,
    ) -> ServiceResult<soramux_core::proto::ProjectActionState> {
        self.handle_run_project_action(&ctx, request).await
    }

    async fn stop_project_action(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::StopProjectActionRequest>,
    ) -> ServiceResult<soramux_core::proto::ProjectActionState> {
        self.handle_stop_project_action(&ctx, request).await
    }

    async fn register_project(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, RegisterProjectRequest>,
    ) -> ServiceResult<Project> {
        let request = request.to_owned_message();
        rpc(self
            .worktree_call(|r| WorktreeMsg::RegisterProject { request, reply: r })
            .await)
    }

    async fn list_projects(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListProjectsResponse> {
        let projects = match self
            .ctx
            .sqlite
            .list_projects(&self.ctx.cluster.cluster_id)
            .await
        {
            Ok(projects) => projects,
            Err(e) => return rpc(Err(DaemonError::from(e))),
        };
        // `is_git_repo` is computed on read: a plain folder may be `git init`-ed later.
        let projects = futures::future::join_all(projects.into_iter().map(|project| async move {
            let is_git_repo =
                soramux_runtime::worktree::is_git_work_tree(Path::new(&project.repo_root)).await;
            Project {
                is_git_repo,
                ..project
            }
        }))
        .await;
        rpc(Ok(ListProjectsResponse {
            projects,
            ..Default::default()
        }))
    }

    async fn analyze_worktrees(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, AnalyzeWorktreesRequest>,
    ) -> ServiceResult<AnalyzeWorktreesResponse> {
        let project_id = request.to_owned_message().project_id;
        let result = async {
            Self::require_project(&Caller::of(&ctx), &project_id)?;
            self.worktree_call(|r| WorktreeMsg::Analyze {
                project_id,
                reply: r,
            })
            .await
        }
        .await;
        rpc(result)
    }

    async fn prune_worktrees(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, PruneWorktreesRequest>,
    ) -> ServiceResult<PruneWorktreesResponse> {
        let request = request.to_owned_message();
        let result = async {
            Self::require_project(&Caller::of(&ctx), &request.project_id)?;
            self.worktree_call(|r| WorktreeMsg::Prune {
                project_id: request.project_id,
                dry_run: request.dry_run,
                include_dirty: request.include_dirty,
                reply: r,
            })
            .await
        }
        .await;
        rpc(result)
    }

    async fn lock_worktree(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, LockWorktreeRequest>,
    ) -> ServiceResult<WorktreeInfo> {
        let request = request.to_owned_message();
        let result = async {
            Self::require_project(&Caller::of(&ctx), &request.project_id)?;
            self.worktree_call(|r| WorktreeMsg::Lock {
                project_id: request.project_id,
                slug: request.slug,
                reason: request.reason,
                reply: r,
            })
            .await
        }
        .await;
        rpc(result)
    }

    async fn unlock_worktree(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, UnlockWorktreeRequest>,
    ) -> ServiceResult<WorktreeInfo> {
        let request = request.to_owned_message();
        let result = async {
            Self::require_project(&Caller::of(&ctx), &request.project_id)?;
            self.worktree_call(|r| WorktreeMsg::Unlock {
                project_id: request.project_id,
                slug: request.slug,
                reply: r,
            })
            .await
        }
        .await;
        rpc(result)
    }

    async fn list_directory(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ListDirectoryRequest>,
    ) -> ServiceResult<ListDirectoryResponse> {
        let request = request.to_owned_message();
        let result = async {
            let dir = self
                .session_dir(&Caller::of(&ctx), &request.session_id)
                .await?;
            let entries = workspace::list_directory(&dir, &request.relative_path).await?;
            Ok(ListDirectoryResponse {
                entries,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn read_file(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ReadFileRequest>,
    ) -> ServiceResult<ReadFileResponse> {
        let request = request.to_owned_message();
        let result = async {
            let dir = self
                .session_dir(&Caller::of(&ctx), &request.session_id)
                .await?;
            Ok(
                workspace::read_file_bounded(&dir, &request.relative_path, request.max_bytes)
                    .await?,
            )
        }
        .await;
        rpc(result)
    }

    async fn get_git_diff(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, GetGitDiffRequest>,
    ) -> ServiceResult<GetGitDiffResponse> {
        let request = request.to_owned_message();
        let result = async {
            let dir = self
                .session_dir(&Caller::of(&ctx), &request.session_id)
                .await?;
            Ok(workspace::get_git_diff_scoped(&dir, &request).await?)
        }
        .await;
        rpc(result)
    }

    async fn get_git_status(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, GetGitStatusRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        let request = request.to_owned_message();
        let result = async {
            let session = self
                .scoped_session(&Caller::of(&ctx), &request.session_id)
                .await?;
            let dir = PathBuf::from(&session.working_dir);
            Ok(workspace::get_git_status(&dir, session.is_worktree).await?)
        }
        .await;
        rpc(result)
    }

    async fn get_pr_status(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, GetPrStatusRequest>,
    ) -> ServiceResult<GetPrStatusResponse> {
        let request = request.to_owned_message();
        let result = async {
            let dir = self
                .session_dir(&Caller::of(&ctx), &request.session_id)
                .await?;
            Ok(workspace::get_pr_status(&dir).await?)
        }
        .await;
        rpc(result)
    }

    async fn search_workspace_files(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, SearchWorkspaceFilesRequest>,
    ) -> ServiceResult<SearchWorkspaceFilesResponse> {
        let request = request.to_owned_message();
        let result = async {
            let caller = Caller::of(&ctx);
            // Agent tokens always search their own session worktree, even when the request
            // omits `session_id` and only names the project.
            let session_id = caller.scope_session(&request.session_id)?;
            let root = if session_id.is_empty() {
                Self::require_project(&caller, &request.project_id)?;
                let project = self
                    .ctx
                    .sqlite
                    .get_project(&request.project_id)
                    .await?
                    .ok_or_else(|| {
                        DaemonError::not_found(format!(
                            "project `{}` not found",
                            request.project_id
                        ))
                    })?;
                PathBuf::from(project.repo_root)
            } else {
                // A session-scoped agent may also name its project; reject any other project
                // even though the searched root is the (already scoped) session worktree.
                if !request.project_id.is_empty() {
                    Self::require_project(&caller, &request.project_id)?;
                }
                self.session_dir(&caller, &session_id).await?
            };
            Ok(workspace::search_workspace_files(
                &root,
                &request.query,
                usize::try_from(request.limit).unwrap_or(usize::MAX),
            )
            .await?)
        }
        .await;
        rpc(result)
    }

    async fn browse_host_directory(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, BrowseHostDirectoryRequest>,
    ) -> ServiceResult<BrowseHostDirectoryResponse> {
        let request = request.to_owned_message();
        let result = workspace::browse_host_directory(
            &self.ctx.browse_roots,
            self.ctx.home_dir.as_deref(),
            &request.path,
            request.include_hidden,
        )
        .await
        .map_err(|err| match err {
            // Do not echo canonical symlink targets in escape errors.
            RuntimeError::PathEscape { .. } => {
                DaemonError::PermissionDenied("path is outside configured browse roots".to_owned())
            }
            other => DaemonError::from(other),
        });
        rpc(result)
    }

    async fn list_workspace_layouts(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ListWorkspaceLayoutsRequest>,
    ) -> ServiceResult<ListWorkspaceLayoutsResponse> {
        let request = request.to_owned_message();
        let result = async {
            let (scope, client_kind) =
                validate_layout_filters(&request.scope, &request.client_kind)?;
            let presets = self
                .ctx
                .sqlite
                .list_workspace_layouts(scope.unwrap_or_default(), client_kind.unwrap_or_default())
                .await?;
            Ok(ListWorkspaceLayoutsResponse {
                presets,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn save_workspace_layout(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SaveWorkspaceLayoutRequest>,
    ) -> ServiceResult<WorkspaceLayoutPreset> {
        let request = request.to_owned_message();
        let result = async {
            let scope = if request.scope.trim().is_empty() {
                WORKSPACE_LAYOUT_SCOPE_GLOBAL
            } else {
                request.scope.trim()
            };
            let client_kind = if request.client_kind.trim().is_empty() {
                WORKSPACE_LAYOUT_CLIENT_WEB
            } else {
                request.client_kind.trim()
            };
            validate_layout_save(
                &request.preset_id,
                &request.name,
                scope,
                client_kind,
                request.schema_version,
                &request.layout_json,
            )?;
            let preset = WorkspaceLayoutPreset {
                preset_id: if request.preset_id.is_empty() {
                    uuid::Uuid::now_v7().to_string()
                } else {
                    request.preset_id
                },
                name: request.name.trim().to_owned(),
                scope: scope.to_owned(),
                client_kind: client_kind.to_owned(),
                schema_version: request.schema_version,
                layout_json: request.layout_json,
                is_default: request.is_default,
                updated_unix_ms: now_ms(),
                ..Default::default()
            };
            self.ctx.sqlite.save_workspace_layout(&preset).await?;
            publish_layout_changed(&self.ctx, &preset);
            Ok(preset)
        }
        .await;
        rpc(result)
    }

    async fn delete_workspace_layout(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, DeleteWorkspaceLayoutRequest>,
    ) -> ServiceResult<Empty> {
        let request = request.to_owned_message();
        let result = async {
            if request.preset_id.is_empty() {
                return Err(DaemonError::invalid("preset_id is required"));
            }
            let removed = self
                .ctx
                .sqlite
                .delete_workspace_layout(&request.preset_id)
                .await?;
            if removed {
                publish_layout_deleted(&self.ctx, &request.preset_id);
            }
            Ok(Empty::default())
        }
        .await;
        rpc(result)
    }
}

fn publish_layout_changed(ctx: &SharedCtx, preset: &WorkspaceLayoutPreset) {
    ctx.publish(
        WorkspaceLayoutChanged {
            preset_id: preset.preset_id.clone(),
            scope: preset.scope.clone(),
            client_kind: preset.client_kind.clone(),
            deleted: false,
            preset: preset.clone().into(),
            ..Default::default()
        }
        .into(),
    );
}

fn publish_layout_deleted(ctx: &SharedCtx, preset_id: &str) {
    ctx.publish(
        WorkspaceLayoutChanged {
            preset_id: preset_id.to_owned(),
            deleted: true,
            ..Default::default()
        }
        .into(),
    );
}
