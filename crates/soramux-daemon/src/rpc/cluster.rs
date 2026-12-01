//! `ClusterService` (admin; agent tokens are rejected by the middleware).

use buffa::MessageField;
use connectrpc::{RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::{
    ClusterInfoResponse, Empty, ListPeersResponse, PeerNode, PingRequest, PingResponse,
    RegisterPeerRequest, RemovePeerRequest, RuntimeKind,
};
use soramux_proto::connect::soramux::v1::ClusterService;

use crate::actors::event_bus::EventBusMsg;
use crate::actors::peer::PeerRegistryMsg;
use crate::actors::session_supervisor::SessionSupervisorMsg;
use crate::context::{SharedCtx, call, call_infallible, now_ms};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::rpc;

/// `ClusterService` implementation.
#[derive(Debug)]
pub struct ClusterRpc {
    ctx: SharedCtx,
}

impl ClusterRpc {
    pub(crate) fn new(ctx: &SharedCtx) -> Self {
        Self { ctx: ctx.clone() }
    }

    async fn info(&self) -> DaemonResult<ClusterInfoResponse> {
        let bus = self.ctx.event_bus()?;
        let latest_event_seq = call(&bus, |r| EventBusMsg::LatestSeq { reply: r }, None).await?;
        let sessions = self.ctx.sessions()?;
        let active_sessions = call_infallible(
            &sessions,
            |r| SessionSupervisorMsg::ActiveCount { reply: r },
            None,
        )
        .await?;
        let detected_agents = tokio::task::spawn_blocking(soramux_runtime::host::detect_agents)
            .await
            .map_err(|e| DaemonError::Internal(format!("agent detection task: {e}")))?;
        let detected_providers = detected_agents
            .iter()
            .filter(|a| a.acp_available || a.pty_available)
            .map(|a| a.provider)
            .collect();
        let available_runtimes = std::iter::once(RuntimeKind::RUNTIME_KIND_HOST)
            .chain(self.ctx.available_oci_runtimes().await)
            .map(Into::into)
            .collect();
        Ok(ClusterInfoResponse {
            self_: MessageField::some(self.ctx.cluster.clone()),
            daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
            latest_event_seq,
            active_sessions,
            detected_providers,
            available_runtimes,
            detected_agents,
            ..Default::default()
        })
    }
}

#[allow(
    refining_impl_trait,
    reason = "handlers return owned response messages, which implement Encodable"
)]
impl ClusterService for ClusterRpc {
    async fn get_cluster_info(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ClusterInfoResponse> {
        rpc(self.info().await)
    }

    async fn list_peers(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListPeersResponse> {
        let result = async {
            let peers = self.ctx.peers()?;
            let peers = call(&peers, |r| PeerRegistryMsg::List { reply: r }, None).await?;
            Ok(ListPeersResponse {
                self_: MessageField::some(self.ctx.cluster.clone()),
                peers,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn register_peer(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, RegisterPeerRequest>,
    ) -> ServiceResult<PeerNode> {
        let request = request.to_owned_message();
        let result = async {
            let peers = self.ctx.peers()?;
            call(
                &peers,
                |r| PeerRegistryMsg::Register { request, reply: r },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn remove_peer(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, RemovePeerRequest>,
    ) -> ServiceResult<Empty> {
        let cluster_id = request.to_owned_message().cluster_id;
        let result = async {
            let peers = self.ctx.peers()?;
            call(
                &peers,
                |r| PeerRegistryMsg::Remove {
                    cluster_id,
                    reply: r,
                },
                None,
            )
            .await
            .map(|()| Empty::default())
        }
        .await;
        rpc(result)
    }

    fn ping(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, PingRequest>,
    ) -> impl Future<Output = ServiceResult<PingResponse>> + Send {
        std::future::ready(rpc(Ok(PingResponse {
            server_unix_ms: now_ms(),
            cluster_id: self.ctx.cluster.cluster_id.clone(),
            ..Default::default()
        })))
    }
}
