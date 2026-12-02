//! `ClusterService` (admin; agent tokens are rejected by the middleware).
//!
//! `RegisterPeer` has two callers: the local operator starts the outbound pairing ceremony
//! (`soramux cluster pair`), while a peer daemon on the federation listener registers itself
//! (its key already proven by mTLS and its header signature).

use buffa::MessageField;
use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use soramux_core::agent::DEFAULT_AGENTS;
use soramux_core::proto::{
    AgentCapability, AgentProvider, ClusterInfoResponse, Empty, GetProfileCapabilitiesRequest,
    ListAgentCapabilitiesResponse, ListPeersResponse, PeerNode, PingRequest, PingResponse,
    RefreshAgentCapabilitiesRequest, RegisterPeerRequest, RemovePeerRequest, RuntimeKind,
};
use soramux_proto::connect::soramux::v1::ClusterService;

use crate::actors::event_bus::EventBusMsg;
use crate::actors::peer::PeerRegistryMsg;
use crate::actors::session_supervisor::SessionSupervisorMsg;
use soramux_transport::PeerPublicKey;

use crate::context::{SharedCtx, call, call_infallible, now_ms};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::{Caller, rpc};

/// Upper bound for the outbound pairing ceremony (two TLS dials and two RPCs).
const PAIR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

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
        let (oci, platform) = tokio::join!(
            self.ctx.available_oci_runtimes(),
            self.ctx.available_platform_runtimes()
        );
        let available_runtimes = std::iter::once(RuntimeKind::RUNTIME_KIND_HOST)
            .chain(oci)
            .chain(platform)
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
            ed25519_pubkey: self.ctx.federation.identity.public_key().encode(),
            peer_endpoint_url: self
                .ctx
                .federation
                .advertise_url
                .clone()
                .unwrap_or_default(),
            ..Default::default()
        })
    }

    async fn capabilities(&self) -> DaemonResult<ListAgentCapabilitiesResponse> {
        let detected_agents = tokio::task::spawn_blocking(soramux_runtime::host::detect_agents)
            .await
            .map_err(|e| DaemonError::Internal(format!("agent detection task: {e}")))?;
        let sessions = self.ctx.sessions()?;
        let observed = call_infallible(
            &sessions,
            |r| SessionSupervisorMsg::ObservedCapabilities { reply: r },
            None,
        )
        .await?;

        let mut agents = Vec::with_capacity(DEFAULT_AGENTS.len() + 1);
        for spec in DEFAULT_AGENTS {
            let detected = detected_agents
                .iter()
                .find(|d| d.provider.as_known() == Some(spec.provider));
            let acp_available = detected.is_some_and(|d| d.acp_available);
            let pty_available = detected.is_some_and(|d| d.pty_available);
            let acp_command = detected.map_or_else(String::new, |d| d.acp_command.clone());
            let version = detected.map_or_else(String::new, |d| d.version.clone());

            let (
                models,
                default_model_id,
                efforts,
                default_reasoning_effort,
                supports_live_model_switch,
                source,
            ) = if let Some(cached) = observed.get(&spec.provider) {
                (
                    cached.models.clone(),
                    cached.default_model_id.clone(),
                    cached.efforts.clone(),
                    cached.default_reasoning_effort.clone(),
                    acp_available && cached.supports_live_model_switch,
                    "acp_cached".to_owned(),
                )
            } else {
                let models: Vec<_> = spec
                    .models
                    .iter()
                    .map(soramux_core::agent::StaticOption::to_model_option)
                    .collect();
                let efforts: Vec<_> = spec
                    .efforts
                    .iter()
                    .map(soramux_core::agent::StaticOption::to_effort_option)
                    .collect();
                let source = if models.is_empty() && efforts.is_empty() {
                    "none"
                } else {
                    "static"
                };
                (
                    models,
                    spec.default_model_id.to_owned(),
                    efforts,
                    spec.default_reasoning_effort.to_owned(),
                    acp_available,
                    source.to_owned(),
                )
            };

            agents.push(AgentCapability {
                provider: spec.provider.into(),
                display_name: spec.display_name.to_owned(),
                acp_available,
                pty_available,
                acp_command,
                version,
                models,
                default_model_id,
                efforts,
                default_reasoning_effort,
                supports_live_model_switch,
                source,
                ..Default::default()
            });
        }

        // Custom user-supplied command (model/effort are reported only when an ACP custom
        // session runs; pre-session catalog has no static assumptions).
        agents.push(AgentCapability {
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
            display_name: "Custom command".to_owned(),
            acp_available: false,
            pty_available: true,
            source: "none".to_owned(),
            ..Default::default()
        });

        Ok(ListAgentCapabilitiesResponse {
            agents,
            ..Default::default()
        })
    }

    async fn register(
        &self,
        caller: &Caller,
        request: RegisterPeerRequest,
    ) -> DaemonResult<PeerNode> {
        let peers = self.ctx.peers()?;
        match caller {
            Caller::Operator => {
                call(
                    &peers,
                    |r| PeerRegistryMsg::Pair { request, reply: r },
                    Some(PAIR_TIMEOUT),
                )
                .await
            }
            Caller::Peer(peer_id) | Caller::PairingPeer { peer_id, .. } => {
                let key = if let Caller::PairingPeer { key, .. } = caller {
                    *key
                } else {
                    let registered = call_infallible(
                        &peers,
                        |r| PeerRegistryMsg::KeyOf {
                            cluster_id: peer_id.clone(),
                            reply: r,
                        },
                        None,
                    )
                    .await?;
                    registered.ok_or_else(|| {
                        DaemonError::Unauthenticated(format!("unknown peer `{peer_id}`"))
                    })?
                };
                // The body must describe the very identity that authenticated the request.
                let claimed = PeerPublicKey::decode(&request.ed25519_pubkey)
                    .map_err(|e| DaemonError::invalid(e.to_string()))?;
                if claimed != key {
                    return Err(DaemonError::Unauthenticated(
                        "ed25519_pubkey does not match the peer's TLS identity".into(),
                    ));
                }
                if request.alias != *peer_id {
                    return Err(DaemonError::Unauthenticated(
                        "alias must equal the signed x-soramux-peer-id".into(),
                    ));
                }
                call(
                    &peers,
                    |r| PeerRegistryMsg::Accept {
                        cluster_id: request.alias,
                        key,
                        endpoint_url: request.endpoint_url,
                        auth_token: request.auth_token,
                        reply: r,
                    },
                    None,
                )
                .await
            }
            Caller::Agent(_) => Err(DaemonError::PermissionDenied(
                "agents cannot register peers".into(),
            )),
        }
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

    async fn list_agent_capabilities(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListAgentCapabilitiesResponse> {
        rpc(self.capabilities().await)
    }

    fn get_profile_capabilities(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, GetProfileCapabilitiesRequest>,
    ) -> impl Future<Output = ServiceResult<ListAgentCapabilitiesResponse>> + Send {
        std::future::ready(Err(ConnectError::unimplemented(
            "GetProfileCapabilities is not yet wired to CapabilityRegistryActor",
        )))
    }

    fn refresh_agent_capabilities(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, RefreshAgentCapabilitiesRequest>,
    ) -> impl Future<Output = ServiceResult<ListAgentCapabilitiesResponse>> + Send {
        std::future::ready(Err(ConnectError::unimplemented(
            "RefreshAgentCapabilities is not yet wired to CapabilityRegistryActor",
        )))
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
        ctx: RequestContext,
        request: ServiceRequest<'_, RegisterPeerRequest>,
    ) -> ServiceResult<PeerNode> {
        let caller = Caller::of(&ctx);
        rpc(self.register(&caller, request.to_owned_message()).await)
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
