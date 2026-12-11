//! Multi-repo workspace topologies, TOFU `soramux.toml` lifecycle hooks, worktree handoff,
//! and automated quota failover policies (ADR 0019).

use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    AccountFailoverPolicy, AddProjectRepositoryRequest, ApproveProjectConfigRequest, Empty,
    GetAccountFailoverPoliciesResponse, HandoffToWorktreeRequest, Project, ProjectActionState,
    RemoveProjectRepositoryRequest, RunProjectActionRequest, Session, StopProjectActionRequest,
};

use crate::rpc::Caller;
use crate::rpc::account::AccountRpc;
use crate::rpc::session::SessionRpc;
use crate::rpc::workspace::WorkspaceRpc;

#[allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "async seam signature preserved for ADR 0016-0021 PR implementations"
)]
impl WorkspaceRpc {
    pub(crate) async fn handle_add_project_repository(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, AddProjectRepositoryRequest>,
    ) -> ServiceResult<Project> {
        Self::require_operator(ctx)?;
        let _ = &self.ctx;
        Err(ConnectError::unimplemented(
            "AddProjectRepository: pending ADR 0019",
        ))
    }

    pub(crate) async fn handle_remove_project_repository(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, RemoveProjectRepositoryRequest>,
    ) -> ServiceResult<Project> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "RemoveProjectRepository: pending ADR 0019",
        ))
    }

    pub(crate) async fn handle_approve_project_config(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, ApproveProjectConfigRequest>,
    ) -> ServiceResult<Project> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "ApproveProjectConfig: pending ADR 0019",
        ))
    }

    pub(crate) async fn handle_run_project_action(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, RunProjectActionRequest>,
    ) -> ServiceResult<ProjectActionState> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "RunProjectAction: pending ADR 0019",
        ))
    }

    pub(crate) async fn handle_stop_project_action(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, StopProjectActionRequest>,
    ) -> ServiceResult<ProjectActionState> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "StopProjectAction: pending ADR 0019",
        ))
    }
}

#[allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "async seam signature preserved for ADR 0016-0021 PR implementations"
)]
impl SessionRpc {
    pub(crate) async fn handle_handoff_to_worktree(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, HandoffToWorktreeRequest>,
    ) -> ServiceResult<Session> {
        Self::require_operator(ctx)?;
        let _ = &self.ctx;
        Err(ConnectError::unimplemented(
            "HandoffToWorktree: pending ADR 0019",
        ))
    }
}

#[allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "async seam signature preserved for ADR 0016-0021 PR implementations"
)]
impl AccountRpc {
    pub(crate) async fn handle_get_account_failover_policies(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<GetAccountFailoverPoliciesResponse> {
        match Caller::of(ctx) {
            Caller::Operator | Caller::Peer(_) => {}
            Caller::Agent(_) | Caller::PairingPeer { .. } => {
                return Err(ConnectError::permission_denied(
                    "procedure is restricted to operators",
                ));
            }
        }
        let _ = &self.ctx;
        Err(ConnectError::unimplemented(
            "GetAccountFailoverPolicies: pending ADR 0019",
        ))
    }

    pub(crate) async fn handle_set_account_failover_policy(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, AccountFailoverPolicy>,
    ) -> ServiceResult<AccountFailoverPolicy> {
        match Caller::of(ctx) {
            Caller::Operator | Caller::Peer(_) => {}
            Caller::Agent(_) | Caller::PairingPeer { .. } => {
                return Err(ConnectError::permission_denied(
                    "procedure is restricted to operators",
                ));
            }
        }
        Err(ConnectError::unimplemented(
            "SetAccountFailoverPolicy: pending ADR 0019",
        ))
    }
}
