//! The SDK must attach headers and map errors over the real local IPC transport.

#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test harness: panic immediately on a broken fixture"
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use connectrpc::{
    ConnectError, ConnectRpcService, RequestContext, Response, Router, ServiceRequest,
    ServiceResult,
};
use soramux_proto::connect::soramux::v1::{ClusterService, CoordinationService, SessionService};
use soramux_proto::v1::{
    AdapterInstallEvent, AdapterInstallState, AgentCapability, AgentMessage, AgentProvider,
    AgentTransport, AskHumanRequest, AskRequest, AskResolution, CreateSessionRequest,
    DelegateTaskRequest, DelegateTaskResponse, Empty, InstallAgentAdapterRequest,
    InstallAgentAdapterResponse, ListAcpRegistryRequest, ListAcpRegistryResponse,
    ListAgentCapabilitiesResponse, ListMessagesRequest, ListMessagesResponse,
    ListPendingAsksResponse, ReportTaskStatusRequest, ResolveAskRequest, SendMessageRequest,
    TaskReport, UpsertCustomAgentRequest,
};
use soramux_sdk::{
    ClusterId, LocalEndpoint, SdkError, SoramuxClient, SoramuxClientConfig,
    connect::soramux::v1::{
        ClusterServiceExt as _, CoordinationServiceExt as _, SessionServiceExt as _,
    },
};
use soramux_transport::LocalListener;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

/// One recorded inbound request's identity headers.
#[derive(Debug, Clone)]
struct RecordedHeaders {
    cluster: Option<String>,
    authorization: Option<String>,
}

/// Server state shared with the test.
#[derive(Debug, Default)]
struct TestState {
    requests: Mutex<Vec<RecordedHeaders>>,
    deny: AtomicBool,
    created_sessions: Mutex<Vec<CreateSessionRequest>>,
    delegated: Mutex<Vec<DelegateTaskRequest>>,
    installed: Mutex<Vec<InstallAgentAdapterRequest>>,
}

impl TestState {
    fn record(&self, context: &RequestContext) {
        let cluster = context
            .header("x-cluster-id")
            .map(|value| value.to_str().unwrap_or("<non-utf8>").to_owned());
        let authorization = context
            .header("authorization")
            .map(|value| value.to_str().unwrap_or("<non-utf8>").to_owned());
        self.requests.lock().unwrap().push(RecordedHeaders {
            cluster,
            authorization,
        });
    }

    fn recorded(&self) -> Vec<RecordedHeaders> {
        self.requests.lock().unwrap().clone()
    }
}

#[derive(Debug)]
struct TestCoordination {
    state: Arc<TestState>,
}

#[derive(Debug)]
struct TestCluster {
    state: Arc<TestState>,
}

#[allow(
    refining_impl_trait,
    clippy::unused_async_trait_impl,
    reason = "test handlers return owned messages and stay async for trait parity"
)]
impl ClusterService for TestCluster {
    async fn bootstrap_ssh_peer(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::BootstrapSshPeerRequest>,
    ) -> ServiceResult<soramux_proto::v1::PeerNode> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn create_mobile_pairing_invite(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::CreateMobilePairingInviteRequest>,
    ) -> ServiceResult<soramux_proto::v1::MobilePairingInvite> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn list_paired_devices(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_proto::v1::ListPairedDevicesResponse> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn revoke_paired_device(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RevokePairedDeviceRequest>,
    ) -> ServiceResult<Empty> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn get_vapid_public_key(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_proto::v1::VapidPublicKeyResponse> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn register_push_subscription(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RegisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn unregister_push_subscription(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::UnregisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn get_cluster_info(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_proto::v1::ClusterInfoResponse> {
        Ok(Response::new(
            soramux_proto::v1::ClusterInfoResponse::default(),
        ))
    }

    async fn list_agent_capabilities(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListAgentCapabilitiesResponse> {
        Ok(Response::new(ListAgentCapabilitiesResponse {
            agents: vec![AgentCapability {
                provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
                provider_id: "codex".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        }))
    }

    async fn get_profile_capabilities(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::GetProfileCapabilitiesRequest>,
    ) -> ServiceResult<ListAgentCapabilitiesResponse> {
        Ok(Response::new(ListAgentCapabilitiesResponse::default()))
    }

    async fn refresh_agent_capabilities(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RefreshAgentCapabilitiesRequest>,
    ) -> ServiceResult<ListAgentCapabilitiesResponse> {
        Ok(Response::new(ListAgentCapabilitiesResponse::default()))
    }

    async fn list_peers(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_proto::v1::ListPeersResponse> {
        Ok(Response::new(
            soramux_proto::v1::ListPeersResponse::default(),
        ))
    }

    async fn register_peer(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RegisterPeerRequest>,
    ) -> ServiceResult<soramux_proto::v1::PeerNode> {
        Ok(Response::new(soramux_proto::v1::PeerNode::default()))
    }

    async fn remove_peer(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RemovePeerRequest>,
    ) -> ServiceResult<Empty> {
        Ok(Response::new(Empty::default()))
    }

    fn ping(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::PingRequest>,
    ) -> impl Future<Output = ServiceResult<soramux_proto::v1::PingResponse>> + Send {
        std::future::ready(Ok(
            Response::new(soramux_proto::v1::PingResponse::default()),
        ))
    }

    async fn sync_acp_registry(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListAcpRegistryResponse> {
        Ok(Response::new(ListAcpRegistryResponse {
            synced_unix_ms: 42,
            ..Default::default()
        }))
    }

    async fn list_acp_registry(
        &self,
        _context: RequestContext,
        request: ServiceRequest<'_, ListAcpRegistryRequest>,
    ) -> ServiceResult<ListAcpRegistryResponse> {
        Ok(Response::new(ListAcpRegistryResponse {
            entries: vec![soramux_proto::v1::AcpRegistryEntry {
                id: request.query.to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        }))
    }

    async fn install_agent_adapter(
        &self,
        _context: RequestContext,
        request: ServiceRequest<'_, InstallAgentAdapterRequest>,
    ) -> ServiceResult<InstallAgentAdapterResponse> {
        let request = request.to_owned_message();
        self.state.installed.lock().unwrap().push(request.clone());
        Ok(Response::new(InstallAgentAdapterResponse {
            job: buffa::MessageField::some(AdapterInstallEvent {
                job_id: "job-1".to_owned(),
                agent_id: request.agent_id,
                state: AdapterInstallState::ADAPTER_INSTALL_STATE_QUEUED.into(),
                ..Default::default()
            }),
            ..Default::default()
        }))
    }

    async fn upsert_custom_agent(
        &self,
        _context: RequestContext,
        request: ServiceRequest<'_, UpsertCustomAgentRequest>,
    ) -> ServiceResult<AgentCapability> {
        Ok(Response::new(AgentCapability {
            provider_id: format!("custom:{}", request.slug),
            ..Default::default()
        }))
    }

    async fn remove_custom_agent(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RemoveCustomAgentRequest>,
    ) -> ServiceResult<Empty> {
        Ok(Response::new(Empty::default()))
    }

    async fn reload_agent_config(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListAgentCapabilitiesResponse> {
        Ok(Response::new(ListAgentCapabilitiesResponse {
            agents: vec![AgentCapability {
                provider_id: "claude_code".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        }))
    }
}

#[allow(
    refining_impl_trait,
    clippy::unused_async_trait_impl,
    reason = "test handlers return owned messages and stay async for trait parity"
)]
impl CoordinationService for TestCoordination {
    async fn upsert_task_spec(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::UpsertTaskSpecRequest>,
    ) -> ServiceResult<soramux_proto::v1::TaskSpec> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn get_task_spec(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::GetTaskSpecRequest>,
    ) -> ServiceResult<soramux_proto::v1::TaskSpec> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn list_task_specs(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::ListTaskSpecsRequest>,
    ) -> ServiceResult<soramux_proto::v1::ListTaskSpecsResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn execute_task_spec(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::ExecuteTaskSpecRequest>,
    ) -> ServiceResult<soramux_proto::v1::TaskSpec> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn start_race(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::StartRaceRequest>,
    ) -> ServiceResult<soramux_proto::v1::RaceGroup> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn get_race_group(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::GetRaceGroupRequest>,
    ) -> ServiceResult<soramux_proto::v1::RaceGroup> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn list_race_groups(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::ListRaceGroupsRequest>,
    ) -> ServiceResult<soramux_proto::v1::ListRaceGroupsResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn select_race_winner(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::SelectRaceWinnerRequest>,
    ) -> ServiceResult<soramux_proto::v1::RaceGroup> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn ask_human(
        &self,
        context: RequestContext,
        request: ServiceRequest<'_, AskHumanRequest>,
    ) -> ServiceResult<AskRequest> {
        self.state.record(&context);
        if self.state.deny.load(Ordering::SeqCst) {
            return Err(ConnectError::permission_denied(
                "agent token cannot ask here",
            ));
        }
        let request = request.to_owned_message();
        Ok(Response::new(AskRequest {
            ask_id: "ask-1".to_owned(),
            cluster_id: "local".to_owned(),
            session_id: request.session_id,
            question: request.question,
            suggested_options: request.suggested_options,
            ..Default::default()
        }))
    }

    async fn resolve_ask(
        &self,
        _context: RequestContext,
        request: ServiceRequest<'_, ResolveAskRequest>,
    ) -> ServiceResult<AskResolution> {
        Ok(Response::new(AskResolution {
            ask_id: request.ask_id.to_owned(),
            answer: request.answer.to_owned(),
            ..Default::default()
        }))
    }

    async fn list_pending_asks(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListPendingAsksResponse> {
        Ok(Response::new(ListPendingAsksResponse::default()))
    }

    async fn send_message(
        &self,
        context: RequestContext,
        request: ServiceRequest<'_, SendMessageRequest>,
    ) -> ServiceResult<AgentMessage> {
        self.state.record(&context);
        let request = request.to_owned_message();
        Ok(Response::new(AgentMessage {
            message_id: "message-1".to_owned(),
            from_cluster_id: "local".to_owned(),
            from_session_id: request.from_session_id,
            to_cluster_id: request.to_cluster_id,
            to_session_id: request.to_session_id,
            body: request.body,
            artifact_paths: request.artifact_paths,
            ..Default::default()
        }))
    }

    async fn list_messages(
        &self,
        _context: RequestContext,
        request: ServiceRequest<'_, ListMessagesRequest>,
    ) -> ServiceResult<ListMessagesResponse> {
        Ok(Response::new(ListMessagesResponse {
            messages: vec![AgentMessage {
                message_id: "message-1".to_owned(),
                to_session_id: request.session_id.to_owned(),
                body: "hello".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        }))
    }

    async fn delegate_task(
        &self,
        _context: RequestContext,
        request: ServiceRequest<'_, DelegateTaskRequest>,
    ) -> ServiceResult<DelegateTaskResponse> {
        self.state
            .delegated
            .lock()
            .unwrap()
            .push(request.to_owned_message());
        Ok(Response::new(DelegateTaskResponse {
            child_session_id: "child-1".to_owned(),
            ..Default::default()
        }))
    }

    async fn report_task_status(
        &self,
        _context: RequestContext,
        request: ServiceRequest<'_, ReportTaskStatusRequest>,
    ) -> ServiceResult<TaskReport> {
        Ok(Response::new(TaskReport {
            report_id: "report-1".to_owned(),
            state: request.state.to_owned(),
            summary: request.summary.to_owned(),
            ..Default::default()
        }))
    }

    async fn get_orchestrator_capabilities(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::GetOrchestratorCapabilitiesRequest>,
    ) -> ServiceResult<soramux_proto::v1::GetOrchestratorCapabilitiesResponse> {
        Err(ConnectError::unimplemented(
            "get_orchestrator_capabilities: not mocked",
        ))
    }

    async fn get_task_status(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::GetTaskStatusRequest>,
    ) -> ServiceResult<soramux_proto::v1::DelegatedTask> {
        Err(ConnectError::unimplemented("get_task_status: not mocked"))
    }

    async fn cancel_task(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::CancelTaskRequest>,
    ) -> ServiceResult<soramux_proto::v1::DelegatedTask> {
        Err(ConnectError::unimplemented("cancel_task: not mocked"))
    }

    async fn list_subagents(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::ListSubagentsRequest>,
    ) -> ServiceResult<soramux_proto::v1::ListSubagentsResponse> {
        Err(ConnectError::unimplemented("list_subagents: not mocked"))
    }

    async fn launch_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::LaunchSessionRequest>,
    ) -> ServiceResult<soramux_proto::v1::ManagedSessionSummary> {
        Err(ConnectError::unimplemented("launch_session: not mocked"))
    }

    async fn list_managed_sessions(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::ListManagedSessionsRequest>,
    ) -> ServiceResult<soramux_proto::v1::ListManagedSessionsResponse> {
        Err(ConnectError::unimplemented(
            "list_managed_sessions: not mocked",
        ))
    }

    async fn read_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::ReadSessionRequest>,
    ) -> ServiceResult<soramux_proto::v1::ReadSessionResponse> {
        Err(ConnectError::unimplemented("read_session: not mocked"))
    }

    async fn send_to_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::SendToSessionRequest>,
    ) -> ServiceResult<soramux_proto::v1::ManagedSessionSummary> {
        Err(ConnectError::unimplemented("send_to_session: not mocked"))
    }

    async fn cancel_managed_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::CancelManagedSessionRequest>,
    ) -> ServiceResult<soramux_proto::v1::ManagedSessionSummary> {
        Err(ConnectError::unimplemented(
            "cancel_managed_session: not mocked",
        ))
    }
}

#[derive(Debug)]
struct TestSessions {
    state: Arc<TestState>,
}

#[allow(
    refining_impl_trait,
    clippy::unused_async_trait_impl,
    reason = "test handlers return owned messages and stay async for trait parity"
)]
impl SessionService for TestSessions {
    async fn list_checkpoints(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::ListCheckpointsRequest>,
    ) -> ServiceResult<soramux_proto::v1::ListCheckpointsResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn rewind_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RewindSessionRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn enqueue_prompt(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::EnqueuePromptRequest>,
    ) -> ServiceResult<soramux_proto::v1::PromptQueueState> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn update_queued_prompt(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::UpdateQueuedPromptRequest>,
    ) -> ServiceResult<soramux_proto::v1::PromptQueueState> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn delete_queued_prompt(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::DeleteQueuedPromptRequest>,
    ) -> ServiceResult<soramux_proto::v1::PromptQueueState> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn get_prompt_queue(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::GetPromptQueueRequest>,
    ) -> ServiceResult<soramux_proto::v1::PromptQueueState> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn set_session_goal(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::SetSessionGoalRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn fork_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::ForkSessionRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn generate_session_text(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::GenerateSessionTextRequest>,
    ) -> ServiceResult<soramux_proto::v1::GenerateSessionTextResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn handoff_to_worktree(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::HandoffToWorktreeRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn rename_session(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::RenameSessionRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        Ok(Response::new(soramux_proto::v1::Session::default()))
    }

    async fn archive_session(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::ArchiveSessionRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        Ok(Response::new(soramux_proto::v1::Session::default()))
    }

    async fn delete_session(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::DeleteSessionRequest>,
    ) -> ServiceResult<Empty> {
        Ok(Response::new(Empty::default()))
    }

    async fn create_session(
        &self,
        _context: RequestContext,
        request: ServiceRequest<'_, CreateSessionRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        let request = request.to_owned_message();
        self.state
            .created_sessions
            .lock()
            .unwrap()
            .push(request.clone());
        Ok(Response::new(soramux_proto::v1::Session {
            session_id: "session-created".to_owned(),
            provider_id: request.provider_id,
            transport: request.transport,
            ..Default::default()
        }))
    }

    async fn list_sessions(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::ListSessionsRequest>,
    ) -> ServiceResult<soramux_proto::v1::ListSessionsResponse> {
        Ok(Response::new(
            soramux_proto::v1::ListSessionsResponse::default(),
        ))
    }

    async fn get_session(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::GetSessionRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        Ok(Response::new(soramux_proto::v1::Session::default()))
    }

    async fn stop_session(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::StopSessionRequest>,
    ) -> ServiceResult<Empty> {
        Ok(Response::new(Empty::default()))
    }

    async fn send_prompt(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::SendPromptRequest>,
    ) -> ServiceResult<Empty> {
        Ok(Response::new(Empty::default()))
    }

    async fn switch_session_account(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::SwitchSessionAccountRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        Ok(Response::new(soramux_proto::v1::Session::default()))
    }

    async fn cancel_prompt(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::CancelPromptRequest>,
    ) -> ServiceResult<Empty> {
        Ok(Response::new(Empty::default()))
    }

    async fn set_session_mode(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::SetSessionModeRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        Ok(Response::new(soramux_proto::v1::Session::default()))
    }

    async fn set_session_model(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::SetSessionModelRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        Ok(Response::new(soramux_proto::v1::Session::default()))
    }

    async fn get_transcript(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::GetTranscriptRequest>,
    ) -> ServiceResult<soramux_proto::v1::GetTranscriptResponse> {
        Ok(Response::new(
            soramux_proto::v1::GetTranscriptResponse::default(),
        ))
    }

    async fn upload_attachment(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::UploadAttachmentRequest>,
    ) -> ServiceResult<soramux_proto::v1::Attachment> {
        Ok(Response::new(soramux_proto::v1::Attachment::default()))
    }

    async fn get_attachment(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::GetAttachmentRequest>,
    ) -> ServiceResult<soramux_proto::v1::GetAttachmentResponse> {
        Ok(Response::new(
            soramux_proto::v1::GetAttachmentResponse::default(),
        ))
    }

    async fn watch_events(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::WatchEventsRequest>,
    ) -> ServiceResult<connectrpc::ServiceStream<soramux_proto::v1::DaemonEvent>> {
        Err(ConnectError::unavailable(
            "event stream is not used by this test",
        ))
    }

    async fn set_session_runtime_mode(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_proto::v1::SetSessionRuntimeModeRequest>,
    ) -> ServiceResult<soramux_proto::v1::Session> {
        Err(ConnectError::unimplemented(
            "set_session_runtime_mode: not mocked",
        ))
    }
}

/// Starts an in-process ConnectRPC server on a temporary Unix socket.
struct TestServer {
    _directory: TempDir,
    endpoint: LocalEndpoint,
    state: Arc<TestState>,
    shutdown: CancellationToken,
    handle: tokio::task::JoinHandle<Result<(), soramux_transport::TransportError>>,
}

impl TestServer {
    async fn start(deny: bool) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let endpoint = LocalEndpoint::Unix(directory.path().join("soramux.sock"));
        let state = Arc::new(TestState::default());
        state.deny.store(deny, Ordering::SeqCst);
        let service = Arc::new(TestCoordination {
            state: Arc::clone(&state),
        });
        let cluster = Arc::new(TestCluster {
            state: Arc::clone(&state),
        });
        let sessions = Arc::new(TestSessions {
            state: Arc::clone(&state),
        });
        let router = service
            .register(Router::new())
            .merge(cluster.register(Router::new()))
            .merge(sessions.register(Router::new()));
        let listener = LocalListener::bind(endpoint.clone())
            .await
            .expect("bind listener");
        let shutdown = CancellationToken::new();
        let handle = tokio::spawn({
            let shutdown = shutdown.clone();
            async move {
                listener
                    .serve(ConnectRpcService::new(router), shutdown)
                    .await
            }
        });
        Self {
            _directory: directory,
            endpoint,
            state,
            shutdown,
            handle,
        }
    }

    fn endpoint(&self) -> LocalEndpoint {
        self.endpoint.clone()
    }

    fn recorded(&self) -> Vec<RecordedHeaders> {
        self.state.recorded()
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.handle
            .await
            .expect("server task")
            .expect("serve result");
    }
}

fn client_for(server: &TestServer, cluster: &str, token: Option<&str>) -> SoramuxClient {
    let mut config = SoramuxClientConfig::new(server.endpoint())
        .with_cluster_id(ClusterId::parse(cluster).expect("cluster id"));
    if let Some(token) = token {
        config = config.with_session_token(token);
    }
    SoramuxClient::new(config).expect("client")
}

fn assert_send_sync_clone<T: Send + Sync + Clone>() {}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attaches_headers_round_trips_and_maps_errors() {
    let server = TestServer::start(false).await;
    let client = client_for(&server, "edge-a", Some("secret-token"));
    assert_send_sync_clone::<SoramuxClient>();
    assert_eq!(client.cluster_id().as_str(), "edge-a");
    assert!(!format!("{client:?}").contains("secret-token"));

    let ask = client
        .ask_human(AskHumanRequest {
            session_id: "session-1".to_owned(),
            question: "ship it?".to_owned(),
            suggested_options: vec!["yes".to_owned()],
            ..Default::default()
        })
        .await
        .expect("ask human");
    assert_eq!(ask.ask_id, "ask-1");
    assert_eq!(ask.question, "ship it?");

    let recorded = server.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].cluster.as_deref(), Some("edge-a"));
    assert_eq!(
        recorded[0].authorization.as_deref(),
        Some("Bearer secret-token")
    );

    let message = client
        .send_message(SendMessageRequest {
            from_session_id: "session-1".to_owned(),
            to_session_id: "session-2".to_owned(),
            body: "hello".to_owned(),
            ..Default::default()
        })
        .await
        .expect("send message");
    assert_eq!(message.message_id, "message-1");
    assert_eq!(message.body, "hello");

    let listed = client
        .list_messages(ListMessagesRequest {
            session_id: "session-1".to_owned(),
            limit: 10,
            ..Default::default()
        })
        .await
        .expect("list messages");
    assert_eq!(listed.messages.len(), 1);

    let no_token = client_for(&server, "local", None);
    no_token
        .ask_human(AskHumanRequest {
            session_id: "session-1".to_owned(),
            question: "second?".to_owned(),
            ..Default::default()
        })
        .await
        .expect("ask without token");
    let recorded = server.recorded();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[2].cluster.as_deref(), Some("local"));
    assert!(recorded[2].authorization.is_none());

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn maps_permission_denied_without_inspecting_strings() {
    let server = TestServer::start(true).await;
    let client = client_for(&server, "local", Some("scoped"));
    let error = client
        .ask_human(AskHumanRequest {
            session_id: "session-1".to_owned(),
            question: "no?".to_owned(),
            ..Default::default()
        })
        .await
        .expect_err("permission denied");
    assert!(matches!(error, SdkError::PermissionDenied(_)));
    assert_eq!(
        error.to_string(),
        "not allowed for this session: agent token cannot ask here"
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_unreachable_daemon_as_typed_error() {
    let directory = TempDir::new().expect("temp dir");
    let endpoint = LocalEndpoint::Unix(directory.path().join("missing.sock"));
    let client = SoramuxClient::new(SoramuxClientConfig::new(endpoint)).expect("client");
    let error = client
        .ask_human(AskHumanRequest {
            session_id: "session-1".to_owned(),
            question: "anyone?".to_owned(),
            ..Default::default()
        })
        .await
        .expect_err("unreachable");
    assert!(matches!(error, SdkError::Unreachable(_)), "{error:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cluster_clone_reuses_local_endpoint_and_replaces_routing_header() {
    let server = TestServer::start(false).await;
    let original = client_for(&server, "first", Some("cluster-token"));
    let switched = original
        .for_cluster(ClusterId::parse("second").expect("cluster id"))
        .expect("cluster client");
    assert_eq!(switched.endpoint(), original.endpoint());
    assert_eq!(switched.cluster_id().as_str(), "second");
    assert_eq!(switched.config().session_token(), Some("cluster-token"));
    switched
        .ask_human(AskHumanRequest {
            session_id: "session-1".to_owned(),
            question: "cluster?".to_owned(),
            ..Default::default()
        })
        .await
        .expect("ask through switched client");
    let request = server.recorded().pop().expect("recorded request");
    assert_eq!(request.cluster.as_deref(), Some("second"));
    assert_eq!(
        request.authorization.as_deref(),
        Some("Bearer cluster-token")
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admin_agent_rpcs_are_typed_and_round_trip() {
    let server = TestServer::start(false).await;
    let client = client_for(&server, "local", None);

    let capabilities = client.reload_agent_config().await.expect("reload config");
    assert_eq!(capabilities.agents.len(), 1);
    assert_eq!(capabilities.agents[0].provider_id, "claude_code");

    let custom = client
        .upsert_custom_agent(UpsertCustomAgentRequest {
            slug: "reviewer".to_owned(),
            display_name: "Reviewer".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
            command: vec!["reviewer-acp".to_owned()],
            ..Default::default()
        })
        .await
        .expect("upsert custom");
    assert_eq!(custom.provider_id, "custom:reviewer");
    client
        .remove_custom_agent("reviewer")
        .await
        .expect("remove custom");

    let synced = client.sync_acp_registry().await.expect("sync registry");
    assert_eq!(synced.synced_unix_ms, 42);
    let listed = client
        .list_acp_registry(ListAcpRegistryRequest {
            query: "goose".to_owned(),
            ..Default::default()
        })
        .await
        .expect("list registry");
    assert_eq!(listed.entries[0].id, "goose");

    let started = client
        .install_agent_adapter(InstallAgentAdapterRequest {
            agent_id: "codex".to_owned(),
            ..Default::default()
        })
        .await
        .expect("install");
    assert_eq!(
        started.job.as_option().map(|job| job.job_id.as_str()),
        Some("job-1")
    );
    assert_eq!(server.state.installed.lock().unwrap()[0].agent_id, "codex");
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_id_helpers_fill_create_and_delegate_requests() {
    let server = TestServer::start(false).await;
    let client = client_for(&server, "local", None);

    let created = client
        .create_session_with_provider(
            CreateSessionRequest {
                title: "shell".to_owned(),
                project_id: "project-1".to_owned(),
                ..Default::default()
            },
            "terminal",
            AgentTransport::AGENT_TRANSPORT_TERMINAL,
        )
        .await
        .expect("create session");
    assert_eq!(created.provider_id, "terminal");
    assert_eq!(created.transport, AgentTransport::AGENT_TRANSPORT_TERMINAL);

    let delegated = client
        .delegate_task_with_provider(
            DelegateTaskRequest {
                parent_session_id: "parent".to_owned(),
                prompt: "review".to_owned(),
                ..Default::default()
            },
            "registry:goose",
        )
        .await
        .expect("delegate");
    assert_eq!(delegated.child_session_id, "child-1");

    let recorded_create = server.state.created_sessions.lock().unwrap()[0].clone();
    assert_eq!(recorded_create.provider_id, "terminal");
    let recorded_delegate = server.state.delegated.lock().unwrap()[0].clone();
    assert_eq!(recorded_delegate.provider_id, "registry:goose");
    server.stop().await;
}
