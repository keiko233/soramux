//! `ClusterService` (admin; agent tokens are rejected by the middleware).
//!
//! `RegisterPeer` has two callers: the local operator starts the outbound pairing ceremony
//! (`soramux cluster pair`), while a peer daemon on the federation listener registers itself
//! (its key already proven by mTLS and its header signature).

use std::collections::BTreeMap;

use buffa::{EnumValue, MessageField};
use connectrpc::{RequestContext, ServiceRequest, ServiceResult};
use soramux_core::agent::CustomAgentConfig;
use soramux_core::proto::{
    AgentCapability, AgentProvider, AgentTransport, ClusterInfoResponse, Empty,
    GetProfileCapabilitiesRequest, InstallAgentAdapterRequest, InstallAgentAdapterResponse,
    ListAcpRegistryRequest, ListAcpRegistryResponse, ListAgentCapabilitiesResponse,
    ListPeersResponse, PeerNode, PingRequest, PingResponse, RefreshAgentCapabilitiesRequest,
    RegisterPeerRequest, RemoveCustomAgentRequest, RemovePeerRequest, RuntimeKind,
    UpsertCustomAgentRequest,
};
use soramux_proto::connect::soramux::v1::ClusterService;

use crate::actors::capability::CapabilityRegistryMsg;
use crate::actors::catalog::AgentCatalogMsg;
use crate::actors::event_bus::EventBusMsg;
use crate::actors::peer::PeerRegistryMsg;
use crate::actors::session_supervisor::SessionSupervisorMsg;
use soramux_transport::PeerPublicKey;

use crate::context::{SharedCtx, call, call_infallible, now_ms};
use crate::error::{DaemonError, DaemonResult};
use crate::registry::{load_cached_registry, project_registry_entries, sync_registry_to_cache};
use crate::rpc::{Caller, rpc};

/// Upper bound for the outbound pairing ceremony (two TLS dials and two RPCs).
const PAIR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

fn parse_optional_provider(value: EnumValue<AgentProvider>) -> DaemonResult<Option<AgentProvider>> {
    match value {
        EnumValue::Known(AgentProvider::AGENT_PROVIDER_UNSPECIFIED) => Ok(None),
        EnumValue::Known(provider) => Ok(Some(provider)),
        EnumValue::Unknown(raw) => Err(DaemonError::invalid(format!(
            "unknown agent provider value {raw}"
        ))),
    }
}

/// `ClusterService` implementation.
#[derive(Debug)]
pub struct ClusterRpc {
    pub(crate) ctx: SharedCtx,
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
        let catalog = self.ctx.catalog();
        let data_dir = self.ctx.data_dir.clone();
        let detected_agents = tokio::task::spawn_blocking(move || {
            let env = soramux_runtime::resolver::ResolverEnv::from_system(data_dir)
                .with_verified_tier2(catalog.verified_tier2_binaries.clone());
            soramux_runtime::host::detect_agents_with_catalog(
                &catalog,
                RuntimeKind::RUNTIME_KIND_HOST,
                &env,
            )
        })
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
        let registry = self.ctx.capabilities()?;
        let agents = call(
            &registry,
            |r| CapabilityRegistryMsg::List { reply: r },
            None,
        )
        .await?;
        Ok(ListAgentCapabilitiesResponse {
            agents,
            ..Default::default()
        })
    }

    async fn profile_capabilities(
        &self,
        request: GetProfileCapabilitiesRequest,
    ) -> DaemonResult<ListAgentCapabilitiesResponse> {
        let provider = parse_optional_provider(request.provider)?;
        let provider_id = (!request.provider_id.trim().is_empty()).then_some(request.provider_id);
        let profile_id = (!request.profile_id.trim().is_empty()).then_some(request.profile_id);
        let registry = self.ctx.capabilities()?;
        let agents = call(
            &registry,
            |r| CapabilityRegistryMsg::Get {
                provider,
                provider_id,
                profile_id,
                reply: r,
            },
            None,
        )
        .await?;
        Ok(ListAgentCapabilitiesResponse {
            agents,
            ..Default::default()
        })
    }

    async fn refresh_capabilities(
        &self,
        request: RefreshAgentCapabilitiesRequest,
    ) -> DaemonResult<ListAgentCapabilitiesResponse> {
        let provider = parse_optional_provider(request.provider)?;
        let provider_id = (!request.provider_id.trim().is_empty()).then_some(request.provider_id);
        let profile_id = (!request.profile_id.trim().is_empty()).then_some(request.profile_id);
        let force = request.force;
        let registry = self.ctx.capabilities()?;
        let agents = call(
            &registry,
            |r| CapabilityRegistryMsg::Refresh {
                provider,
                provider_id,
                profile_id,
                force,
                reply: r,
            },
            None,
        )
        .await?;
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

    async fn sync_registry(&self) -> DaemonResult<ListAcpRegistryResponse> {
        let catalog = self.ctx.catalog();
        let (entries, synced_unix_ms) = sync_registry_to_cache(
            self.ctx.adapter_installer.fetcher(),
            &self.ctx.data_dir,
            &catalog.acp.registry_url,
        )
        .await?;
        let projected = project_registry_entries(&entries, &catalog, "");
        Ok(ListAcpRegistryResponse {
            entries: projected,
            synced_unix_ms,
            ..Default::default()
        })
    }

    async fn list_registry(
        &self,
        request: ListAcpRegistryRequest,
    ) -> DaemonResult<ListAcpRegistryResponse> {
        let data_dir = self.ctx.data_dir.clone();
        let (entries, synced_unix_ms) =
            tokio::task::spawn_blocking(move || load_cached_registry(&data_dir))
                .await
                .map_err(|e| DaemonError::Internal(format!("load cached registry: {e}")))??;
        let catalog = self.ctx.catalog();
        let projected = project_registry_entries(&entries, &catalog, &request.query);
        Ok(ListAcpRegistryResponse {
            entries: projected,
            synced_unix_ms,
            ..Default::default()
        })
    }

    async fn install_adapter(
        &self,
        caller: &Caller,
        request: InstallAgentAdapterRequest,
    ) -> DaemonResult<InstallAgentAdapterResponse> {
        if matches!(caller, Caller::Agent(_)) {
            return Err(DaemonError::PermissionDenied(
                "agents cannot install adapters".into(),
            ));
        }
        self.ctx
            .adapter_installer
            .start_install(&self.ctx, request)
            .await
    }

    async fn upsert_custom(
        &self,
        request: UpsertCustomAgentRequest,
    ) -> DaemonResult<AgentCapability> {
        let transport = match request.transport {
            EnumValue::Known(AgentTransport::AGENT_TRANSPORT_ACP) => {
                AgentTransport::AGENT_TRANSPORT_ACP
            }
            EnumValue::Known(AgentTransport::AGENT_TRANSPORT_TERMINAL) => {
                AgentTransport::AGENT_TRANSPORT_TERMINAL
            }
            EnumValue::Known(other) => {
                return Err(DaemonError::invalid(format!(
                    "custom agent transport must be AGENT_TRANSPORT_ACP or AGENT_TRANSPORT_TERMINAL (got {other:?})"
                )));
            }
            EnumValue::Unknown(raw) => {
                return Err(DaemonError::invalid(format!(
                    "unknown agent transport value {raw}"
                )));
            }
        };
        let slug = request.slug.trim().to_owned();
        let env: BTreeMap<String, String> = request.env.into_iter().collect();
        let config_dir_env =
            (!request.config_dir_env.trim().is_empty()).then_some(request.config_dir_env);
        let config = CustomAgentConfig {
            slug: slug.clone(),
            display_name: request.display_name,
            transport,
            command: request.command,
            env,
            config_dir_env,
            from_config_file: false,
            tool_integration_mode: None,
            mcp_surface: None,
            skill_dir: None,
        };
        let catalog_actor = self.ctx.agent_catalog()?;
        call(
            &catalog_actor,
            |reply| AgentCatalogMsg::UpsertCustomAgent { config, reply },
            None,
        )
        .await?;

        let registry = self.ctx.capabilities()?;
        call_infallible(
            &registry,
            |reply| CapabilityRegistryMsg::SyncCatalog { reply },
            None,
        )
        .await?;
        let provider_id = format!("custom:{slug}");
        let mut caps = call(
            &registry,
            |reply| CapabilityRegistryMsg::Get {
                provider: None,
                provider_id: Some(provider_id.clone()),
                profile_id: None,
                reply,
            },
            None,
        )
        .await?;
        caps.pop().ok_or_else(|| {
            DaemonError::Internal(format!(
                "capability row missing after upserting `{provider_id}`"
            ))
        })
    }

    async fn remove_custom(&self, request: RemoveCustomAgentRequest) -> DaemonResult<Empty> {
        let catalog_actor = self.ctx.agent_catalog()?;
        call(
            &catalog_actor,
            |reply| AgentCatalogMsg::RemoveCustomAgent {
                slug: request.slug,
                reply,
            },
            None,
        )
        .await?;
        let registry = self.ctx.capabilities()?;
        call_infallible(
            &registry,
            |reply| CapabilityRegistryMsg::SyncCatalog { reply },
            None,
        )
        .await?;
        Ok(Empty::default())
    }

    async fn reload_config(&self) -> DaemonResult<ListAgentCapabilitiesResponse> {
        let catalog_actor = self.ctx.agent_catalog()?;
        call(
            &catalog_actor,
            |reply| AgentCatalogMsg::Reload { reply },
            None,
        )
        .await?;
        let registry = self.ctx.capabilities()?;
        call_infallible(
            &registry,
            |reply| CapabilityRegistryMsg::SyncCatalog { reply },
            None,
        )
        .await?;
        let agents = call(
            &registry,
            |reply| CapabilityRegistryMsg::List { reply },
            None,
        )
        .await?;
        Ok(ListAgentCapabilitiesResponse {
            agents,
            ..Default::default()
        })
    }
}

#[allow(
    refining_impl_trait,
    reason = "handlers return owned response messages, which implement Encodable"
)]
impl ClusterService for ClusterRpc {
    async fn bootstrap_ssh_peer(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::BootstrapSshPeerRequest>,
    ) -> ServiceResult<PeerNode> {
        self.handle_bootstrap_ssh_peer(&ctx, request).await
    }

    async fn create_mobile_pairing_invite(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::CreateMobilePairingInviteRequest>,
    ) -> ServiceResult<soramux_core::proto::MobilePairingInvite> {
        self.handle_create_mobile_pairing_invite(&ctx, request)
            .await
    }

    async fn list_paired_devices(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_core::proto::ListPairedDevicesResponse> {
        self.handle_list_paired_devices(&ctx, request).await
    }

    async fn revoke_paired_device(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::RevokePairedDeviceRequest>,
    ) -> ServiceResult<Empty> {
        self.handle_revoke_paired_device(&ctx, request).await
    }

    async fn get_vapid_public_key(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_core::proto::VapidPublicKeyResponse> {
        self.handle_get_vapid_public_key(&ctx, request).await
    }

    async fn register_push_subscription(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::RegisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        self.handle_register_push_subscription(&ctx, request).await
    }

    async fn unregister_push_subscription(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::UnregisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        self.handle_unregister_push_subscription(&ctx, request)
            .await
    }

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

    async fn get_profile_capabilities(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetProfileCapabilitiesRequest>,
    ) -> ServiceResult<ListAgentCapabilitiesResponse> {
        rpc(self.profile_capabilities(request.to_owned_message()).await)
    }

    async fn refresh_agent_capabilities(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, RefreshAgentCapabilitiesRequest>,
    ) -> ServiceResult<ListAgentCapabilitiesResponse> {
        rpc(self.refresh_capabilities(request.to_owned_message()).await)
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

    async fn sync_acp_registry(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListAcpRegistryResponse> {
        rpc(self.sync_registry().await)
    }

    async fn list_acp_registry(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ListAcpRegistryRequest>,
    ) -> ServiceResult<ListAcpRegistryResponse> {
        rpc(self.list_registry(request.to_owned_message()).await)
    }

    async fn install_agent_adapter(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, InstallAgentAdapterRequest>,
    ) -> ServiceResult<InstallAgentAdapterResponse> {
        let caller = Caller::of(&ctx);
        rpc(self
            .install_adapter(&caller, request.to_owned_message())
            .await)
    }

    async fn upsert_custom_agent(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, UpsertCustomAgentRequest>,
    ) -> ServiceResult<AgentCapability> {
        rpc(self.upsert_custom(request.to_owned_message()).await)
    }

    async fn remove_custom_agent(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, RemoveCustomAgentRequest>,
    ) -> ServiceResult<Empty> {
        rpc(self.remove_custom(request.to_owned_message()).await)
    }

    async fn reload_agent_config(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListAgentCapabilitiesResponse> {
        rpc(self.reload_config().await)
    }
}
