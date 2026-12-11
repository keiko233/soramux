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
use soramux_core::orchestration::{
    DEFAULT_HOST_RUNTIME_MODE, DEFAULT_READ_SESSION_CHARS, MAX_CONCURRENT_CHILDREN,
    MAX_DELEGATION_DEPTH, allowed_runtime_modes, effective_short_badge, resolve_runtime_mode,
};
use soramux_core::proto::{
    AgentMessage, AskHumanRequest, AskRequest, AskResolution, CancelManagedSessionRequest,
    CancelTaskRequest, DelegateTaskRequest, DelegateTaskResponse, DelegatedTask, Empty,
    GetOrchestratorCapabilitiesRequest, GetOrchestratorCapabilitiesResponse, GetTaskStatusRequest,
    LaunchSessionRequest, ListManagedSessionsRequest, ListManagedSessionsResponse,
    ListMessagesRequest, ListMessagesResponse, ListPendingAsksResponse, ListSubagentsRequest,
    ListSubagentsResponse, ManagedSessionSummary, OrchestratorProfile,
    OrchestratorProviderInstance, ReadSessionRequest, ReadSessionResponse, ReportTaskStatusRequest,
    ResolveAskRequest, SendMessageRequest, SendToSessionRequest, TaskReport,
};
use soramux_core::storage::{
    AccountStore as _, DelegatedTaskStore as _, SessionStore as _, TranscriptStore as _,
};
use soramux_proto::connect::soramux::v1::{CoordinationService, CoordinationServiceClient};
use tokio::sync::oneshot;

use crate::actors::coordination::{
    CoordinationMsg, apply_remote_delegation_inheritance, managed_summary, with_resolution,
};
use crate::actors::session::SessionMsg;
use crate::context::{SharedCtx, call, call_infallible};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::cluster_router::{ResolvedPeerClient, resolve_peer};
use crate::rpc::{CLUSTER_HEADER, Caller, rpc};

/// Keeps the ask's wire `resolved = false` while preserving its real `ask_id`.
fn still_pending(mut ask: AskRequest) -> AskRequest {
    ask.resolved = false;
    ask.resolution = buffa::MessageField::none();
    ask
}

/// Agents may read / list top-level sessions plus their own descendants; never a foreign child.
fn allowed_session_for_agent(session: &soramux_core::proto::Session, caller: &str) -> bool {
    if session.session_id == caller {
        return true;
    }
    session.parent_session_id.is_empty() || session.parent_session_id == caller
}

/// `CoordinationService` implementation.
#[derive(Debug)]
pub struct CoordinationRpc {
    pub(crate) ctx: SharedCtx,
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
        let wait_timeout_ms = request.wait_timeout_ms;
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
        if wait_timeout_ms > 0 {
            // Bounded wait (ADR 0015 §4.2.3): the deadline lives here, never in
            // `CoordinationActor`. Dropping the receiver leaves the ask open; a later
            // resolution is delivered as a reactive `AskResolvedWakeup`.
            let deadline = Duration::from_millis(u64::from(wait_timeout_ms));
            tokio::select! {
                resolution = tokio::time::timeout(deadline, answer) => match resolution {
                    Ok(Ok(r)) => Ok(with_resolution(ask, r)),
                    Ok(Err(_)) => Err(DaemonError::unavailable(
                        "the ask inbox restarted; re-check ListPendingAsks",
                    )),
                    Err(_) => Ok(still_pending(ask)),
                },
                () = self.ctx.shutdown.cancelled() => Err(DaemonError::unavailable("daemon is shutting down")),
            }
        } else {
            tokio::select! {
                resolution = answer => resolution
                    .map(|r| with_resolution(ask, r))
                    .map_err(|_| DaemonError::unavailable("the ask inbox restarted; re-check ListPendingAsks")),
                () = self.ctx.shutdown.cancelled() => Err(DaemonError::unavailable("daemon is shutting down")),
            }
        }
    }

    /// The caller's session for agent calls; `None` for operators / peers.
    fn calling_agent(caller: &Caller) -> Option<&str> {
        match caller {
            Caller::Agent(claims) => Some(claims.session_id.as_str()),
            _ => None,
        }
    }

    /// Resolves the caller-scoped session id (empty stays empty for operators).
    fn caller_session(caller: &Caller) -> DaemonResult<String> {
        match caller {
            Caller::Agent(claims) => Ok(claims.session_id.clone()),
            Caller::Operator | Caller::Peer(_) => Ok(String::new()),
            Caller::PairingPeer { .. } => Err(DaemonError::PermissionDenied(
                "an unpaired peer may only call RegisterPeer".to_owned(),
            )),
        }
    }

    /// Walks the parent chain to the top-level session (depth 0 for a top-level caller).
    async fn session_depth(&self, session_id: &str) -> DaemonResult<u32> {
        let mut depth = 0u32;
        let mut current = session_id.to_owned();
        let mut seen = std::collections::HashSet::new();
        while !current.is_empty() {
            if !seen.insert(current.clone()) {
                return Err(DaemonError::precondition(
                    "delegation parent chain contains a cycle",
                ));
            }
            let Some(session) = self.ctx.sqlite.get_session(&current).await? else {
                return Err(DaemonError::not_found(format!(
                    "parent session `{current}` not found"
                )));
            };
            current = session.parent_session_id;
            if !current.is_empty() {
                depth = depth.saturating_add(1);
            }
        }
        Ok(depth)
    }

    /// Last `max_chars` of the transcript's final assistant text.
    async fn transcript_tail(&self, session_id: &str, max_chars: u32) -> (String, u64) {
        let page = match self
            .ctx
            .sqlite
            .list_transcript_after(session_id, 0, 5_000)
            .await
        {
            Ok(page) => page,
            Err(error) => {
                tracing::warn!(%session_id, %error, "failed to read transcript");
                return (String::new(), 0);
            }
        };
        let transcript_len = page.next_index;
        let limit = if max_chars == 0 {
            DEFAULT_READ_SESSION_CHARS as usize
        } else {
            max_chars as usize
        };
        let mut text = String::new();
        for update in page.updates.iter().rev() {
            if update.kind != "agent_message_chunk" {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&update.update_json) else {
                continue;
            };
            let Some(chunk) = value
                .get("content")
                .and_then(|content| content.get("text"))
                .and_then(serde_json::Value::as_str)
            else {
                continue;
            };
            if text.chars().count() >= limit {
                break;
            }
            let remaining = limit.saturating_sub(text.chars().count());
            let prefix: String = chunk.chars().take(remaining).collect();
            text.insert_str(0, &prefix);
        }
        (text.trim().to_owned(), transcript_len)
    }
}

#[allow(
    refining_impl_trait,
    reason = "handlers return owned response messages, which implement Encodable"
)]
impl CoordinationService for CoordinationRpc {
    async fn upsert_task_spec(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::UpsertTaskSpecRequest>,
    ) -> ServiceResult<soramux_core::proto::TaskSpec> {
        self.handle_upsert_task_spec(&ctx, request).await
    }

    async fn get_task_spec(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::GetTaskSpecRequest>,
    ) -> ServiceResult<soramux_core::proto::TaskSpec> {
        self.handle_get_task_spec(&ctx, request).await
    }

    async fn list_task_specs(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::ListTaskSpecsRequest>,
    ) -> ServiceResult<soramux_core::proto::ListTaskSpecsResponse> {
        self.handle_list_task_specs(&ctx, request).await
    }

    async fn execute_task_spec(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::ExecuteTaskSpecRequest>,
    ) -> ServiceResult<soramux_core::proto::TaskSpec> {
        self.handle_execute_task_spec(&ctx, request).await
    }

    async fn start_race(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::StartRaceRequest>,
    ) -> ServiceResult<soramux_core::proto::RaceGroup> {
        self.handle_start_race(&ctx, request).await
    }

    async fn get_race_group(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::GetRaceGroupRequest>,
    ) -> ServiceResult<soramux_core::proto::RaceGroup> {
        self.handle_get_race_group(&ctx, request).await
    }

    async fn list_race_groups(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::ListRaceGroupsRequest>,
    ) -> ServiceResult<soramux_core::proto::ListRaceGroupsResponse> {
        self.handle_list_race_groups(&ctx, request).await
    }

    async fn select_race_winner(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::SelectRaceWinnerRequest>,
    ) -> ServiceResult<soramux_core::proto::RaceGroup> {
        self.handle_select_race_winner(&ctx, request).await
    }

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

    #[expect(
        clippy::too_many_lines,
        reason = "one read-only catalog/profile/model aggregation for discovery"
    )]
    async fn get_orchestrator_capabilities(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, GetOrchestratorCapabilitiesRequest>,
    ) -> ServiceResult<GetOrchestratorCapabilitiesResponse> {
        let caller = Caller::of(&ctx);
        let request = request.to_owned_message();
        let result = async {
            let caller_session = Self::caller_session(&caller)?;
            let session_id = caller.scope_session(&request.session_id)?;
            let session = self
                .ctx
                .sqlite
                .get_session(&session_id)
                .await?
                .ok_or_else(|| {
                    DaemonError::not_found(format!("session `{session_id}` not found"))
                })?;
            let ceiling = resolve_runtime_mode(
                session
                    .runtime_mode
                    .as_known()
                    .unwrap_or(soramux_core::proto::RuntimeMode::RUNTIME_MODE_UNSPECIFIED),
                DEFAULT_HOST_RUNTIME_MODE,
            );
            let search = request.search.trim().to_ascii_lowercase();
            let matches_search =
                |value: &str| search.is_empty() || value.to_ascii_lowercase().contains(&search);
            let profiles = self
                .ctx
                .sqlite
                .list_profiles(None)
                .await?
                .into_iter()
                .filter(|profile| profile.enabled)
                .collect::<Vec<_>>();
            let cached = match self.ctx.capabilities() {
                Ok(registry) => call(
                    &registry,
                    |r| crate::actors::capability::CapabilityRegistryMsg::Get {
                        provider: None,
                        provider_id: None,
                        profile_id: None,
                        reply: r,
                    },
                    None,
                )
                .await
                .unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            let providers = self
                .ctx
                .catalog()
                .entries
                .values()
                .filter(|entry| {
                    matches_search(&entry.provider_id) || matches_search(&entry.display_name)
                })
                .map(|entry| {
                    let entry_profiles: Vec<OrchestratorProfile> = profiles
                        .iter()
                        .filter(|profile| {
                            profile.provider == entry.provider
                                || profile.provider
                                    == soramux_core::proto::AgentProvider::AGENT_PROVIDER_CUSTOM
                        })
                        .map(|profile| OrchestratorProfile {
                            profile_id: profile.profile_id.clone(),
                            name: profile.name.clone(),
                            short_badge: effective_short_badge(&profile.short_badge, &profile.name),
                            auth_ready: profile.auth_ready,
                            ..Default::default()
                        })
                        .collect();
                    let mut models: Vec<soramux_core::proto::OrchestratorModelOption> = cached
                        .iter()
                        .filter(|capability| {
                            capability.profile_id.is_empty()
                                || entry_profiles
                                    .iter()
                                    .any(|p| p.profile_id == capability.profile_id)
                                || entry_profiles.is_empty()
                        })
                        .flat_map(|capability| capability.models.iter())
                        .filter(|model| matches_search(&model.id) || matches_search(&model.name))
                        .map(|model| soramux_core::proto::OrchestratorModelOption {
                            id: model.id.clone(),
                            name: model.name.clone(),
                            short_name: if model.short_name.is_empty() {
                                soramux_core::orchestration::derive_model_short_name(&model.name)
                            } else {
                                model.short_name.clone()
                            },
                            efforts: model
                                .supported_efforts
                                .iter()
                                .map(|effort| effort.id.clone())
                                .collect(),
                            default_effort: model.default_effort.clone(),
                            ..Default::default()
                        })
                        .collect();
                    models.sort_by(|a, b| a.id.cmp(&b.id));
                    models.dedup_by(|a, b| a.id == b.id);
                    OrchestratorProviderInstance {
                        provider_id: entry.provider_id.clone(),
                        provider: entry.provider.into(),
                        display_name: entry.display_name.clone(),
                        profiles: entry_profiles,
                        models,
                        can_run_child_task: entry.transport
                            == soramux_core::proto::AgentTransport::AGENT_TRANSPORT_ACP,
                        ..Default::default()
                    }
                })
                .collect::<Vec<_>>();
            Ok(GetOrchestratorCapabilitiesResponse {
                caller_session_id: caller_session,
                inherited_provider_id: session.provider_id.clone(),
                inherited_profile_id: session.profile_id.clone(),
                inherited_model_id: session.model_id.clone(),
                inherited_reasoning_effort: session.reasoning_effort.clone(),
                runtime_mode: ceiling.into(),
                allowed_runtime_modes: allowed_runtime_modes(ceiling)
                    .into_iter()
                    .map(Into::into)
                    .collect(),
                providers,
                max_depth: MAX_DELEGATION_DEPTH,
                max_concurrent_children: MAX_CONCURRENT_CHILDREN,
                caller_depth: self.session_depth(&session.session_id).await?,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn get_task_status(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, GetTaskStatusRequest>,
    ) -> ServiceResult<DelegatedTask> {
        let caller = Caller::of(&ctx);
        let request = request.to_owned_message();
        let result = async {
            let coordination = self.ctx.coordination()?;
            let task = call(
                &coordination,
                |r| CoordinationMsg::TaskStatus {
                    parent_session_id: Self::calling_agent(&caller).map(str::to_owned),
                    task_id: request.task_id,
                    mark_delivered: true,
                    reply: r,
                },
                None,
            )
            .await?;
            Ok(task)
        }
        .await;
        rpc(result)
    }

    async fn cancel_task(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, CancelTaskRequest>,
    ) -> ServiceResult<DelegatedTask> {
        let caller = Caller::of(&ctx);
        let request = request.to_owned_message();
        let result = async {
            let coordination = self.ctx.coordination()?;
            call(
                &coordination,
                |r| CoordinationMsg::CancelTask {
                    parent_session_id: Self::calling_agent(&caller).map(str::to_owned),
                    task_id: request.task_id,
                    reason: request.reason,
                    cleanup_worktree: request.cleanup_worktree,
                    reply: r,
                },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn list_subagents(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ListSubagentsRequest>,
    ) -> ServiceResult<ListSubagentsResponse> {
        let caller = Caller::of(&ctx);
        let request = request.to_owned_message();
        let result = async {
            let session_id = caller.scope_session(&request.session_id)?;
            let tasks = self
                .ctx
                .sqlite
                .list_delegated_tasks(&session_id, request.include_finished)
                .await?;
            Ok(ListSubagentsResponse {
                tasks,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn launch_session(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, LaunchSessionRequest>,
    ) -> ServiceResult<ManagedSessionSummary> {
        let caller = Caller::of(&ctx);
        let request = request.to_owned_message();
        let result = async {
            if !request.project_id.is_empty() {
                caller.scope_project(&request.project_id)?;
            }
            let coordination = self.ctx.coordination()?;
            let timeout = self.ctx.tunables.agent_start_timeout + Duration::from_secs(60);
            call(
                &coordination,
                |r| CoordinationMsg::LaunchSession {
                    caller_session_id: Self::calling_agent(&caller).map_or_default(str::to_owned),
                    request,
                    reply: r,
                },
                Some(timeout),
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn list_managed_sessions(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ListManagedSessionsRequest>,
    ) -> ServiceResult<ListManagedSessionsResponse> {
        let caller = Caller::of(&ctx);
        let request = request.to_owned_message();
        let result = async {
            let sessions = self
                .ctx
                .sqlite
                .list_sessions(request.include_stopped, false)
                .await?;
            let coordination = self.ctx.coordination()?;
            let mut out = Vec::new();
            for session in sessions {
                if !request.include_subagents && !session.parent_session_id.is_empty() {
                    continue;
                }
                if !request.project_id.is_empty() && session.project_id != request.project_id {
                    continue;
                }
                if let Caller::Agent(claims) = &caller
                    && !allowed_session_for_agent(&session, &claims.session_id)
                {
                    continue;
                }
                let launched_by = call_infallible(
                    &coordination,
                    |r| CoordinationMsg::LaunchedBy {
                        session_id: session.session_id.clone(),
                        reply: r,
                    },
                    None,
                )
                .await
                .ok()
                .flatten();
                out.push(managed_summary(&session, launched_by.as_ref()));
            }
            Ok(ListManagedSessionsResponse {
                sessions: out,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn read_session(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ReadSessionRequest>,
    ) -> ServiceResult<ReadSessionResponse> {
        let caller = Caller::of(&ctx);
        let request = request.to_owned_message();
        let result = async {
            let session = self
                .ctx
                .sqlite
                .get_session(&request.session_id)
                .await?
                .ok_or_else(|| {
                    DaemonError::not_found(format!("session `{}` not found", request.session_id))
                })?;
            if let Caller::Agent(claims) = &caller
                && !allowed_session_for_agent(&session, &claims.session_id)
            {
                return Err(DaemonError::PermissionDenied(
                    "the session token does not cover this session".to_owned(),
                ));
            }
            let coordination = self.ctx.coordination()?;
            let launched_by = call_infallible(
                &coordination,
                |r| CoordinationMsg::LaunchedBy {
                    session_id: session.session_id.clone(),
                    reply: r,
                },
                None,
            )
            .await
            .ok()
            .flatten();
            let (last_assistant_text, transcript_len) = self
                .transcript_tail(&session.session_id, request.max_transcript_chars)
                .await;
            let subagents = self
                .ctx
                .sqlite
                .list_delegated_tasks(&session.session_id, true)
                .await?;
            Ok(ReadSessionResponse {
                session: buffa::MessageField::some(managed_summary(&session, launched_by.as_ref())),
                last_assistant_text,
                transcript_len,
                subagents,
                ..Default::default()
            })
        }
        .await;
        rpc(result)
    }

    async fn send_to_session(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, SendToSessionRequest>,
    ) -> ServiceResult<ManagedSessionSummary> {
        let caller = Caller::of(&ctx);
        let request = request.to_owned_message();
        let result = async {
            if request.text.trim().is_empty() {
                return Err(DaemonError::invalid("text is required"));
            }
            let session = self
                .ctx
                .sqlite
                .get_session(&request.session_id)
                .await?
                .ok_or_else(|| {
                    DaemonError::not_found(format!("session `{}` not found", request.session_id))
                })?;
            if !session.parent_session_id.is_empty() {
                return Err(DaemonError::precondition(
                    "SendToSession only targets top-level sessions",
                ));
            }
            if let Caller::Agent(claims) = &caller {
                let coordination = self.ctx.coordination()?;
                let launched_by = call_infallible(
                    &coordination,
                    |r| CoordinationMsg::LaunchedBy {
                        session_id: session.session_id.clone(),
                        reply: r,
                    },
                    None,
                )
                .await
                .ok()
                .flatten();
                if launched_by.as_deref() != Some(claims.session_id.as_str()) {
                    return Err(DaemonError::PermissionDenied(
                        "agents may only prompt top-level sessions they launched".to_owned(),
                    ));
                }
            }
            let live = crate::rpc::session::live_session(&self.ctx, &session.session_id).await?;
            call(
                &live,
                |r| SessionMsg::SendPrompt {
                    request: soramux_core::proto::SendPromptRequest {
                        session_id: session.session_id.clone(),
                        text: request.text,
                        ..Default::default()
                    },
                    reply: r,
                },
                None,
            )
            .await?;
            Ok(managed_summary(&session, None))
        }
        .await;
        rpc(result)
    }

    async fn cancel_managed_session(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, CancelManagedSessionRequest>,
    ) -> ServiceResult<ManagedSessionSummary> {
        let caller = Caller::of(&ctx);
        let request = request.to_owned_message();
        let result = async {
            let session = self
                .ctx
                .sqlite
                .get_session(&request.session_id)
                .await?
                .ok_or_else(|| {
                    DaemonError::not_found(format!("session `{}` not found", request.session_id))
                })?;
            if let Caller::Agent(claims) = &caller {
                let coordination = self.ctx.coordination()?;
                let launched_by = call_infallible(
                    &coordination,
                    |r| CoordinationMsg::LaunchedBy {
                        session_id: session.session_id.clone(),
                        reply: r,
                    },
                    None,
                )
                .await
                .ok()
                .flatten();
                if launched_by.as_deref() != Some(claims.session_id.as_str()) {
                    return Err(DaemonError::PermissionDenied(
                        "agents may only cancel sessions they launched".to_owned(),
                    ));
                }
            }
            let live = crate::rpc::session::live_session(&self.ctx, &session.session_id).await?;
            if request.stop {
                let supervisor = self.ctx.sessions()?;
                let timeout = self.ctx.tunables.shutdown_grace + Duration::from_secs(30);
                call(
                    &supervisor,
                    |r| crate::actors::session_supervisor::SessionSupervisorMsg::Stop {
                        session_id: session.session_id.clone(),
                        force_kill: true,
                        cleanup_worktree: false,
                        reply: r,
                    },
                    Some(timeout),
                )
                .await?;
            } else {
                call(&live, |r| SessionMsg::CancelPrompt { reply: r }, None).await?;
            }
            let refreshed = self
                .ctx
                .sqlite
                .get_session(&session.session_id)
                .await?
                .unwrap_or(session);
            Ok(managed_summary(&refreshed, None))
        }
        .await;
        rpc(result)
    }
}
