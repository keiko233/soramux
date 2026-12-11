//! `AutomationService`: autonomous bots, Markdown memory, issue triage, and PR CI watch (ADR 0020).

use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    AutomationBot, AutomationRun, BotMemoryFiles, DeleteBotRequest, Empty,
    GetBotMemoryFilesRequest, ListAutomationRunsRequest, ListAutomationRunsResponse,
    ListBotsRequest, ListBotsResponse, ListProjectIssuesRequest, ListProjectIssuesResponse,
    PrWatchStatus, SetSessionPrWatchRequest, StartSessionFromIssueRequest,
    StartSessionFromIssueResponse, TriggerBotNowRequest, UpdateBotMemoryFilesRequest,
    UpsertBotRequest,
};
use soramux_proto::connect::soramux::v1::AutomationService;

use crate::context::SharedCtx;
use crate::rpc::Caller;

/// `AutomationService` implementation.
#[derive(Debug)]
pub struct AutomationRpc {
    pub(crate) ctx: SharedCtx,
}

impl AutomationRpc {
    pub(crate) fn new(ctx: &SharedCtx) -> Self {
        Self { ctx: ctx.clone() }
    }

    fn require_operator(ctx: &RequestContext) -> Result<(), ConnectError> {
        match Caller::of(ctx) {
            Caller::Operator | Caller::Peer(_) => Ok(()),
            Caller::Agent(_) | Caller::PairingPeer { .. } => Err(ConnectError::permission_denied(
                "procedure is restricted to operators",
            )),
        }
    }
}

#[allow(
    refining_impl_trait,
    clippy::unused_async_trait_impl,
    reason = "handlers return owned response messages, which implement Encodable"
)]
impl AutomationService for AutomationRpc {
    async fn list_bots(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, ListBotsRequest>,
    ) -> ServiceResult<ListBotsResponse> {
        Self::require_operator(&ctx)?;
        let _ = &self.ctx;
        Err(ConnectError::unimplemented("ListBots: pending ADR 0020"))
    }

    async fn upsert_bot(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, UpsertBotRequest>,
    ) -> ServiceResult<AutomationBot> {
        Self::require_operator(&ctx)?;
        Err(ConnectError::unimplemented("UpsertBot: pending ADR 0020"))
    }

    async fn delete_bot(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, DeleteBotRequest>,
    ) -> ServiceResult<Empty> {
        Self::require_operator(&ctx)?;
        Err(ConnectError::unimplemented("DeleteBot: pending ADR 0020"))
    }

    async fn get_bot_memory_files(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, GetBotMemoryFilesRequest>,
    ) -> ServiceResult<BotMemoryFiles> {
        Self::require_operator(&ctx)?;
        Err(ConnectError::unimplemented(
            "GetBotMemoryFiles: pending ADR 0020",
        ))
    }

    async fn update_bot_memory_files(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, UpdateBotMemoryFilesRequest>,
    ) -> ServiceResult<BotMemoryFiles> {
        Self::require_operator(&ctx)?;
        Err(ConnectError::unimplemented(
            "UpdateBotMemoryFiles: pending ADR 0020",
        ))
    }

    async fn trigger_bot_now(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, TriggerBotNowRequest>,
    ) -> ServiceResult<AutomationRun> {
        Self::require_operator(&ctx)?;
        Err(ConnectError::unimplemented(
            "TriggerBotNow: pending ADR 0020",
        ))
    }

    async fn list_automation_runs(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, ListAutomationRunsRequest>,
    ) -> ServiceResult<ListAutomationRunsResponse> {
        Self::require_operator(&ctx)?;
        Err(ConnectError::unimplemented(
            "ListAutomationRuns: pending ADR 0020",
        ))
    }

    async fn list_project_issues(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, ListProjectIssuesRequest>,
    ) -> ServiceResult<ListProjectIssuesResponse> {
        Self::require_operator(&ctx)?;
        Err(ConnectError::unimplemented(
            "ListProjectIssues: pending ADR 0020",
        ))
    }

    async fn start_session_from_issue(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, StartSessionFromIssueRequest>,
    ) -> ServiceResult<StartSessionFromIssueResponse> {
        Self::require_operator(&ctx)?;
        Err(ConnectError::unimplemented(
            "StartSessionFromIssue: pending ADR 0020",
        ))
    }

    async fn set_session_pr_watch(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, SetSessionPrWatchRequest>,
    ) -> ServiceResult<PrWatchStatus> {
        Self::require_operator(&ctx)?;
        Err(ConnectError::unimplemented(
            "SetSessionPrWatch: pending ADR 0020",
        ))
    }
}
