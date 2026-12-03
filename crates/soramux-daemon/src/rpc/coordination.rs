//! `CoordinationService`: the agent + human coordination surface.
//!
//! Agent tokens may call `AskHuman`, `SendMessage`, `ListMessages`, `DelegateTask` and
//! `ReportTaskStatus` for their own session only; `ResolveAsk` / `ListPendingAsks` are human
//! inbox actions (rejected for agents by the middleware).
//!
//! ## Cross-cluster (docs/architecture/multi-cluster-mesh.md#cross-cluster-delegation)
//!
//! - `DelegateTask` with a remote `target_cluster_id` and `SendMessage` with a remote
//!   `to_cluster_id` are forwarded to that peer (pinned mTLS, signed as this daemon) after the
//!   caller is scoped here. A peer failure is returned with its own code (`unavailable` when the
//!   peer is unreachable); there is never a local fallback. Agents may use these fields even
//!   though they cannot route with `x-cluster-id`.
//! - When a paired peer calls `DelegateTask` here, the parent session lives on the peer: the child
//!   is created without a local parent row (`provider` is then required). When a peer calls
//!   `SendMessage`, `from_cluster_id` is the peer's id.
//! - `ReportTaskStatus` always records this cluster's id; a parent cluster sees the report through
//!   a proxied `WatchEvents` (`x-cluster-id: <this cluster>`).

use std::time::Duration;

use connectrpc::client::CallOptions;
use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    AgentMessage, AskHumanRequest, AskRequest, AskResolution, DelegateTaskRequest,
    DelegateTaskResponse, Empty, ListMessagesRequest, ListMessagesResponse,
    ListPendingAsksResponse, ReportTaskStatusRequest, ResolveAskRequest, SendMessageRequest,
    TaskReport,
};
use soramux_core::storage::SessionStore as _;
use soramux_proto::connect::soramux::v1::{CoordinationService, CoordinationServiceClient};
use tokio::sync::oneshot;

use crate::actors::coordination::{
    CoordinationMsg, apply_remote_delegation_inheritance, with_resolution,
};
use crate::context::{SharedCtx, call};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::cluster_router::{ResolvedPeerClient, resolve_peer};
use crate::rpc::{CLUSTER_HEADER, Caller, rpc};

/// `CoordinationService` implementation.
#[derive(Debug)]
pub struct CoordinationRpc {
    ctx: SharedCtx,
}

impl CoordinationRpc {
    pub(crate) fn new(ctx: &SharedCtx) -> Self {
        Self { ctx: ctx.clone() }
    }

    /// Resolves a remote coordination target. Peers never relay to a third cluster.
    async fn remote(
        &self,
        caller: &Caller,
        target: &str,
    ) -> Result<ResolvedPeerClient, ConnectError> {
        if matches!(caller, Caller::Peer(_) | Caller::PairingPeer { .. }) {
            return Err(ConnectError::permission_denied(format!(
                "cluster `{target}` is not served here; peer requests are never forwarded again"
            )));
        }
        soramux_core::ids::ClusterId::parse(target)
            .map_err(|e| ConnectError::invalid_argument(e.to_string()))?;
        let peer = resolve_peer(&self.ctx, target).await?;
        let client =
            CoordinationServiceClient::new(peer.client.clone(), peer.client.client_config());
        Ok(ResolvedPeerClient {
            cluster_id: peer.cluster_id,
            client,
        })
    }

    /// `DelegateTask` placed on a peer cluster.
    async fn delegate_remote(
        &self,
        caller: &Caller,
        mut request: DelegateTaskRequest,
    ) -> Result<DelegateTaskResponse, ConnectError> {
        request.parent_session_id = caller.scope_session(&request.parent_session_id)?;
        if request.parent_session_id.is_empty() {
            return Err(DaemonError::invalid("parent_session_id is required").into());
        }
        if request.prompt.trim().is_empty() {
            return Err(DaemonError::invalid("prompt is required").into());
        }
        let parent = self
            .ctx
            .sqlite
            .get_session(&request.parent_session_id)
            .await
            .map_err(DaemonError::from)?
            .ok_or_else(|| {
                DaemonError::not_found(format!(
                    "parent session `{}` not found",
                    request.parent_session_id
                ))
            })?;
        // Profiles and projects are cluster-local, so only the provider / provider_id is
        // inherited (ADR 0010 §6); an explicit profile_id / project_id names the peer's own
        // records.
        apply_remote_delegation_inheritance(&parent, &mut request);
        let peer = self.remote(caller, &request.target_cluster_id).await?;
        request.target_cluster_id.clone_from(&peer.cluster_id);
        let timeout = self.ctx.tunables.agent_start_timeout + Duration::from_secs(90);
        let options = CallOptions::default()
            .with_timeout(timeout)
            .with_header(CLUSTER_HEADER, peer.cluster_id.clone());
        let mut response = peer
            .client
            .delegate_task_with_options(request, options)
            .await?
            .into_owned();
        if response.target_cluster_id.is_empty() {
            response.target_cluster_id = peer.cluster_id;
        }
        Ok(response)
    }

    /// `SendMessage` to a session on a peer cluster.
    async fn send_remote(
        &self,
        caller: &Caller,
        mut request: SendMessageRequest,
    ) -> Result<AgentMessage, ConnectError> {
        if request.to_session_id.is_empty() {
            return Err(DaemonError::invalid("to_session_id is required").into());
        }
        // Agents always send as themselves (the token prevents sender spoofing).
        request.from_session_id = caller.scope_session(&request.from_session_id)?;
        let peer = self.remote(caller, &request.to_cluster_id).await?;
        request.to_cluster_id.clone_from(&peer.cluster_id);
        let options = CallOptions::default().with_header(CLUSTER_HEADER, peer.cluster_id.clone());
        Ok(peer
            .client
            .send_message_with_options(request, options)
            .await?
            .into_owned())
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
        if !self.ctx.is_local_cluster(&request.to_cluster_id) {
            return self
                .send_remote(&caller, request)
                .await
                .map(connectrpc::Response::new);
        }
        let from_cluster_id = match &caller {
            Caller::Peer(peer_id) => Some(peer_id.clone()),
            _ => None,
        };
        let result = async {
            if request.to_session_id.is_empty() {
                return Err(DaemonError::invalid("to_session_id is required"));
            }
            // Agents always send as themselves (the token prevents sender spoofing).
            let from_session_id = caller.scope_session(&request.from_session_id)?;
            let coordination = self.ctx.coordination()?;
            call(
                &coordination,
                |r| CoordinationMsg::SendMessage {
                    from_cluster_id,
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
        if !self.ctx.is_local_cluster(&request.target_cluster_id) {
            return self
                .delegate_remote(&caller, request)
                .await
                .map(connectrpc::Response::new);
        }
        let parent_cluster_id = match &caller {
            Caller::Peer(peer_id) => Some(peer_id.clone()),
            _ => None,
        };
        let result = async {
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
                |r| CoordinationMsg::Delegate {
                    request,
                    parent_cluster_id,
                    reply: r,
                },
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

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "ADR 0011 Wave 0 stub; implemented in Wave 1"
    )]
    async fn get_orchestrator_capabilities(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_core::proto::GetOrchestratorCapabilitiesRequest>,
    ) -> ServiceResult<soramux_core::proto::GetOrchestratorCapabilitiesResponse> {
        Err(ConnectError::unimplemented(
            "get_orchestrator_capabilities: TODO(adr-0011 wave 1C)",
        ))
    }

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "ADR 0011 Wave 0 stub; implemented in Wave 1"
    )]
    async fn get_task_status(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_core::proto::GetTaskStatusRequest>,
    ) -> ServiceResult<soramux_core::proto::DelegatedTask> {
        Err(ConnectError::unimplemented(
            "get_task_status: TODO(adr-0011 wave 1C)",
        ))
    }

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "ADR 0011 Wave 0 stub; implemented in Wave 1"
    )]
    async fn cancel_task(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_core::proto::CancelTaskRequest>,
    ) -> ServiceResult<soramux_core::proto::DelegatedTask> {
        Err(ConnectError::unimplemented(
            "cancel_task: TODO(adr-0011 wave 1C)",
        ))
    }

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "ADR 0011 Wave 0 stub; implemented in Wave 1"
    )]
    async fn list_subagents(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_core::proto::ListSubagentsRequest>,
    ) -> ServiceResult<soramux_core::proto::ListSubagentsResponse> {
        Err(ConnectError::unimplemented(
            "list_subagents: TODO(adr-0011 wave 1C)",
        ))
    }

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "ADR 0011 Wave 0 stub; implemented in Wave 1"
    )]
    async fn launch_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_core::proto::LaunchSessionRequest>,
    ) -> ServiceResult<soramux_core::proto::ManagedSessionSummary> {
        Err(ConnectError::unimplemented(
            "launch_session: TODO(adr-0011 wave 1C)",
        ))
    }

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "ADR 0011 Wave 0 stub; implemented in Wave 1"
    )]
    async fn list_managed_sessions(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_core::proto::ListManagedSessionsRequest>,
    ) -> ServiceResult<soramux_core::proto::ListManagedSessionsResponse> {
        Err(ConnectError::unimplemented(
            "list_managed_sessions: TODO(adr-0011 wave 1C)",
        ))
    }

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "ADR 0011 Wave 0 stub; implemented in Wave 1"
    )]
    async fn read_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_core::proto::ReadSessionRequest>,
    ) -> ServiceResult<soramux_core::proto::ReadSessionResponse> {
        Err(ConnectError::unimplemented(
            "read_session: TODO(adr-0011 wave 1C)",
        ))
    }

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "ADR 0011 Wave 0 stub; implemented in Wave 1"
    )]
    async fn send_to_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_core::proto::SendToSessionRequest>,
    ) -> ServiceResult<soramux_core::proto::ManagedSessionSummary> {
        Err(ConnectError::unimplemented(
            "send_to_session: TODO(adr-0011 wave 1C)",
        ))
    }

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "ADR 0011 Wave 0 stub; implemented in Wave 1"
    )]
    async fn cancel_managed_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_core::proto::CancelManagedSessionRequest>,
    ) -> ServiceResult<soramux_core::proto::ManagedSessionSummary> {
        Err(ConnectError::unimplemented(
            "cancel_managed_session: TODO(adr-0011 wave 1C)",
        ))
    }
}
