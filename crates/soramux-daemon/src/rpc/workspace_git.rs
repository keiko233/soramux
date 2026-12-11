//! Operator-only Git write loop, viewed-file tracking, and optimistic-locked file editing (ADR 0016).

use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    CreatePullRequestRequest, DiscardGitChangesRequest, GetGitStatusResponse, GetPrStatusResponse,
    GitCommitRequest, GitCommitResponse, GitPushRequest, GitPushResponse, ListViewedFilesRequest,
    ListViewedFilesResponse, SetFileViewedRequest, SetFileViewedResponse, StageGitChangesRequest,
    UnstageGitChangesRequest, WriteFileRequest, WriteFileResponse,
};

use crate::rpc::Caller;
use crate::rpc::workspace::WorkspaceRpc;

#[allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "async seam signature preserved for ADR 0016-0021 PR implementations"
)]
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
        _request: ServiceRequest<'_, WriteFileRequest>,
    ) -> ServiceResult<WriteFileResponse> {
        Self::require_operator(ctx)?;
        let _ = &self.ctx;
        Err(ConnectError::unimplemented("WriteFile: pending ADR 0016"))
    }

    pub(crate) async fn handle_set_file_viewed(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, SetFileViewedRequest>,
    ) -> ServiceResult<SetFileViewedResponse> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "SetFileViewed: pending ADR 0016",
        ))
    }

    pub(crate) async fn handle_list_viewed_files(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, ListViewedFilesRequest>,
    ) -> ServiceResult<ListViewedFilesResponse> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "ListViewedFiles: pending ADR 0016",
        ))
    }

    pub(crate) async fn handle_stage_git_changes(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, StageGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "StageGitChanges: pending ADR 0016",
        ))
    }

    pub(crate) async fn handle_unstage_git_changes(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, UnstageGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "UnstageGitChanges: pending ADR 0016",
        ))
    }

    pub(crate) async fn handle_discard_git_changes(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, DiscardGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "DiscardGitChanges: pending ADR 0016",
        ))
    }

    pub(crate) async fn handle_git_commit(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, GitCommitRequest>,
    ) -> ServiceResult<GitCommitResponse> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented("GitCommit: pending ADR 0016"))
    }

    pub(crate) async fn handle_git_push(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, GitPushRequest>,
    ) -> ServiceResult<GitPushResponse> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented("GitPush: pending ADR 0016"))
    }

    pub(crate) async fn handle_create_pull_request(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, CreatePullRequestRequest>,
    ) -> ServiceResult<GetPrStatusResponse> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "CreatePullRequest: pending ADR 0016",
        ))
    }
}
