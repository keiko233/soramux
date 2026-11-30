//! `CoordinationService`: the agent + human coordination surface.
//!
//! Agent tokens may call `AskHuman`, `SendMessage`, `ListMessages`, `DelegateTask` and
//! `ReportTaskStatus` for their own session only; `ResolveAsk` / `ListPendingAsks` are human
//! inbox actions (rejected for agents by the middleware).

use std::time::Duration;

use connectrpc::{RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    AgentMessage, AskHumanRequest, AskRequest, AskResolution, DelegateTaskRequest,
    DelegateTaskResponse, Empty, ListMessagesRequest, ListMessagesResponse,
    ListPendingAsksResponse, ReportTaskStatusRequest, ResolveAskRequest, SendMessageRequest,
    TaskReport,
};
use soramux_proto::connect::soramux::v1::CoordinationService;
use tokio::sync::oneshot;

use crate::actors::coordination::{CoordinationMsg, with_resolution};
use crate::context::{SharedCtx, call};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::{Caller, rpc};

/// `CoordinationService` implementation.
#[derive(Debug)]
pub struct CoordinationRpc {
    ctx: SharedCtx,
}

impl CoordinationRpc {
    pub(crate) fn new(ctx: &SharedCtx) -> Self {
        Self { ctx: ctx.clone() }
    }

    fn require_local(&self, cluster_id: &str) -> DaemonResult<()> {
        if self.ctx.is_local_cluster(cluster_id) {
            Ok(())
        } else {
            Err(DaemonError::unavailable(format!(
                "cross-cluster coordination with `{cluster_id}` is not available yet"
            )))
        }
    }

    async fn ask(&self, caller: &Caller, mut request: AskHumanRequest) -> DaemonResult<AskRequest> {
        request.session_id = caller.scope_session(&request.session_id)?;
        let blocking = request.blocking;
        let (waiter, answer) = if blocking {
            let (tx, rx) = oneshot::channel::<AskResolution>();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let coordination = self.ctx.coordination()?;
        let ask = call(
            &coordination,
            |r| CoordinationMsg::AskHuman {
                request,
                waiter,
                reply: r,
            },
            None,
        )
        .await?;
        let Some(answer) = answer else {
            return Ok(ask);
        };
        // Blocking ask: hold the call open until `ResolveAsk` wakes us — no polling.
        tokio::select! {
            resolution = answer => resolution
                .map(|r| with_resolution(ask, r))
                .map_err(|_| DaemonError::unavailable("the ask inbox restarted; re-check ListPendingAsks")),
            () = self.ctx.shutdown.cancelled() => Err(DaemonError::unavailable("daemon is shutting down")),
        }
    }
}

#[allow(
    refining_impl_trait,
    reason = "handlers return owned response messages, which implement Encodable"
)]
impl CoordinationService for CoordinationRpc {
    async fn ask_human(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, AskHumanRequest>,
    ) -> ServiceResult<AskRequest> {
        rpc(self
            .ask(&Caller::of(&ctx), request.to_owned_message())
            .await)
    }

    async fn resolve_ask(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ResolveAskRequest>,
    ) -> ServiceResult<AskResolution> {
        let request = request.to_owned_message();
        let result = async {
            if request.ask_id.is_empty() {
                return Err(DaemonError::invalid("ask_id is required"));
            }
            let coordination = self.ctx.coordination()?;
            call(
                &coordination,
                |r| CoordinationMsg::Resolve { request, reply: r },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn list_pending_asks(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListPendingAsksResponse> {
        let result = async {
            let coordination = self.ctx.coordination()?;
            let asks = call(
                &coordination,
                |r| CoordinationMsg::ListPending { reply: r },
                None,
            )
            .await?;
            Ok(ListPendingAsksResponse {
                asks,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn send_message(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, SendMessageRequest>,
    ) -> ServiceResult<AgentMessage> {
        let caller = Caller::of(&ctx);
        let request = request.to_owned_message();
        let result = async {
            self.require_local(&request.to_cluster_id)?;
            if request.to_session_id.is_empty() {
                return Err(DaemonError::invalid("to_session_id is required"));
            }
            // Agents always send as themselves (the token prevents sender spoofing).
            let from_session_id = caller.scope_session(&request.from_session_id)?;
            let coordination = self.ctx.coordination()?;
            call(
                &coordination,
                |r| CoordinationMsg::SendMessage {
                    from_session_id,
                    to_session_id: request.to_session_id,
                    body: request.body,
                    artifact_paths: request.artifact_paths,
                    reply: r,
                },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn list_messages(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ListMessagesRequest>,
    ) -> ServiceResult<ListMessagesResponse> {
        let caller = Caller::of(&ctx);
        let request = request.to_owned_message();
        let result = async {
            let session_id = caller.scope_session(&request.session_id)?;
            let coordination = self.ctx.coordination()?;
            let messages = call(
                &coordination,
                |r| CoordinationMsg::ListMessages {
                    session_id,
                    limit: request.limit,
                    reply: r,
                },
                None,
            )
            .await?;
            Ok(ListMessagesResponse {
                messages,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn delegate_task(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, DelegateTaskRequest>,
    ) -> ServiceResult<DelegateTaskResponse> {
        let caller = Caller::of(&ctx);
        let mut request = request.to_owned_message();
        let result = async {
            self.require_local(&request.target_cluster_id)?;
            request.parent_session_id = caller.scope_session(&request.parent_session_id)?;
            if request.parent_session_id.is_empty() {
                return Err(DaemonError::invalid("parent_session_id is required"));
            }
            if !request.project_id.is_empty() {
                caller.scope_project(&request.project_id)?;
            }
            let coordination = self.ctx.coordination()?;
            let timeout = self.ctx.tunables.agent_start_timeout + Duration::from_secs(60);
            call(
                &coordination,
                |r| CoordinationMsg::Delegate { request, reply: r },
                Some(timeout),
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn report_task_status(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ReportTaskStatusRequest>,
    ) -> ServiceResult<TaskReport> {
        let caller = Caller::of(&ctx);
        let mut request = request.to_owned_message();
        let result = async {
            request.session_id = caller.scope_session(&request.session_id)?;
            let coordination = self.ctx.coordination()?;
            call(
                &coordination,
                |r| CoordinationMsg::ReportTask { request, reply: r },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }
}
