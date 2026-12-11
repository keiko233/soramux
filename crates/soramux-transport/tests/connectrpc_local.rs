//! Generated ConnectRPC clients must work unchanged over the local IPC connector.

#![cfg(unix)]

use connectrpc::client::ClientConfig;
use connectrpc::{
    ConnectRpcService, RequestContext, Response, Router, ServiceRequest, ServiceResult,
};
use http::Uri;
use soramux_proto::connect::soramux::v1::{
    ClusterService, ClusterServiceClient, ClusterServiceExt as _,
};
use soramux_proto::v1::{
    ClusterInfoResponse, Empty, ListPeersResponse, PeerNode, PingResponse, RegisterPeerRequest,
    RemovePeerRequest,
};
use soramux_transport::{
    LOCAL_HTTP_AUTHORITY, LocalConnector, LocalEndpoint, LocalListener, LocalProtocol,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const DAEMON_VERSION: &str = "soramuxd-test";

#[derive(Debug)]
struct TestClusterService;

#[allow(
    refining_impl_trait,
    clippy::unused_async_trait_impl,
    reason = "test handlers return owned messages and stay async for trait parity"
)]
impl ClusterService for TestClusterService {
    async fn bootstrap_ssh_peer(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::BootstrapSshPeerRequest>,
    ) -> ServiceResult<PeerNode> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn create_mobile_pairing_invite(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::CreateMobilePairingInviteRequest>,
    ) -> ServiceResult<soramux_proto::v1::MobilePairingInvite> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn list_paired_devices(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_proto::v1::ListPairedDevicesResponse> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn revoke_paired_device(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RevokePairedDeviceRequest>,
    ) -> ServiceResult<Empty> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn get_vapid_public_key(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_proto::v1::VapidPublicKeyResponse> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn register_push_subscription(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RegisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn unregister_push_subscription(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::UnregisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn get_cluster_info(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ClusterInfoResponse> {
        Ok(Response::new(ClusterInfoResponse {
            daemon_version: DAEMON_VERSION.to_owned(),
            latest_event_seq: 42,
            ..Default::default()
        }))
    }

    async fn list_agent_capabilities(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_proto::v1::ListAgentCapabilitiesResponse> {
        Ok(Response::new(
            soramux_proto::v1::ListAgentCapabilitiesResponse::default(),
        ))
    }

    async fn get_profile_capabilities(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::GetProfileCapabilitiesRequest>,
    ) -> ServiceResult<soramux_proto::v1::ListAgentCapabilitiesResponse> {
        Ok(Response::new(
            soramux_proto::v1::ListAgentCapabilitiesResponse::default(),
        ))
    }

    async fn refresh_agent_capabilities(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RefreshAgentCapabilitiesRequest>,
    ) -> ServiceResult<soramux_proto::v1::ListAgentCapabilitiesResponse> {
        Ok(Response::new(
            soramux_proto::v1::ListAgentCapabilitiesResponse::default(),
        ))
    }

    async fn list_peers(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListPeersResponse> {
        Ok(Response::new(ListPeersResponse::default()))
    }

    async fn register_peer(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, RegisterPeerRequest>,
    ) -> ServiceResult<PeerNode> {
        Ok(Response::new(PeerNode::default()))
    }

    async fn remove_peer(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, RemovePeerRequest>,
    ) -> ServiceResult<Empty> {
        Ok(Response::new(Empty::default()))
    }

    async fn ping(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::PingRequest>,
    ) -> ServiceResult<PingResponse> {
        Ok(Response::new(PingResponse {
            cluster_id: "local".to_owned(),
            server_unix_ms: 1_700_000_000_000,
            ..Default::default()
        }))
    }

    async fn sync_acp_registry(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_proto::v1::ListAcpRegistryResponse> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn list_acp_registry(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::ListAcpRegistryRequest>,
    ) -> ServiceResult<soramux_proto::v1::ListAcpRegistryResponse> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn install_agent_adapter(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::InstallAgentAdapterRequest>,
    ) -> ServiceResult<soramux_proto::v1::InstallAgentAdapterResponse> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn upsert_custom_agent(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::UpsertCustomAgentRequest>,
    ) -> ServiceResult<soramux_proto::v1::AgentCapability> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn remove_custom_agent(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RemoveCustomAgentRequest>,
    ) -> ServiceResult<Empty> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }

    async fn reload_agent_config(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_proto::v1::ListAgentCapabilitiesResponse> {
        Err(connectrpc::ConnectError::unimplemented(
            "not implemented in test",
        ))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generated_cluster_client_round_trips_over_h1_and_h2c() {
    let directory = TempDir::new().expect("temp dir");
    let endpoint = LocalEndpoint::Unix(directory.path().join("soramux.sock"));
    let listener = LocalListener::bind(endpoint.clone())
        .await
        .expect("bind listener");

    let router = std::sync::Arc::new(TestClusterService).register(Router::new());
    let connect_service = ConnectRpcService::new(router);
    let shutdown = CancellationToken::new();
    let server = tokio::spawn({
        let shutdown = shutdown.clone();
        async move { listener.serve(connect_service, shutdown).await }
    });

    let config = ClientConfig::new(Uri::from_static(LOCAL_HTTP_AUTHORITY));
    for protocol in [LocalProtocol::Http1, LocalProtocol::Http2] {
        let client = ClusterServiceClient::new(
            LocalConnector::with_protocol(endpoint.clone(), protocol),
            config.clone(),
        );
        let response = client
            .get_cluster_info(Empty::default())
            .await
            .unwrap_or_else(|error| panic!("{protocol:?} GetClusterInfo failed: {error}"))
            .into_owned();
        assert_eq!(response.daemon_version, DAEMON_VERSION);
        assert_eq!(response.latest_event_seq, 42);
    }

    shutdown.cancel();
    server.await.expect("server task").expect("serve result");
}
