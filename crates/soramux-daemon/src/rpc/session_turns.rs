//! Turn checkpoints, persistent prompt queue, session forking, and auxiliary text generation (ADR 0017).

use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    DeleteQueuedPromptRequest, EnqueuePromptRequest, ForkSessionRequest,
    GenerateSessionTextRequest, GenerateSessionTextResponse, GetPromptQueueRequest,
    ListCheckpointsRequest, ListCheckpointsResponse, PromptQueueState, RewindSessionRequest,
    Session, SetSessionGoalRequest, UpdateQueuedPromptRequest,
};

use crate::rpc::Caller;
use crate::rpc::session::SessionRpc;

#[allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "async seam signature preserved for ADR 0016-0021 PR implementations"
)]
impl SessionRpc {
    pub(crate) fn require_operator(ctx: &RequestContext) -> Result<(), ConnectError> {
        match Caller::of(ctx) {
            Caller::Operator | Caller::Peer(_) => Ok(()),
            Caller::Agent(_) | Caller::PairingPeer { .. } => Err(ConnectError::permission_denied(
                "procedure is restricted to operators",
            )),
        }
    }

    pub(crate) async fn handle_list_checkpoints(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, ListCheckpointsRequest>,
    ) -> ServiceResult<ListCheckpointsResponse> {
        Self::require_operator(ctx)?;
        let _ = &self.ctx;
        Err(ConnectError::unimplemented(
            "ListCheckpoints: pending ADR 0017",
        ))
    }

    pub(crate) async fn handle_rewind_session(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, RewindSessionRequest>,
    ) -> ServiceResult<Session> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "RewindSession: pending ADR 0017",
        ))
    }

    pub(crate) async fn handle_enqueue_prompt(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, EnqueuePromptRequest>,
    ) -> ServiceResult<PromptQueueState> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "EnqueuePrompt: pending ADR 0017",
        ))
    }

    pub(crate) async fn handle_update_queued_prompt(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, UpdateQueuedPromptRequest>,
    ) -> ServiceResult<PromptQueueState> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "UpdateQueuedPrompt: pending ADR 0017",
        ))
    }

    pub(crate) async fn handle_delete_queued_prompt(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, DeleteQueuedPromptRequest>,
    ) -> ServiceResult<PromptQueueState> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "DeleteQueuedPrompt: pending ADR 0017",
        ))
    }

    pub(crate) async fn handle_get_prompt_queue(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, GetPromptQueueRequest>,
    ) -> ServiceResult<PromptQueueState> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "GetPromptQueue: pending ADR 0017",
        ))
    }

    pub(crate) async fn handle_set_session_goal(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, SetSessionGoalRequest>,
    ) -> ServiceResult<Session> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "SetSessionGoal: pending ADR 0017",
        ))
    }

    pub(crate) async fn handle_fork_session(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, ForkSessionRequest>,
    ) -> ServiceResult<Session> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented("ForkSession: pending ADR 0017"))
    }

    pub(crate) async fn handle_generate_session_text(
        &self,
        ctx: &RequestContext,
        _request: ServiceRequest<'_, GenerateSessionTextRequest>,
    ) -> ServiceResult<GenerateSessionTextResponse> {
        Self::require_operator(ctx)?;
        Err(ConnectError::unimplemented(
            "GenerateSessionText: pending ADR 0017",
        ))
    }
}
