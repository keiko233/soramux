//! Typed client over the local IPC transport.

use std::fmt;

use connectrpc::client::ClientConfig;
use http::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue};
use soramux_proto::connect::soramux::v1::{
    AccountServiceClient, AutomationServiceClient, ClusterServiceClient, CoordinationServiceClient,
    SessionServiceClient, WorkspaceServiceClient,
};
use soramux_proto::v1::{
    AgentCapability, AgentMessage, AnalyzeWorktreesRequest, AnalyzeWorktreesResponse,
    ApplyProviderIntegrationRequest, AskHumanRequest, AskRequest, AskResolution,
    ClusterInfoResponse, DelegateTaskRequest, DelegateTaskResponse, DeleteWorkspaceLayoutRequest,
    Empty, GetProfileCapabilitiesRequest, GetProviderIntegrationRequest,
    InstallAgentAdapterRequest, InstallAgentAdapterResponse, ListAcpRegistryRequest,
    ListAcpRegistryResponse, ListAgentCapabilitiesResponse, ListMessagesRequest,
    ListMessagesResponse, ListPeersResponse, ListPendingAsksResponse, LockWorktreeRequest,
    PeerNode, PingRequest, PingResponse, ProviderIntegrationStatus, PruneWorktreesRequest,
    PruneWorktreesResponse, RefreshAgentCapabilitiesRequest, RegisterPeerRequest,
    RemoveCustomAgentRequest, RemovePeerRequest, ReportTaskStatusRequest, ResolveAskRequest,
    SendMessageRequest, TaskReport, UnlockWorktreeRequest, UpsertCustomAgentRequest, WorktreeInfo,
};
use soramux_transport::{LocalConnector, LocalEndpoint};

use crate::{ClusterId, SdkError, SoramuxClientConfig};

macro_rules! unary_rpc {
    ($name:ident, $service:ident, $request:ident, $response:ident) => {
        #[doc = concat!("Calls the `", stringify!($name), "` RPC.")]
        #[doc = "\n\n# Errors\nReturns a typed error for transport and RPC failures."]
        pub async fn $name(
            &self,
            request: soramux_proto::v1::$request,
        ) -> Result<soramux_proto::v1::$response, SdkError> {
            self.$service()
                .$name(request)
                .await
                .map(connectrpc::UnaryResponse::into_owned)
                .map_err(SdkError::from)
        }
    };
}

/// Header carrying the target cluster for `ClusterRouterLayer` routing.
pub const CLUSTER_HEADER: &str = "x-cluster-id";

/// A cheap-to-clone, thread-safe client for every Phase 1 soramux service.
///
/// All RPCs go through one [`LocalConnector`] (which pools local IPC
/// connections) and a [`ClientConfig`] carrying the routing and
/// authentication headers. Accessors return freshly constructed generated
/// clients that share the connector, so repeated CLI/MCP calls reuse the
/// underlying connection.
#[derive(Clone)]
pub struct SoramuxClient {
    config: SoramuxClientConfig,
    connector: LocalConnector,
    client_config: ClientConfig,
}

impl SoramuxClient {
    /// Builds a client from `config`.
    ///
    /// No I/O happens until the first RPC; a missing daemon surfaces as
    /// [`SdkError::Unreachable`] on that call.
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] when the cluster id or session
    /// token cannot be encoded as an HTTP header value.
    pub fn new(config: SoramuxClientConfig) -> Result<Self, SdkError> {
        let connector = LocalConnector::with_protocol(config.endpoint().clone(), config.protocol());
        let client_config = connector
            .client_config()
            .with_default_headers(Self::headers_for_config(&config)?);
        Ok(Self {
            config,
            connector,
            client_config,
        })
    }

    fn with_connector(
        config: SoramuxClientConfig,
        connector: LocalConnector,
    ) -> Result<Self, SdkError> {
        let client_config = connector
            .client_config()
            .with_default_headers(Self::headers_for_config(&config)?);
        Ok(Self {
            config,
            connector,
            client_config,
        })
    }

    /// Builds the common routing and authorization headers.
    fn headers_for_config(config: &SoramuxClientConfig) -> Result<HeaderMap, SdkError> {
        let mut headers = HeaderMap::new();
        let cluster = HeaderValue::try_from(config.cluster_id().as_str()).map_err(|_| {
            SdkError::InvalidArgument("cluster id is not a valid header value".to_owned())
        })?;
        headers.insert(HeaderName::from_static(CLUSTER_HEADER), cluster);
        if let Some(token) = config.session_token() {
            let bearer = HeaderValue::try_from(format!("Bearer {token}")).map_err(|_| {
                SdkError::InvalidArgument(
                    "session token is not a valid HTTP header value".to_owned(),
                )
            })?;
            headers.insert(AUTHORIZATION, bearer);
        }
        Ok(headers)
    }

    /// Builds a client from `SORAMUX_SOCKET`, `SORAMUX_CLUSTER_ID` and
    /// `SORAMUX_SESSION_TOKEN`.
    ///
    /// # Errors
    /// See [`SoramuxClientConfig::from_env`] and [`Self::new`].
    pub fn from_env() -> Result<Self, SdkError> {
        Self::new(SoramuxClientConfig::from_env()?)
    }

    /// The configuration this client was built from.
    #[must_use]
    pub fn config(&self) -> &SoramuxClientConfig {
        &self.config
    }

    /// Returns a client targeting `cluster_id`, sharing this client's local
    /// connection pool and preserving its endpoint, protocol, and token.
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] if the cluster id cannot be used
    /// as an HTTP header value.
    pub fn for_cluster(&self, cluster_id: ClusterId) -> Result<Self, SdkError> {
        let config = self.config.clone().with_cluster_id(cluster_id);
        Self::with_connector(config, self.connector.clone())
    }

    /// The daemon endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &LocalEndpoint {
        self.config.endpoint()
    }

    /// The target cluster id.
    #[must_use]
    pub fn cluster_id(&self) -> &ClusterId {
        self.config.cluster_id()
    }

    /// The underlying local transport connector.
    #[must_use]
    pub fn connector(&self) -> &LocalConnector {
        &self.connector
    }

    /// A generated `ClusterService` client with headers attached.
    #[must_use]
    pub fn cluster(&self) -> ClusterServiceClient<LocalConnector> {
        ClusterServiceClient::new(self.connector.clone(), self.client_config.clone())
    }

    /// A generated `AccountService` client with headers attached.
    #[must_use]
    pub fn account(&self) -> AccountServiceClient<LocalConnector> {
        AccountServiceClient::new(self.connector.clone(), self.client_config.clone())
    }

    /// A generated `SessionService` client with headers attached.
    #[must_use]
    pub fn session(&self) -> SessionServiceClient<LocalConnector> {
        SessionServiceClient::new(self.connector.clone(), self.client_config.clone())
    }

    /// A generated `CoordinationService` client with headers attached.
    #[must_use]
    pub fn coordination(&self) -> CoordinationServiceClient<LocalConnector> {
        CoordinationServiceClient::new(self.connector.clone(), self.client_config.clone())
    }

    /// A generated `WorkspaceService` client with headers attached.
    #[must_use]
    pub fn workspace(&self) -> WorkspaceServiceClient<LocalConnector> {
        WorkspaceServiceClient::new(self.connector.clone(), self.client_config.clone())
    }

    /// A generated `AutomationService` client with headers attached.
    #[must_use]
    pub fn automation(&self) -> AutomationServiceClient<LocalConnector> {
        AutomationServiceClient::new(self.connector.clone(), self.client_config.clone())
    }

    /// Returns daemon version, cluster identity and detected agents.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn get_cluster_info(&self) -> Result<ClusterInfoResponse, SdkError> {
        self.cluster()
            .get_cluster_info(Empty::default())
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Returns per-provider agent detection plus selectable models and reasoning-effort options.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn list_agent_capabilities(&self) -> Result<ListAgentCapabilitiesResponse, SdkError> {
        self.cluster()
            .list_agent_capabilities(Empty::default())
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Returns the cached capabilities for one account profile (or every profile for
    /// `provider` when `profile_id` is empty).
    ///
    /// This read never spawns probes; it returns the current cache and `in_flight` flags.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn get_profile_capabilities(
        &self,
        request: GetProfileCapabilitiesRequest,
    ) -> Result<ListAgentCapabilitiesResponse, SdkError> {
        self.cluster()
            .get_profile_capabilities(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Enqueues background capability probes and immediately returns the cached entries with
    /// their `in_flight` flags set.
    ///
    /// Completion arrives as `DaemonEvent.capability_updated`; this call never waits for a
    /// subprocess probe.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn refresh_agent_capabilities(
        &self,
        request: RefreshAgentCapabilitiesRequest,
    ) -> Result<ListAgentCapabilitiesResponse, SdkError> {
        self.cluster()
            .refresh_agent_capabilities(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Round-trips a health ping with the daemon.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn ping(&self, request: PingRequest) -> Result<PingResponse, SdkError> {
        self.cluster()
            .ping(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Re-reads `<data_dir>/agents.toml`, rebuilds the `AgentCatalog` snapshot, and returns the
    /// refreshed capability rows (operator only, ADR 0010 §4.1).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn reload_agent_config(&self) -> Result<ListAgentCapabilitiesResponse, SdkError> {
        self.cluster()
            .reload_agent_config(Empty::default())
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Creates or replaces a SQLite-backed custom agent (`provider_id = "custom:<slug>"`) and
    /// returns its refreshed capability row (operator only, ADR 0010 §3.1).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures (e.g.
    /// [`SdkError::InvalidArgument`] for an unsupported transport).
    pub async fn upsert_custom_agent(
        &self,
        request: UpsertCustomAgentRequest,
    ) -> Result<AgentCapability, SdkError> {
        self.cluster()
            .upsert_custom_agent(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Removes a custom agent definition by slug (operator only).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn remove_custom_agent(&self, slug: &str) -> Result<(), SdkError> {
        self.cluster()
            .remove_custom_agent(RemoveCustomAgentRequest {
                slug: slug.to_owned(),
                ..Default::default()
            })
            .await
            .map(|_| ())
            .map_err(SdkError::from)
    }

    /// Fetches and caches the official ACP Registry, returning the projected entries
    /// (operator only).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures (including
    /// [`SdkError::Unavailable`] for network/HTTPS failures).
    pub async fn sync_acp_registry(&self) -> Result<ListAcpRegistryResponse, SdkError> {
        self.cluster()
            .sync_acp_registry(Empty::default())
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Lists the cached ACP Registry entries, optionally filtered by a substring `query`
    /// (operator only).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn list_acp_registry(
        &self,
        request: ListAcpRegistryRequest,
    ) -> Result<ListAcpRegistryResponse, SdkError> {
        self.cluster()
            .list_acp_registry(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Starts an asynchronous adapter installation job (operator only) and returns its initial
    /// `QUEUED` event.
    ///
    /// Progress is delivered as `DaemonEvent.adapter_install_updated`; use
    /// [`crate::events::await_adapter_install`] or `WatchEvents` to follow it to
    /// `COMPLETED` / `FAILED`.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn install_agent_adapter(
        &self,
        request: InstallAgentAdapterRequest,
    ) -> Result<InstallAgentAdapterResponse, SdkError> {
        self.cluster()
            .install_agent_adapter(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Lists paired federation peers (operator only).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn list_peers(&self) -> Result<ListPeersResponse, SdkError> {
        self.cluster()
            .list_peers(Empty::default())
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Pairs with a peer daemon (operator only): the daemon verifies the peer's Ed25519 key over
    /// mTLS (pinned to `ed25519_pubkey` when set), registers itself there with `auth_token`, and
    /// records the peer.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures (e.g.
    /// [`SdkError::Unauthenticated`] for a key mismatch or a rejected pairing token).
    pub async fn register_peer(&self, request: RegisterPeerRequest) -> Result<PeerNode, SdkError> {
        self.cluster()
            .register_peer(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Bootstraps and pairs a remote SSH peer (operator only, ADR 0021).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn bootstrap_ssh_peer(
        &self,
        request: soramux_proto::v1::BootstrapSshPeerRequest,
    ) -> Result<PeerNode, SdkError> {
        self.cluster()
            .bootstrap_ssh_peer(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Forgets a peer (operator only).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn remove_peer(&self, cluster_id: &str) -> Result<(), SdkError> {
        self.cluster()
            .remove_peer(RemovePeerRequest {
                cluster_id: cluster_id.to_owned(),
                ..Default::default()
            })
            .await
            .map(|_| ())
            .map_err(SdkError::from)
    }

    /// Posts a human-in-the-loop ask.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn ask_human(&self, request: AskHumanRequest) -> Result<AskRequest, SdkError> {
        self.coordination()
            .ask_human(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Posts a human-in-the-loop ask and waits server-side until it is resolved.
    ///
    /// `blocking = true`; `AskHumanRequest.wait_timeout_ms` bounds the wait (`0` means
    /// unbounded). When the deadline elapses the returned `AskRequest` has
    /// `resolved = false` and no resolution.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn ask_human_blocking(
        &self,
        request: AskHumanRequest,
    ) -> Result<AskRequest, SdkError> {
        self.ask_human(AskHumanRequest {
            blocking: true,
            ..request
        })
        .await
    }

    /// Resolves an ask (operator-only command).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn resolve_ask(&self, request: ResolveAskRequest) -> Result<AskResolution, SdkError> {
        self.coordination()
            .resolve_ask(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Lists unanswered asks (operator-only command).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn list_pending_asks(&self) -> Result<ListPendingAsksResponse, SdkError> {
        self.coordination()
            .list_pending_asks(Empty::default())
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Sends an inter-agent message.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn send_message(
        &self,
        request: SendMessageRequest,
    ) -> Result<AgentMessage, SdkError> {
        self.coordination()
            .send_message(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Lists messages for one session.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn list_messages(
        &self,
        request: ListMessagesRequest,
    ) -> Result<ListMessagesResponse, SdkError> {
        self.coordination()
            .list_messages(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Delegates a task to a child session.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn delegate_task(
        &self,
        request: DelegateTaskRequest,
    ) -> Result<DelegateTaskResponse, SdkError> {
        self.coordination()
            .delegate_task(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Creates a session with an explicit canonical `provider_id` and transport.
    ///
    /// `provider_id` takes precedence over `CreateSessionRequest.provider`; pass `""` to keep the
    /// enum/default resolution. `transport` may be `UNSPECIFIED` (catalog default), `ACP`,
    /// `TERMINAL` (standalone operator shell), or the deprecated explicit `PTY`.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn create_session_with_provider(
        &self,
        request: soramux_proto::v1::CreateSessionRequest,
        provider_id: &str,
        transport: soramux_proto::v1::AgentTransport,
    ) -> Result<soramux_proto::v1::Session, SdkError> {
        self.create_session(crate::create_session_request_with_provider(
            request,
            provider_id,
            transport,
        ))
        .await
    }

    /// Delegates a task to a child session, selecting the child agent by canonical `provider_id`.
    ///
    /// The daemon gives a non-empty `provider_id` strict precedence over `provider` and never
    /// overrides it with the parent's provider (ADR 0010 §6).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn delegate_task_with_provider(
        &self,
        request: DelegateTaskRequest,
        provider_id: &str,
    ) -> Result<DelegateTaskResponse, SdkError> {
        self.delegate_task(crate::delegate_request_with_provider(request, provider_id))
            .await
    }

    /// Reports task progress to the parent / human.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn report_task_status(
        &self,
        request: ReportTaskStatusRequest,
    ) -> Result<TaskReport, SdkError> {
        self.coordination()
            .report_task_status(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Analyses `<repo_root>/.worktree/` for one project.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn analyze_worktrees(
        &self,
        request: AnalyzeWorktreesRequest,
    ) -> Result<AnalyzeWorktreesResponse, SdkError> {
        self.workspace()
            .analyze_worktrees(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Prunes worktrees (`dry_run` by default at the CLI layer).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn prune_worktrees(
        &self,
        request: PruneWorktreesRequest,
    ) -> Result<PruneWorktreesResponse, SdkError> {
        self.workspace()
            .prune_worktrees(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Locks a worktree so prune/cleanup never removes it.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn lock_worktree(
        &self,
        request: LockWorktreeRequest,
    ) -> Result<WorktreeInfo, SdkError> {
        self.workspace()
            .lock_worktree(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Removes a worktree lock.
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn unlock_worktree(
        &self,
        request: UnlockWorktreeRequest,
    ) -> Result<WorktreeInfo, SdkError> {
        self.workspace()
            .unlock_worktree(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    unary_rpc!(create_session, session, CreateSessionRequest, Session);
    unary_rpc!(
        list_sessions,
        session,
        ListSessionsRequest,
        ListSessionsResponse
    );
    unary_rpc!(get_session, session, GetSessionRequest, Session);
    unary_rpc!(
        switch_session_account,
        session,
        SwitchSessionAccountRequest,
        Session
    );
    unary_rpc!(set_session_mode, session, SetSessionModeRequest, Session);
    unary_rpc!(set_session_model, session, SetSessionModelRequest, Session);
    unary_rpc!(
        set_session_runtime_mode,
        session,
        SetSessionRuntimeModeRequest,
        Session
    );
    unary_rpc!(
        get_orchestrator_capabilities,
        coordination,
        GetOrchestratorCapabilitiesRequest,
        GetOrchestratorCapabilitiesResponse
    );
    unary_rpc!(
        get_task_status,
        coordination,
        GetTaskStatusRequest,
        DelegatedTask
    );
    unary_rpc!(cancel_task, coordination, CancelTaskRequest, DelegatedTask);
    unary_rpc!(
        list_subagents,
        coordination,
        ListSubagentsRequest,
        ListSubagentsResponse
    );
    unary_rpc!(
        launch_session,
        coordination,
        LaunchSessionRequest,
        ManagedSessionSummary
    );
    unary_rpc!(
        list_managed_sessions,
        coordination,
        ListManagedSessionsRequest,
        ListManagedSessionsResponse
    );
    unary_rpc!(
        read_session,
        coordination,
        ReadSessionRequest,
        ReadSessionResponse
    );
    unary_rpc!(
        send_to_session,
        coordination,
        SendToSessionRequest,
        ManagedSessionSummary
    );
    unary_rpc!(
        cancel_managed_session,
        coordination,
        CancelManagedSessionRequest,
        ManagedSessionSummary
    );
    unary_rpc!(
        get_transcript,
        session,
        GetTranscriptRequest,
        GetTranscriptResponse
    );
    unary_rpc!(
        upload_attachment,
        session,
        UploadAttachmentRequest,
        Attachment
    );
    unary_rpc!(
        get_attachment,
        session,
        GetAttachmentRequest,
        GetAttachmentResponse
    );
    unary_rpc!(
        list_accounts,
        account,
        ListAccountsRequest,
        ListAccountsResponse
    );
    unary_rpc!(
        create_account_profile,
        account,
        CreateAccountProfileRequest,
        AccountProfile
    );
    unary_rpc!(
        update_account_profile,
        account,
        UpdateAccountProfileRequest,
        AccountProfile
    );
    unary_rpc!(
        check_account_status,
        account,
        CheckAccountStatusRequest,
        AccountStatus
    );
    unary_rpc!(
        check_all_account_statuses,
        account,
        CheckAllAccountStatusesRequest,
        CheckAllAccountStatusesResponse
    );
    unary_rpc!(
        import_local_providers,
        account,
        ImportLocalProvidersRequest,
        ImportLocalProvidersResponse
    );
    unary_rpc!(
        get_quota_snapshots,
        account,
        GetQuotaSnapshotsRequest,
        GetQuotaSnapshotsResponse
    );
    unary_rpc!(refresh_quota, account, RefreshQuotaRequest, QuotaSnapshot);
    unary_rpc!(
        get_usage_summary,
        account,
        GetUsageSummaryRequest,
        UsageSummaryResponse
    );
    unary_rpc!(register_project, workspace, RegisterProjectRequest, Project);
    unary_rpc!(list_projects, workspace, Empty, ListProjectsResponse);
    unary_rpc!(
        list_directory,
        workspace,
        ListDirectoryRequest,
        ListDirectoryResponse
    );
    unary_rpc!(read_file, workspace, ReadFileRequest, ReadFileResponse);
    unary_rpc!(
        get_git_diff,
        workspace,
        GetGitDiffRequest,
        GetGitDiffResponse
    );
    unary_rpc!(
        get_git_status,
        workspace,
        GetGitStatusRequest,
        GetGitStatusResponse
    );
    unary_rpc!(
        get_pr_status,
        workspace,
        GetPrStatusRequest,
        GetPrStatusResponse
    );
    unary_rpc!(
        browse_host_directory,
        workspace,
        BrowseHostDirectoryRequest,
        BrowseHostDirectoryResponse
    );
    unary_rpc!(
        search_workspace_files,
        workspace,
        SearchWorkspaceFilesRequest,
        SearchWorkspaceFilesResponse
    );
    unary_rpc!(
        list_workspace_layouts,
        workspace,
        ListWorkspaceLayoutsRequest,
        ListWorkspaceLayoutsResponse
    );
    unary_rpc!(
        save_workspace_layout,
        workspace,
        SaveWorkspaceLayoutRequest,
        WorkspaceLayoutPreset
    );
    unary_rpc!(write_file, workspace, WriteFileRequest, WriteFileResponse);
    unary_rpc!(
        set_file_viewed,
        workspace,
        SetFileViewedRequest,
        SetFileViewedResponse
    );
    unary_rpc!(
        list_viewed_files,
        workspace,
        ListViewedFilesRequest,
        ListViewedFilesResponse
    );
    unary_rpc!(
        stage_git_changes,
        workspace,
        StageGitChangesRequest,
        GetGitStatusResponse
    );
    unary_rpc!(
        unstage_git_changes,
        workspace,
        UnstageGitChangesRequest,
        GetGitStatusResponse
    );
    unary_rpc!(
        discard_git_changes,
        workspace,
        DiscardGitChangesRequest,
        GetGitStatusResponse
    );
    unary_rpc!(git_commit, workspace, GitCommitRequest, GitCommitResponse);
    unary_rpc!(git_push, workspace, GitPushRequest, GitPushResponse);
    unary_rpc!(
        create_pull_request,
        workspace,
        CreatePullRequestRequest,
        GetPrStatusResponse
    );
    unary_rpc!(rename_session, session, RenameSessionRequest, Session);
    unary_rpc!(archive_session, session, ArchiveSessionRequest, Session);
    unary_rpc!(
        list_checkpoints,
        session,
        ListCheckpointsRequest,
        ListCheckpointsResponse
    );
    unary_rpc!(rewind_session, session, RewindSessionRequest, Session);
    unary_rpc!(
        enqueue_prompt,
        session,
        EnqueuePromptRequest,
        PromptQueueState
    );
    unary_rpc!(
        update_queued_prompt,
        session,
        UpdateQueuedPromptRequest,
        PromptQueueState
    );
    unary_rpc!(
        delete_queued_prompt,
        session,
        DeleteQueuedPromptRequest,
        PromptQueueState
    );
    unary_rpc!(
        get_prompt_queue,
        session,
        GetPromptQueueRequest,
        PromptQueueState
    );
    unary_rpc!(set_session_goal, session, SetSessionGoalRequest, Session);
    unary_rpc!(fork_session, session, ForkSessionRequest, Session);
    unary_rpc!(
        generate_session_text,
        session,
        GenerateSessionTextRequest,
        GenerateSessionTextResponse
    );
    unary_rpc!(
        handoff_to_worktree,
        session,
        HandoffToWorktreeRequest,
        Session
    );

    /// Deletes a daemon-persisted workspace layout preset.
    ///
    /// # Errors
    /// Returns a typed error for transport and RPC failures.
    pub async fn delete_workspace_layout(
        &self,
        request: DeleteWorkspaceLayoutRequest,
    ) -> Result<(), SdkError> {
        self.workspace()
            .delete_workspace_layout(request)
            .await
            .map(|_| ())
            .map_err(SdkError::from)
    }

    /// Deletes an account profile.
    ///
    /// # Errors
    /// Returns a typed error for transport and RPC failures.
    pub async fn delete_account_profile(
        &self,
        request: soramux_proto::v1::DeleteAccountProfileRequest,
    ) -> Result<(), SdkError> {
        self.account()
            .delete_account_profile(request)
            .await
            .map(|_| ())
            .map_err(SdkError::from)
    }

    /// Creates an account profile (short alias for [`Self::create_account_profile`]).
    ///
    /// # Errors
    /// Returns a typed error for transport and RPC failures.
    pub async fn create_account(
        &self,
        request: soramux_proto::v1::CreateAccountProfileRequest,
    ) -> Result<soramux_proto::v1::AccountProfile, SdkError> {
        self.create_account_profile(request).await
    }

    /// Deletes an account profile (short alias for [`Self::delete_account_profile`]).
    ///
    /// # Errors
    /// Returns a typed error for transport and RPC failures.
    pub async fn delete_account(
        &self,
        request: soramux_proto::v1::DeleteAccountProfileRequest,
    ) -> Result<(), SdkError> {
        self.delete_account_profile(request).await
    }

    /// Returns per-profile tool-integration status for the operator (ADR 0015 §7.3).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn get_provider_integration(
        &self,
        request: GetProviderIntegrationRequest,
    ) -> Result<ProviderIntegrationStatus, SdkError> {
        self.account()
            .get_provider_integration(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Applies a tool-integration action for one profile (operator only).
    ///
    /// # Errors
    /// Returns a typed [`SdkError`] for transport and RPC failures.
    pub async fn apply_provider_integration(
        &self,
        request: ApplyProviderIntegrationRequest,
    ) -> Result<ProviderIntegrationStatus, SdkError> {
        self.account()
            .apply_provider_integration(request)
            .await
            .map(connectrpc::UnaryResponse::into_owned)
            .map_err(SdkError::from)
    }

    /// Stops a session.
    ///
    /// # Errors
    /// Returns a typed error for transport and RPC failures.
    pub async fn stop_session(
        &self,
        request: soramux_proto::v1::StopSessionRequest,
    ) -> Result<(), SdkError> {
        self.session()
            .stop_session(request)
            .await
            .map(|_| ())
            .map_err(SdkError::from)
    }

    /// Sends a prompt to a session.
    ///
    /// # Errors
    /// Returns a typed error for transport and RPC failures.
    pub async fn send_prompt(
        &self,
        request: soramux_proto::v1::SendPromptRequest,
    ) -> Result<(), SdkError> {
        self.session()
            .send_prompt(request)
            .await
            .map(|_| ())
            .map_err(SdkError::from)
    }

    /// Cancels the active prompt in a session.
    ///
    /// # Errors
    /// Returns a typed error for transport and RPC failures.
    pub async fn cancel_prompt(
        &self,
        request: soramux_proto::v1::CancelPromptRequest,
    ) -> Result<(), SdkError> {
        self.session()
            .cancel_prompt(request)
            .await
            .map(|_| ())
            .map_err(SdkError::from)
    }

    /// Opens the raw resumable event stream for specialized consumers.
    ///
    /// # Errors
    /// Returns a typed error if the stream cannot be established.
    pub async fn watch_events(
        &self,
        request: soramux_proto::v1::WatchEventsRequest,
    ) -> Result<
        connectrpc::client::ServerStream<
            hyper::body::Incoming,
            soramux_proto::v1::__buffa::view::DaemonEventView<'static>,
        >,
        SdkError,
    > {
        self.session()
            .watch_events(request)
            .await
            .map_err(SdkError::from)
    }
}

impl fmt::Debug for SoramuxClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SoramuxClient")
            .field("endpoint", self.config.endpoint())
            .field("cluster_id", self.config.cluster_id())
            .field(
                "session_token",
                &self.config.session_token().map(|_| "<redacted>"),
            )
            .finish_non_exhaustive()
    }
}
