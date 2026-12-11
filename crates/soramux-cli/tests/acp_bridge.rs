//! End-to-end test for the northbound `soramux acp` agent bridge.
//!
//! A mock ConnectRPC daemon runs on a temporary local UDS socket. The official
//! `agent-client-protocol` SDK drives `soramux_cli::acp::serve_streams` over an
//! in-memory duplex pipe, exercising `initialize` → `session/new` →
//! `session/prompt` (streamed update, permission ask, turn end) →
//! `session/cancel` → `session/set_mode` → `session/load` transcript replay.

#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::items_after_statements,
    clippy::unused_async_trait_impl,
    refining_impl_trait,
    reason = "integration-test harness: panic immediately on a broken fixture"
)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_client_protocol::v1::schema::{
    CancelNotification, ContentBlock, InitializeRequest, LoadSessionRequest, NewSessionRequest,
    PromptRequest, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    ResourceLink, SelectedPermissionOutcome, SessionId, SessionModeId, SetSessionModeRequest,
    StopReason, TextContent,
};
use agent_client_protocol::{
    ByteStreams, Client, Error as AcpError, ErrorCode, JsonRpcNotification,
};
use connectrpc::{
    ConnectError, ConnectRpcService, RequestContext, Response, Router, ServiceRequest,
    ServiceResult, ServiceStream,
};
use futures::stream;
use soramux_cli::acp::serve_streams;
use soramux_sdk::connect::soramux::v1::{
    ClusterService, ClusterServiceExt, CoordinationService, CoordinationServiceExt, SessionService,
    SessionServiceExt, WorkspaceService, WorkspaceServiceExt,
};
use soramux_sdk::v1::__buffa::oneof::daemon_event::Payload;
use soramux_sdk::v1::{
    AcpUpdate, AgentMessage, AgentProvider, AgentTransport, AnalyzeWorktreesRequest,
    AnalyzeWorktreesResponse, AskHumanRequest, AskKind, AskOption, AskRequest, AskResolution,
    BrowseHostDirectoryRequest, BrowseHostDirectoryResponse, CancelPromptRequest,
    ClusterInfoResponse, CreateSessionRequest, DaemonEvent, DelegateTaskRequest,
    DelegateTaskResponse, DetectedAgent, Empty, GetGitDiffRequest, GetGitDiffResponse,
    GetGitStatusRequest, GetGitStatusResponse, GetPrStatusRequest, GetPrStatusResponse,
    GetSessionRequest, GetTranscriptRequest, GetTranscriptResponse, ListDirectoryRequest,
    ListDirectoryResponse, ListMessagesRequest, ListMessagesResponse, ListPeersResponse,
    ListPendingAsksResponse, ListProjectsResponse, ListSessionsRequest, ListSessionsResponse,
    LockWorktreeRequest, PeerNode, PermissionOptionKind, PingRequest, PingResponse, Project,
    PromptStopReason, PromptTurnEnded, PruneWorktreesRequest, PruneWorktreesResponse,
    ReadFileRequest, ReadFileResponse, RegisterPeerRequest, RegisterProjectRequest,
    RemovePeerRequest, ReportTaskStatusRequest, ResolveAskRequest, RuntimeKind, SendMessageRequest,
    SendPromptRequest, Session, SessionStatus, StopSessionRequest, SwitchSessionAccountRequest,
    TaskReport, UnlockWorktreeRequest, WatchEventsRequest, WorktreeInfo,
};
use soramux_sdk::{ClusterId, LocalEndpoint, SoramuxClient, SoramuxClientConfig};
use soramux_sdk::{LocalListener, TransportError};
use tempfile::TempDir;
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};
use tokio_util::sync::CancellationToken;

const SESSION_ID: &str = "smx-session-1";
const PROJECT_ID: &str = "proj-1";
const ASK_ID: &str = "ask-1";
const ALLOW_ONCE: &str = "allow-once";
const REJECT_ONCE: &str = "reject-once";
const TRANSCRIPT_CHUNKS: usize = 3;
const TRANSCRIPT_PAGE_SIZE: usize = 2;

/// Raw `session/update` notification: `update` stays JSON so the test observes the
/// bridge's verbatim relay (ADR 0006).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, JsonRpcNotification)]
#[notification(method = "session/update")]
struct RawSessionUpdate {
    #[serde(rename = "sessionId")]
    session_id: String,
    update: serde_json::Value,
}

type Updates = Arc<Mutex<Vec<RawSessionUpdate>>>;
type Offered = Arc<Mutex<Vec<Vec<String>>>>;

/// Everything the mock daemon observed, asserted after the ACP turn completes.
#[derive(Debug, Default)]
struct Recorded {
    created: Mutex<Vec<CreateSessionRequest>>,
    prompts: Mutex<Vec<SendPromptRequest>>,
    resolved: Mutex<Vec<ResolveAskRequest>>,
    cancels: Mutex<Vec<CancelPromptRequest>>,
    modes: Mutex<Vec<soramux_sdk::v1::SetSessionModeRequest>>,
    transcript_pages: Mutex<Vec<GetTranscriptRequest>>,
    registered_projects: Mutex<Vec<RegisterProjectRequest>>,
    watches: Mutex<Vec<WatchEventsRequest>>,
    cluster_info_calls: Mutex<u32>,
}

#[derive(Debug)]
struct MockState {
    cwd: String,
    project_root: String,
    recorded: Recorded,
}

impl MockState {
    fn session(&self) -> Session {
        Session {
            session_id: SESSION_ID.to_owned(),
            cluster_id: "local".to_owned(),
            title: "mock session".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
            runtime_kind: RuntimeKind::RUNTIME_KIND_HOST.into(),
            project_id: PROJECT_ID.to_owned(),
            working_dir: self.project_root.clone(),
            status: SessionStatus::SESSION_STATUS_RUNNING.into(),
            transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
            acp_session_id: "agent-acp-session".to_owned(),
            current_mode_id: "default".to_owned(),
            acp_init_json: serde_json::json!({
                "protocolVersion": 1,
                "modes": {
                    "currentModeId": "default",
                    "availableModes": [
                        { "id": "default", "name": "Default" },
                        { "id": "plan", "name": "Plan" }
                    ]
                }
            })
            .to_string(),
            ..Default::default()
        }
    }
}

#[derive(Debug)]
struct MockDaemon {
    state: Arc<MockState>,
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "trait methods return ServiceResult, so keeping a helper that matches is clearer"
)]
fn accepted<T>(value: T) -> ServiceResult<T> {
    Ok(Response::new(value))
}

fn prompt_events() -> Vec<DaemonEvent> {
    let update = AcpUpdate {
        session_id: SESSION_ID.to_owned(),
        index: 0,
        kind: "agent_message_chunk".to_owned(),
        update_json: serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "hello from the agent" }
        })
        .to_string(),
        acp_protocol_version: 1,
        ..Default::default()
    };
    let ask = AskRequest {
        ask_id: ASK_ID.to_owned(),
        cluster_id: "local".to_owned(),
        session_id: SESSION_ID.to_owned(),
        question: "run this command?".to_owned(),
        kind: AskKind::ASK_KIND_PERMISSION.into(),
        options: vec![
            AskOption {
                option_id: ALLOW_ONCE.to_owned(),
                label: "Allow once".to_owned(),
                permission_kind: PermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ONCE.into(),
                ..Default::default()
            },
            AskOption {
                option_id: REJECT_ONCE.to_owned(),
                label: "Reject".to_owned(),
                permission_kind: PermissionOptionKind::PERMISSION_OPTION_KIND_REJECT_ONCE.into(),
                ..Default::default()
            },
        ],
        acp_tool_call_json: serde_json::json!({
            "toolCallId": "tool-1",
            "title": "Run `cargo test`"
        })
        .to_string(),
        ..Default::default()
    };
    let ended = PromptTurnEnded {
        session_id: SESSION_ID.to_owned(),
        stop_reason: PromptStopReason::PROMPT_STOP_REASON_END_TURN.into(),
        ..Default::default()
    };
    vec![
        DaemonEvent {
            seq: 1,
            payload: Some(Payload::AcpUpdate(Box::new(update))),
            ..Default::default()
        },
        DaemonEvent {
            seq: 2,
            payload: Some(Payload::AskCreated(Box::new(ask))),
            ..Default::default()
        },
        DaemonEvent {
            seq: 3,
            payload: Some(Payload::TurnEnded(Box::new(ended))),
            ..Default::default()
        },
    ]
}

fn transcript_updates() -> Vec<AcpUpdate> {
    (0..TRANSCRIPT_CHUNKS)
        .map(|index| AcpUpdate {
            session_id: SESSION_ID.to_owned(),
            index: index as u64,
            kind: "agent_message_chunk".to_owned(),
            update_json: serde_json::json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {
                    "type": "text",
                    "text": format!("replayed chunk {index}")
                }
            })
            .to_string(),
            acp_protocol_version: 1,
            ..Default::default()
        })
        .collect()
}

impl ClusterService for MockDaemon {
    async fn bootstrap_ssh_peer(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::BootstrapSshPeerRequest>,
    ) -> ServiceResult<PeerNode> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn create_mobile_pairing_invite(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::CreateMobilePairingInviteRequest>,
    ) -> ServiceResult<soramux_sdk::v1::MobilePairingInvite> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn list_paired_devices(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_sdk::v1::ListPairedDevicesResponse> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn revoke_paired_device(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::RevokePairedDeviceRequest>,
    ) -> ServiceResult<Empty> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn get_vapid_public_key(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_sdk::v1::VapidPublicKeyResponse> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn register_push_subscription(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::RegisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn unregister_push_subscription(
        &self,
        _context: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::UnregisterPushSubscriptionRequest>,
    ) -> ServiceResult<Empty> {
        Err(ConnectError::unimplemented("not implemented in test"))
    }

    async fn get_cluster_info(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ClusterInfoResponse> {
        *self.state.recorded.cluster_info_calls.lock().unwrap() += 1;
        accepted(ClusterInfoResponse {
            daemon_version: "0.1.0".to_owned(),
            detected_agents: vec![DetectedAgent {
                provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
                acp_available: true,
                pty_available: true,
                ..Default::default()
            }],
            ..Default::default()
        })
    }

    async fn list_agent_capabilities(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_sdk::v1::ListAgentCapabilitiesResponse> {
        accepted(soramux_sdk::v1::ListAgentCapabilitiesResponse {
            agents: vec![soramux_sdk::v1::AgentCapability {
                provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
                provider_id: "codex".to_owned(),
                acp_available: true,
                ..Default::default()
            }],
            ..Default::default()
        })
    }

    async fn get_profile_capabilities(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::GetProfileCapabilitiesRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ListAgentCapabilitiesResponse> {
        accepted(soramux_sdk::v1::ListAgentCapabilitiesResponse::default())
    }

    async fn refresh_agent_capabilities(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::RefreshAgentCapabilitiesRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ListAgentCapabilitiesResponse> {
        accepted(soramux_sdk::v1::ListAgentCapabilitiesResponse::default())
    }

    async fn list_peers(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListPeersResponse> {
        accepted(ListPeersResponse::default())
    }

    async fn register_peer(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, RegisterPeerRequest>,
    ) -> ServiceResult<PeerNode> {
        accepted(PeerNode::default())
    }

    async fn remove_peer(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, RemovePeerRequest>,
    ) -> ServiceResult<Empty> {
        accepted(Empty::default())
    }

    async fn ping(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, PingRequest>,
    ) -> ServiceResult<PingResponse> {
        accepted(PingResponse::default())
    }

    async fn sync_acp_registry(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_sdk::v1::ListAcpRegistryResponse> {
        Err(ConnectError::unimplemented("not implemented in mock"))
    }

    async fn list_acp_registry(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ListAcpRegistryRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ListAcpRegistryResponse> {
        Err(ConnectError::unimplemented("not implemented in mock"))
    }

    async fn install_agent_adapter(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::InstallAgentAdapterRequest>,
    ) -> ServiceResult<soramux_sdk::v1::InstallAgentAdapterResponse> {
        Err(ConnectError::unimplemented("not implemented in mock"))
    }

    async fn upsert_custom_agent(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::UpsertCustomAgentRequest>,
    ) -> ServiceResult<soramux_sdk::v1::AgentCapability> {
        Err(ConnectError::unimplemented("not implemented in mock"))
    }

    async fn remove_custom_agent(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::RemoveCustomAgentRequest>,
    ) -> ServiceResult<Empty> {
        Err(ConnectError::unimplemented("not implemented in mock"))
    }

    async fn reload_agent_config(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<soramux_sdk::v1::ListAgentCapabilitiesResponse> {
        Err(ConnectError::unimplemented("not implemented in mock"))
    }
}

impl WorkspaceService for MockDaemon {
    async fn write_file(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::WriteFileRequest>,
    ) -> ServiceResult<soramux_sdk::v1::WriteFileResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn set_file_viewed(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::SetFileViewedRequest>,
    ) -> ServiceResult<soramux_sdk::v1::SetFileViewedResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn list_viewed_files(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ListViewedFilesRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ListViewedFilesResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn stage_git_changes(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::StageGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn unstage_git_changes(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::UnstageGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn discard_git_changes(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::DiscardGitChangesRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn git_commit(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::GitCommitRequest>,
    ) -> ServiceResult<soramux_sdk::v1::GitCommitResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn git_push(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::GitPushRequest>,
    ) -> ServiceResult<soramux_sdk::v1::GitPushResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn create_pull_request(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::CreatePullRequestRequest>,
    ) -> ServiceResult<GetPrStatusResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn list_preview_endpoints(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ListPreviewEndpointsRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ListPreviewEndpointsResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn open_preview_tunnel(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::OpenPreviewTunnelRequest>,
    ) -> ServiceResult<soramux_sdk::v1::PreviewEndpoint> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn close_preview_tunnel(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ClosePreviewTunnelRequest>,
    ) -> ServiceResult<Empty> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn add_project_repository(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::AddProjectRepositoryRequest>,
    ) -> ServiceResult<Project> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn remove_project_repository(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::RemoveProjectRepositoryRequest>,
    ) -> ServiceResult<Project> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn approve_project_config(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ApproveProjectConfigRequest>,
    ) -> ServiceResult<Project> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn run_project_action(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::RunProjectActionRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ProjectActionState> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn stop_project_action(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::StopProjectActionRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ProjectActionState> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn register_project(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, RegisterProjectRequest>,
    ) -> ServiceResult<Project> {
        let request = request.to_owned_message();
        self.state
            .recorded
            .registered_projects
            .lock()
            .unwrap()
            .push(request.clone());
        accepted(Project {
            project_id: "proj-registered".to_owned(),
            name: request.name.clone(),
            repo_root: request.repo_root.clone(),
            default_runtime: request.default_runtime,
            ..Default::default()
        })
    }

    async fn list_projects(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListProjectsResponse> {
        accepted(ListProjectsResponse {
            projects: vec![Project {
                project_id: PROJECT_ID.to_owned(),
                cluster_id: "local".to_owned(),
                name: "mock project".to_owned(),
                repo_root: self.state.project_root.clone(),
                ..Default::default()
            }],
            ..Default::default()
        })
    }

    async fn analyze_worktrees(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, AnalyzeWorktreesRequest>,
    ) -> ServiceResult<AnalyzeWorktreesResponse> {
        accepted(AnalyzeWorktreesResponse::default())
    }

    async fn prune_worktrees(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, PruneWorktreesRequest>,
    ) -> ServiceResult<PruneWorktreesResponse> {
        accepted(PruneWorktreesResponse::default())
    }

    async fn lock_worktree(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, LockWorktreeRequest>,
    ) -> ServiceResult<WorktreeInfo> {
        accepted(WorktreeInfo::default())
    }

    async fn unlock_worktree(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, UnlockWorktreeRequest>,
    ) -> ServiceResult<WorktreeInfo> {
        accepted(WorktreeInfo::default())
    }

    async fn list_directory(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, ListDirectoryRequest>,
    ) -> ServiceResult<ListDirectoryResponse> {
        accepted(ListDirectoryResponse::default())
    }

    async fn read_file(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, ReadFileRequest>,
    ) -> ServiceResult<ReadFileResponse> {
        accepted(ReadFileResponse::default())
    }

    async fn get_git_diff(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, GetGitDiffRequest>,
    ) -> ServiceResult<GetGitDiffResponse> {
        accepted(GetGitDiffResponse::default())
    }

    async fn get_git_status(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, GetGitStatusRequest>,
    ) -> ServiceResult<GetGitStatusResponse> {
        accepted(GetGitStatusResponse::default())
    }

    async fn get_pr_status(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, GetPrStatusRequest>,
    ) -> ServiceResult<GetPrStatusResponse> {
        accepted(GetPrStatusResponse::default())
    }

    async fn browse_host_directory(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, BrowseHostDirectoryRequest>,
    ) -> ServiceResult<BrowseHostDirectoryResponse> {
        accepted(BrowseHostDirectoryResponse::default())
    }

    async fn search_workspace_files(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::SearchWorkspaceFilesRequest>,
    ) -> ServiceResult<soramux_sdk::v1::SearchWorkspaceFilesResponse> {
        accepted(soramux_sdk::v1::SearchWorkspaceFilesResponse::default())
    }

    async fn list_workspace_layouts(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ListWorkspaceLayoutsRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ListWorkspaceLayoutsResponse> {
        accepted(soramux_sdk::v1::ListWorkspaceLayoutsResponse::default())
    }

    async fn save_workspace_layout(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::SaveWorkspaceLayoutRequest>,
    ) -> ServiceResult<soramux_sdk::v1::WorkspaceLayoutPreset> {
        accepted(soramux_sdk::v1::WorkspaceLayoutPreset::default())
    }

    async fn delete_workspace_layout(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::DeleteWorkspaceLayoutRequest>,
    ) -> ServiceResult<Empty> {
        accepted(Empty::default())
    }
}

impl SessionService for MockDaemon {
    async fn list_checkpoints(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ListCheckpointsRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ListCheckpointsResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn rewind_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::RewindSessionRequest>,
    ) -> ServiceResult<Session> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn enqueue_prompt(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::EnqueuePromptRequest>,
    ) -> ServiceResult<soramux_sdk::v1::PromptQueueState> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn update_queued_prompt(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::UpdateQueuedPromptRequest>,
    ) -> ServiceResult<soramux_sdk::v1::PromptQueueState> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn delete_queued_prompt(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::DeleteQueuedPromptRequest>,
    ) -> ServiceResult<soramux_sdk::v1::PromptQueueState> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn get_prompt_queue(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::GetPromptQueueRequest>,
    ) -> ServiceResult<soramux_sdk::v1::PromptQueueState> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn set_session_goal(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::SetSessionGoalRequest>,
    ) -> ServiceResult<Session> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn fork_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ForkSessionRequest>,
    ) -> ServiceResult<Session> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn generate_session_text(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::GenerateSessionTextRequest>,
    ) -> ServiceResult<soramux_sdk::v1::GenerateSessionTextResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn handoff_to_worktree(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::HandoffToWorktreeRequest>,
    ) -> ServiceResult<Session> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn upload_attachment(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::UploadAttachmentRequest>,
    ) -> ServiceResult<soramux_sdk::v1::Attachment> {
        accepted(soramux_sdk::v1::Attachment::default())
    }

    async fn get_attachment(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::GetAttachmentRequest>,
    ) -> ServiceResult<soramux_sdk::v1::GetAttachmentResponse> {
        accepted(soramux_sdk::v1::GetAttachmentResponse::default())
    }

    async fn create_session(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CreateSessionRequest>,
    ) -> ServiceResult<Session> {
        self.state
            .recorded
            .created
            .lock()
            .unwrap()
            .push(request.to_owned_message());
        accepted(self.state.session())
    }

    async fn list_sessions(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, ListSessionsRequest>,
    ) -> ServiceResult<ListSessionsResponse> {
        accepted(ListSessionsResponse {
            sessions: vec![self.state.session()],
            ..Default::default()
        })
    }

    async fn get_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, GetSessionRequest>,
    ) -> ServiceResult<Session> {
        accepted(self.state.session())
    }

    async fn stop_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, StopSessionRequest>,
    ) -> ServiceResult<Empty> {
        accepted(Empty::default())
    }

    async fn rename_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::RenameSessionRequest>,
    ) -> ServiceResult<Session> {
        accepted(self.state.session())
    }

    async fn archive_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ArchiveSessionRequest>,
    ) -> ServiceResult<Session> {
        accepted(self.state.session())
    }

    async fn delete_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::DeleteSessionRequest>,
    ) -> ServiceResult<Empty> {
        accepted(Empty::default())
    }

    async fn send_prompt(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SendPromptRequest>,
    ) -> ServiceResult<Empty> {
        self.state
            .recorded
            .prompts
            .lock()
            .unwrap()
            .push(request.to_owned_message());
        accepted(Empty::default())
    }

    async fn switch_session_account(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, SwitchSessionAccountRequest>,
    ) -> ServiceResult<Session> {
        accepted(self.state.session())
    }

    async fn cancel_prompt(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CancelPromptRequest>,
    ) -> ServiceResult<Empty> {
        self.state
            .recorded
            .cancels
            .lock()
            .unwrap()
            .push(request.to_owned_message());
        accepted(Empty::default())
    }

    async fn set_session_mode(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, soramux_sdk::v1::SetSessionModeRequest>,
    ) -> ServiceResult<Session> {
        let request = request.to_owned_message();
        self.state
            .recorded
            .modes
            .lock()
            .unwrap()
            .push(request.clone());
        let mut session = self.state.session();
        session.current_mode_id = request.mode_id;
        accepted(session)
    }

    async fn set_session_model(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, soramux_sdk::v1::SetSessionModelRequest>,
    ) -> ServiceResult<Session> {
        let request = request.to_owned_message();
        let mut session = self.state.session();
        if !request.model_id.is_empty() {
            session.model_id = request.model_id;
        }
        if !request.reasoning_effort.is_empty() {
            session.reasoning_effort = request.reasoning_effort;
        }
        accepted(session)
    }

    async fn get_transcript(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetTranscriptRequest>,
    ) -> ServiceResult<GetTranscriptResponse> {
        let request = request.to_owned_message();
        self.state
            .recorded
            .transcript_pages
            .lock()
            .unwrap()
            .push(request.clone());
        let all = transcript_updates();
        let after = usize::try_from(request.after_index).unwrap_or(usize::MAX);
        let taken = all.len().saturating_sub(after).min(TRANSCRIPT_PAGE_SIZE);
        let updates: Vec<AcpUpdate> = all.into_iter().skip(after).take(taken).collect();
        let next_index = request.after_index.saturating_add(updates.len() as u64);
        let total = TRANSCRIPT_CHUNKS as u64;
        accepted(GetTranscriptResponse {
            updates,
            next_index,
            has_more: next_index < total,
            ..Default::default()
        })
    }

    async fn watch_events(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, WatchEventsRequest>,
    ) -> ServiceResult<ServiceStream<DaemonEvent>> {
        self.state
            .recorded
            .watches
            .lock()
            .unwrap()
            .push(request.to_owned_message());
        let events = stream::iter(prompt_events().into_iter().map(Ok::<_, ConnectError>));
        Ok(Response::stream(events))
    }

    async fn set_session_runtime_mode(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::SetSessionRuntimeModeRequest>,
    ) -> ServiceResult<Session> {
        Err(ConnectError::unimplemented(
            "set_session_runtime_mode: not mocked",
        ))
    }
}

impl CoordinationService for MockDaemon {
    async fn upsert_task_spec(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::UpsertTaskSpecRequest>,
    ) -> ServiceResult<soramux_sdk::v1::TaskSpec> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn get_task_spec(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::GetTaskSpecRequest>,
    ) -> ServiceResult<soramux_sdk::v1::TaskSpec> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn list_task_specs(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ListTaskSpecsRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ListTaskSpecsResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn execute_task_spec(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ExecuteTaskSpecRequest>,
    ) -> ServiceResult<soramux_sdk::v1::TaskSpec> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn start_race(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::StartRaceRequest>,
    ) -> ServiceResult<soramux_sdk::v1::RaceGroup> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn get_race_group(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::GetRaceGroupRequest>,
    ) -> ServiceResult<soramux_sdk::v1::RaceGroup> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn list_race_groups(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ListRaceGroupsRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ListRaceGroupsResponse> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn select_race_winner(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::SelectRaceWinnerRequest>,
    ) -> ServiceResult<soramux_sdk::v1::RaceGroup> {
        Err(ConnectError::unimplemented("not mocked"))
    }

    async fn ask_human(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, AskHumanRequest>,
    ) -> ServiceResult<AskRequest> {
        accepted(AskRequest::default())
    }

    async fn resolve_ask(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ResolveAskRequest>,
    ) -> ServiceResult<AskResolution> {
        let request = request.to_owned_message();
        self.state
            .recorded
            .resolved
            .lock()
            .unwrap()
            .push(request.clone());
        accepted(AskResolution {
            ask_id: request.ask_id,
            selected_option_id: request.selected_option_id,
            cancelled: request.cancelled,
            ..Default::default()
        })
    }

    async fn list_pending_asks(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, Empty>,
    ) -> ServiceResult<ListPendingAsksResponse> {
        accepted(ListPendingAsksResponse::default())
    }

    async fn send_message(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, SendMessageRequest>,
    ) -> ServiceResult<AgentMessage> {
        accepted(AgentMessage::default())
    }

    async fn list_messages(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, ListMessagesRequest>,
    ) -> ServiceResult<ListMessagesResponse> {
        accepted(ListMessagesResponse::default())
    }

    async fn delegate_task(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, DelegateTaskRequest>,
    ) -> ServiceResult<DelegateTaskResponse> {
        accepted(DelegateTaskResponse::default())
    }

    async fn report_task_status(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, ReportTaskStatusRequest>,
    ) -> ServiceResult<TaskReport> {
        accepted(TaskReport::default())
    }

    async fn get_orchestrator_capabilities(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::GetOrchestratorCapabilitiesRequest>,
    ) -> ServiceResult<soramux_sdk::v1::GetOrchestratorCapabilitiesResponse> {
        Err(ConnectError::unimplemented(
            "get_orchestrator_capabilities: not mocked",
        ))
    }

    async fn get_task_status(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::GetTaskStatusRequest>,
    ) -> ServiceResult<soramux_sdk::v1::DelegatedTask> {
        Err(ConnectError::unimplemented("get_task_status: not mocked"))
    }

    async fn cancel_task(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::CancelTaskRequest>,
    ) -> ServiceResult<soramux_sdk::v1::DelegatedTask> {
        Err(ConnectError::unimplemented("cancel_task: not mocked"))
    }

    async fn list_subagents(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ListSubagentsRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ListSubagentsResponse> {
        Err(ConnectError::unimplemented("list_subagents: not mocked"))
    }

    async fn launch_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::LaunchSessionRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ManagedSessionSummary> {
        Err(ConnectError::unimplemented("launch_session: not mocked"))
    }

    async fn list_managed_sessions(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ListManagedSessionsRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ListManagedSessionsResponse> {
        Err(ConnectError::unimplemented(
            "list_managed_sessions: not mocked",
        ))
    }

    async fn read_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::ReadSessionRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ReadSessionResponse> {
        Err(ConnectError::unimplemented("read_session: not mocked"))
    }

    async fn send_to_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::SendToSessionRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ManagedSessionSummary> {
        Err(ConnectError::unimplemented("send_to_session: not mocked"))
    }

    async fn cancel_managed_session(
        &self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, soramux_sdk::v1::CancelManagedSessionRequest>,
    ) -> ServiceResult<soramux_sdk::v1::ManagedSessionSummary> {
        Err(ConnectError::unimplemented(
            "cancel_managed_session: not mocked",
        ))
    }
}

/// Mock daemon on a temporary Unix-domain socket.
struct TestDaemon {
    _directory: TempDir,
    endpoint: LocalEndpoint,
    state: Arc<MockState>,
    shutdown: CancellationToken,
    handle: tokio::task::JoinHandle<Result<(), TransportError>>,
}

impl TestDaemon {
    async fn start() -> Self {
        let directory = TempDir::new().expect("temp dir");
        let project_root = directory
            .path()
            .canonicalize()
            .expect("canonical project root")
            .to_string_lossy()
            .into_owned();
        let state = Arc::new(MockState {
            cwd: project_root.clone(),
            project_root,
            recorded: Recorded::default(),
        });
        let mock = Arc::new(MockDaemon {
            state: Arc::clone(&state),
        });
        let endpoint = LocalEndpoint::Unix(directory.path().join("soramux.sock"));

        let router = <MockDaemon as ClusterServiceExt>::register(Arc::clone(&mock), Router::new());
        let router = <MockDaemon as WorkspaceServiceExt>::register(Arc::clone(&mock), router);
        let router = <MockDaemon as SessionServiceExt>::register(Arc::clone(&mock), router);
        let router = <MockDaemon as CoordinationServiceExt>::register(Arc::clone(&mock), router);

        let listener = LocalListener::bind(endpoint.clone())
            .await
            .expect("bind listener");
        let shutdown = CancellationToken::new();
        let shutdown_rx = shutdown.clone();
        let handle = tokio::spawn(async move {
            listener
                .serve(ConnectRpcService::new(router), shutdown_rx)
                .await
        });
        Self {
            _directory: directory,
            endpoint,
            state,
            shutdown,
            handle,
        }
    }

    fn client(&self) -> SoramuxClient {
        let config = SoramuxClientConfig::new(self.endpoint.clone())
            .with_cluster_id(ClusterId::parse("local").expect("cluster id"));
        SoramuxClient::new(config).expect("client")
    }

    fn cwd(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(&self.state.cwd)
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.handle
            .await
            .expect("server task")
            .expect("serve result");
    }
}

fn wait_for(mut condition: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if condition() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

fn internal(message: impl Into<String>) -> AcpError {
    AcpError::new(ErrorCode::INTERNAL_ERROR, message.into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bridge_drives_the_full_acp_surface() {
    let daemon = TestDaemon::start().await;
    let client = daemon.client();
    let cwd = daemon.cwd();
    let (bridge_side, editor_side) = tokio::io::duplex(16 * 1024);
    let (bridge_reader, bridge_writer) = tokio::io::split(bridge_side);

    let bridge = tokio::spawn(async move {
        Box::pin(serve_streams(client, bridge_reader, bridge_writer))
            .await
            .map_err(|error| error.to_string())
    });

    let updates: Updates = Arc::new(Mutex::new(Vec::new()));
    let offered: Offered = Arc::new(Mutex::new(Vec::new()));

    let (editor_reader, editor_writer) = tokio::io::split(editor_side);
    let transport = ByteStreams::new(editor_writer.compat_write(), editor_reader.compat());

    let handler_updates = Arc::clone(&updates);
    let handler_offered = Arc::clone(&offered);
    let driver_updates = Arc::clone(&updates);
    let driver_offered = Arc::clone(&offered);
    let editor_cwd = cwd.clone();
    let driver = Client
        .v1()
        .on_receive_notification(
            async move |notification: RawSessionUpdate, _cx| {
                handler_updates.lock().unwrap().push(notification);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                let ids = request
                    .options
                    .iter()
                    .map(|option| option.option_id.0.to_string())
                    .collect();
                handler_offered.lock().unwrap().push(ids);
                responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(ALLOW_ONCE)),
                ))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(transport, async move |cx| {
            let initialize = cx
                .send_request(InitializeRequest::new(
                    agent_client_protocol::schema::ProtocolVersion::V1,
                ))
                .block_task()
                .await?;
            let info = initialize.agent_info.expect("agent info");
            assert_eq!(info.name, "soramux");
            assert_ne!(info.version, "");
            assert!(initialize.agent_capabilities.load_session);

            let created = cx
                .send_request(NewSessionRequest::new(editor_cwd.clone()))
                .block_task()
                .await?;
            assert_eq!(created.session_id.0.as_ref(), SESSION_ID);
            let modes = created.modes.expect("session modes");
            assert_eq!(modes.current_mode_id.0.as_ref(), "default");
            assert_eq!(modes.available_modes.len(), 2);

            let prompt = vec![
                ContentBlock::Text(TextContent::new("please run the tests")),
                ContentBlock::ResourceLink(ResourceLink::new("bridge.rs", "file:///tmp/bridge.rs")),
            ];
            let response = cx
                .send_request(PromptRequest::new(SessionId::new(SESSION_ID), prompt))
                .block_task()
                .await?;
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            assert_eq!(driver_updates.lock().unwrap().len(), 1);
            assert_eq!(
                driver_updates.lock().unwrap()[0].update["sessionUpdate"].as_str(),
                Some("agent_message_chunk")
            );
            assert_eq!(
                driver_offered.lock().unwrap().as_slice(),
                &[vec![ALLOW_ONCE.to_owned(), REJECT_ONCE.to_owned()]]
            );

            cx.send_notification(CancelNotification::new(SessionId::new(SESSION_ID)))
                .map_err(|error| internal(error.to_string()))?;

            cx.send_request(SetSessionModeRequest::new(
                SessionId::new(SESSION_ID),
                SessionModeId::new("plan"),
            ))
            .block_task()
            .await?;

            let loaded = cx
                .send_request(LoadSessionRequest::new(
                    SessionId::new(SESSION_ID),
                    editor_cwd,
                ))
                .block_task()
                .await?;
            let modes = loaded.modes.expect("loaded modes");
            assert!(
                modes
                    .available_modes
                    .iter()
                    .any(|mode| { mode.id.0.as_ref() == "default" })
            );

            Ok::<(), AcpError>(())
        });

    tokio::time::timeout(Duration::from_secs(30), driver)
        .await
        .expect("ACP editor finished before timeout")
        .expect("ACP editor session");

    let recorded = &daemon.state.recorded;

    {
        let created = recorded.created.lock().unwrap();
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].project_id, PROJECT_ID);
        assert!(
            created[0]
                .title
                .ends_with(daemon.state.cwd.rsplit('/').next().unwrap_or_default())
        );
        assert!(!created[0].create_worktree);
        assert_eq!(
            created[0].transport.as_known(),
            Some(AgentTransport::AGENT_TRANSPORT_ACP)
        );
        assert!(recorded.registered_projects.lock().unwrap().is_empty());
    }

    {
        let prompts = recorded.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].session_id, SESSION_ID);
        assert_eq!(prompts[0].text, "please run the tests");
        assert_eq!(prompts[0].resource_paths, vec!["/tmp/bridge.rs".to_owned()]);
    }

    {
        let resolved = recorded.resolved.lock().unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].ask_id, ASK_ID);
        assert_eq!(resolved[0].selected_option_id, ALLOW_ONCE);
        assert!(!resolved[0].cancelled);
    }

    wait_for(
        || !recorded.cancels.lock().unwrap().is_empty(),
        "session/cancel to reach the daemon",
    );

    {
        let cancels = recorded.cancels.lock().unwrap();
        assert_eq!(cancels.len(), 1);
        assert_eq!(cancels[0].session_id, SESSION_ID);
    }

    {
        let modes = recorded.modes.lock().unwrap();
        assert_eq!(modes.len(), 1);
        assert_eq!(modes[0].session_id, SESSION_ID);
        assert_eq!(modes[0].mode_id, "plan");
    }

    {
        let watches = recorded.watches.lock().unwrap();
        assert_eq!(watches.len(), 1);
        assert_eq!(watches[0].after_seq, 0);
        assert_eq!(watches[0].session_ids, vec![SESSION_ID.to_owned()]);
    }

    {
        let pages = recorded.transcript_pages.lock().unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].after_index, 0);
        assert_eq!(pages[0].limit, 1_000);
        assert_eq!(pages[1].after_index, TRANSCRIPT_PAGE_SIZE as u64);
    }

    wait_for(
        || updates.lock().unwrap().len() == 1 + TRANSCRIPT_CHUNKS,
        "transcript replay notifications",
    );
    {
        let replay = updates.lock().unwrap();
        for (offset, update) in replay.iter().skip(1).enumerate() {
            assert_eq!(
                update.update["content"]["text"].as_str(),
                Some(format!("replayed chunk {offset}").as_str())
            );
            assert_eq!(update.session_id, SESSION_ID);
        }
    }

    {
        let info_calls = recorded.cluster_info_calls.lock().unwrap();
        assert_eq!(
            *info_calls, 1,
            "initialize only; agents come from ListAgentCapabilities"
        );
    }

    let bridge = tokio::time::timeout(Duration::from_secs(30), bridge)
        .await
        .expect("bridge finished after editor EOF")
        .expect("bridge task");
    assert!(bridge.is_ok(), "bridge failed: {bridge:?}");

    daemon.stop().await;
}
