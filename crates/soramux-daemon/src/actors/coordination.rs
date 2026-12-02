//! `CoordinationActor`: the human-in-the-loop inbox (asks), inter-session messages,
//! delegation and task reports (docs/standards/agent-prompt-template.md).
//!
//! - Every ask (agent question, ACP permission) is persisted, then announced with
//!   `DaemonEvent.ask_created`; the session `WAITING_ASK` transition is owned by the session.
//! - A blocking `AskHuman` parks a `oneshot` here; `ResolveAsk` wakes it, so `soramux ask
//!   --blocking` gets its answer without polling.
//! - Resolving an `ASK_KIND_PERMISSION` ask forwards the decision to the owning
//!   `SessionActor`, which answers the pending ACP `session/request_permission`.
//!
//! Calls into `SessionActor` are fire-and-forget: the session casts `RegisterAsk` here, so a
//! synchronous call in either direction could deadlock.

use std::collections::HashMap;
use std::time::Duration;

use buffa::{EnumValue, MessageField};
use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::agent::{ProviderId, builtin_provider_id};
use soramux_core::ids::{AskId, MessageId, ReportId};
use soramux_core::proto::{
    AgentMessage, AgentProvider, AskHumanRequest, AskKind, AskRequest, AskResolution,
    CreateSessionRequest, DelegateTaskRequest, DelegateTaskResponse, ReportTaskStatusRequest,
    ResolveAskRequest, Session, TaskReport,
};
use soramux_core::storage::{
    AskStore as _, MessageStore as _, SessionStore as _, TaskReportStore as _,
};
use soramux_runtime::acp::AcpPermissionDecision;
use tokio::sync::oneshot;

use crate::actors::session::SessionMsg;
use crate::actors::session_supervisor::SessionSupervisorMsg;
use crate::context::{SharedCtx, call, call_infallible, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Valid `ReportTaskStatus.state` values.
pub const TASK_STATES: [&str; 4] = ["progress", "done", "blocked", "failed"];
/// Maximum `ListMessages.limit`.
pub const MAX_MESSAGE_LIMIT: u32 = 1_000;
/// Default `ListMessages.limit`.
pub const DEFAULT_MESSAGE_LIMIT: u32 = 100;

/// Messages accepted by [`CoordinationActor`].
#[derive(Debug)]
pub enum CoordinationMsg {
    /// Post a question to the human inbox.
    AskHuman {
        /// The request (`session_id` already scoped by the RPC layer).
        request: AskHumanRequest,
        /// Woken with the resolution when the ask is blocking.
        waiter: Option<oneshot::Sender<AskResolution>>,
        /// Reply with the stored ask.
        reply: RpcReplyPort<DaemonResult<AskRequest>>,
    },
    /// Persist and announce an ask created by a `SessionActor` (ACP permission).
    RegisterAsk {
        /// The fully-formed ask.
        ask: AskRequest,
    },
    /// Resolve an ask (human client side).
    Resolve {
        /// The request.
        request: ResolveAskRequest,
        /// Reply with the resolution.
        reply: RpcReplyPort<DaemonResult<AskResolution>>,
    },
    /// Record a resolution decided inside the daemon (e.g. a cancelled turn) without routing
    /// it back to the session.
    MarkResolved {
        /// Ask id.
        ask_id: String,
        /// Whether it was cancelled.
        cancelled: bool,
        /// Who resolved it.
        resolved_by: String,
    },
    /// Unresolved asks.
    ListPending {
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<AskRequest>>>,
    },
    /// Post an inter-session message.
    SendMessage {
        /// Sender cluster when a paired peer relays the message (`None`: this cluster).
        from_cluster_id: Option<String>,
        /// Sender session id (scoped by the RPC layer; may be empty for operators).
        from_session_id: String,
        /// Recipient session id.
        to_session_id: String,
        /// Body.
        body: String,
        /// Artifact paths.
        artifact_paths: Vec<String>,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<AgentMessage>>,
    },
    /// Recent messages for a session.
    ListMessages {
        /// Session id.
        session_id: String,
        /// Limit (`0` = default).
        limit: u32,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<Vec<AgentMessage>>>,
    },
    /// Spawn a child session.
    Delegate {
        /// The request (`parent_session_id` scoped by the RPC layer).
        request: DelegateTaskRequest,
        /// The calling peer's cluster id when another cluster delegates here: the parent
        /// session then lives on that cluster, not in this daemon's store.
        parent_cluster_id: Option<String>,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<DelegateTaskResponse>>,
    },
    /// Persist and announce a task report.
    ReportTask {
        /// The request (`session_id` scoped by the RPC layer).
        request: ReportTaskStatusRequest,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<TaskReport>>,
    },
}

/// The coordination actor.
#[derive(Debug)]
pub struct CoordinationActor;

/// Actor state.
#[derive(Debug)]
pub struct CoordinationState {
    ctx: SharedCtx,
    waiters: HashMap<String, Vec<oneshot::Sender<AskResolution>>>,
}

async fn require_session(ctx: &SharedCtx, session_id: &str) -> DaemonResult<()> {
    if session_id.is_empty() {
        return Err(DaemonError::invalid("session_id is required"));
    }
    ctx.sqlite
        .get_session(session_id)
        .await?
        .map(|_| ())
        .ok_or_else(|| DaemonError::not_found(format!("session `{session_id}` not found")))
}

impl CoordinationState {
    async fn ask_human(&mut self, request: AskHumanRequest) -> DaemonResult<AskRequest> {
        if request.question.trim().is_empty() {
            return Err(DaemonError::invalid("question is required"));
        }
        require_session(&self.ctx, &request.session_id).await?;
        let ask = AskRequest {
            ask_id: AskId::new().to_string(),
            cluster_id: self.ctx.cluster.cluster_id.clone(),
            session_id: request.session_id,
            question: request.question,
            suggested_options: request.suggested_options,
            created_unix_ms: now_ms(),
            resolved: false,
            kind: AskKind::ASK_KIND_QUESTION.into(),
            ..Default::default()
        };
        self.ctx.sqlite.insert_ask(&ask, request.blocking).await?;
        self.ctx.publish(ask.clone().into());
        Ok(ask)
    }

    async fn resolve(&mut self, request: ResolveAskRequest) -> DaemonResult<AskResolution> {
        let ask = self
            .ctx
            .sqlite
            .get_ask(&request.ask_id)
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("ask `{}` not found", request.ask_id)))?;
        if ask.resolved {
            return Err(DaemonError::precondition("ask is already resolved"));
        }
        let kind = ask.kind.as_known().unwrap_or(AskKind::ASK_KIND_QUESTION);
        let permission = if kind == AskKind::ASK_KIND_PERMISSION {
            Some(if request.cancelled {
                AcpPermissionDecision::Cancelled
            } else if ask
                .options
                .iter()
                .any(|o| o.option_id == request.selected_option_id)
            {
                AcpPermissionDecision::Selected(request.selected_option_id.clone())
            } else {
                return Err(DaemonError::invalid(
                    "selected_option_id must be one of the ask's options (or set cancelled)",
                ));
            })
        } else {
            None
        };
        let resolved_by = if request.resolved_by_client.is_empty() {
            "operator".to_owned()
        } else {
            request.resolved_by_client.clone()
        };
        let resolution = self
            .ctx
            .sqlite
            .resolve_ask(
                &ask.ask_id,
                &request.answer,
                &request.selected_option_id,
                request.cancelled,
                &resolved_by,
                now_ms(),
            )
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("ask `{}` not found", ask.ask_id)))?;
        // Record and announce first, then unblock the agent: `ask_resolved` always precedes
        // anything the agent does with the decision.
        self.announce(resolution.clone());
        if let Some(decision) = permission {
            self.route_permission(&ask, decision).await;
        }
        Ok(resolution)
    }

    /// Forwards a permission decision to the owning session (fire-and-forget).
    async fn route_permission(&self, ask: &AskRequest, decision: AcpPermissionDecision) {
        let session = match self.ctx.sessions() {
            Ok(sup) => call_infallible(
                &sup,
                |r| SessionSupervisorMsg::Lookup {
                    session_id: ask.session_id.clone(),
                    reply: r,
                },
                Some(Duration::from_secs(10)),
            )
            .await
            .ok()
            .flatten(),
            Err(_) => None,
        };
        let Some(session) = session else {
            tracing::warn!(ask_id = %ask.ask_id, session_id = %ask.session_id, "permission ask resolved for a session that is no longer running");
            return;
        };
        if session
            .send_message(SessionMsg::ResolvePermission {
                ask_id: ask.ask_id.clone(),
                decision,
            })
            .is_err()
        {
            tracing::warn!(ask_id = %ask.ask_id, "session stopped before the permission decision arrived");
        }
    }

    fn announce(&mut self, resolution: AskResolution) {
        if let Some(waiters) = self.waiters.remove(&resolution.ask_id) {
            for waiter in waiters {
                // The blocking caller may have disconnected; nothing else to do.
                let _ = waiter.send(resolution.clone());
            }
        }
        self.ctx.publish(resolution.into());
    }

    async fn send_message(
        &self,
        from_cluster_id: Option<String>,
        from_session_id: String,
        to_session_id: String,
        body: String,
        artifact_paths: Vec<String>,
    ) -> DaemonResult<AgentMessage> {
        if body.is_empty() {
            return Err(DaemonError::invalid("body is required"));
        }
        require_session(&self.ctx, &to_session_id).await?;
        let cluster = self.ctx.cluster.cluster_id.clone();
        let message = AgentMessage {
            message_id: MessageId::new().to_string(),
            from_cluster_id: from_cluster_id.unwrap_or_else(|| cluster.clone()),
            from_session_id,
            to_cluster_id: cluster,
            to_session_id,
            body,
            artifact_paths,
            unix_ms: now_ms(),
            ..Default::default()
        };
        self.ctx.sqlite.insert_message(&message).await?;
        self.ctx.publish(message.clone().into());
        Ok(message)
    }

    async fn report_task(&self, request: ReportTaskStatusRequest) -> DaemonResult<TaskReport> {
        if !TASK_STATES.contains(&request.state.as_str()) {
            return Err(DaemonError::invalid(format!(
                "state must be one of {TASK_STATES:?}"
            )));
        }
        require_session(&self.ctx, &request.session_id).await?;
        let report = TaskReport {
            report_id: ReportId::new().to_string(),
            cluster_id: self.ctx.cluster.cluster_id.clone(),
            session_id: request.session_id,
            state: request.state,
            summary: request.summary,
            artifact_paths: request.artifact_paths,
            unix_ms: now_ms(),
            ..Default::default()
        };
        self.ctx.sqlite.insert_task_report(&report).await?;
        self.ctx.publish(report.clone().into());
        Ok(report)
    }
}

/// Resolves the canonical `provider_id` from an explicit `provider_id` string and wire
/// `AgentProvider` enum (ADR 0010 §6).
#[must_use]
pub fn effective_provider_id(provider_id: &str, provider: EnumValue<AgentProvider>) -> String {
    let trimmed = provider_id.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    provider
        .as_known()
        .and_then(builtin_provider_id)
        .unwrap_or_default()
        .to_owned()
}

/// Applies ADR 0010 §6 provider inheritance to a `DelegateTaskRequest` before forwarding it to a
/// remote peer cluster: inherits `parent`'s `provider_id` / `provider` only when the request
/// specifies neither, and never overrides an explicit `request.provider_id` with `parent.provider`.
pub fn apply_remote_delegation_inheritance(parent: &Session, request: &mut DelegateTaskRequest) {
    let req_pid = request.provider_id.trim().to_owned();
    if !req_pid.is_empty() {
        if matches!(
            request.provider.as_known(),
            None | Some(AgentProvider::AGENT_PROVIDER_UNSPECIFIED)
        ) && let Ok(parsed) = ProviderId::parse(&req_pid)
        {
            request.provider = parsed.agent_provider().into();
        }
        request.provider_id = req_pid;
        return;
    }
    if matches!(
        request.provider.as_known(),
        None | Some(AgentProvider::AGENT_PROVIDER_UNSPECIFIED)
    ) {
        request.provider = parent.provider;
        request.provider_id = effective_provider_id(&parent.provider_id, parent.provider);
    } else if let Some(p) = request.provider.as_known()
        && let Some(id) = builtin_provider_id(p)
    {
        request.provider_id = id.to_owned();
    }
}

/// Builds the child `CreateSessionRequest` for a delegation whose parent lives on another
/// cluster: nothing can be inherited, and the child is not linked to a local parent row.
fn remote_child(
    parent_cluster_id: &str,
    request: DelegateTaskRequest,
) -> DaemonResult<CreateSessionRequest> {
    let req_pid = request.provider_id.trim().to_owned();
    let has_provider = !matches!(
        request.provider.as_known(),
        None | Some(AgentProvider::AGENT_PROVIDER_UNSPECIFIED)
    );
    if req_pid.is_empty() && !has_provider {
        return Err(DaemonError::invalid(
            "provider or provider_id is required when the parent session lives on another cluster",
        ));
    }
    let provider = if !req_pid.is_empty() {
        if has_provider {
            request.provider
        } else {
            ProviderId::parse(&req_pid)
                .map_or(AgentProvider::AGENT_PROVIDER_CUSTOM, |p| p.agent_provider())
                .into()
        }
    } else {
        request.provider
    };
    let provider_id = if !req_pid.is_empty() {
        req_pid
    } else {
        effective_provider_id("", provider)
    };
    Ok(CreateSessionRequest {
        title: format!(
            "delegated from {parent_cluster_id}/{}: {}",
            request.parent_session_id,
            request.prompt.chars().take(40).collect::<String>()
        ),
        provider,
        provider_id,
        profile_id: request.profile_id,
        runtime_kind: request.runtime_kind,
        project_id: request.project_id,
        create_worktree: request.create_worktree,
        initial_prompt: request.prompt,
        inject_orchestrator_prompt: true,
        ..Default::default()
    })
}

/// Builds the child `CreateSessionRequest` for a delegation, inheriting from the parent.
async fn delegate(
    ctx: SharedCtx,
    request: DelegateTaskRequest,
    parent_cluster_id: Option<String>,
) -> DaemonResult<DelegateTaskResponse> {
    if request.prompt.trim().is_empty() {
        return Err(DaemonError::invalid("prompt is required"));
    }
    let parent = ctx.sqlite.get_session(&request.parent_session_id).await?;
    let create = match (parent, parent_cluster_id) {
        (Some(parent), _) => local_child(parent, request),
        (None, Some(origin)) => remote_child(&origin, request)?,
        (None, None) => {
            return Err(DaemonError::not_found(format!(
                "parent session `{}` not found",
                request.parent_session_id
            )));
        }
    };
    let supervisor = ctx.sessions()?;
    let timeout = ctx.tunables.agent_start_timeout + Duration::from_secs(30);
    let child = call(
        &supervisor,
        |r| SessionSupervisorMsg::Create {
            request: Box::new(create),
            reply: r,
        },
        Some(timeout),
    )
    .await?;
    Ok(DelegateTaskResponse {
        child_session_id: child.session_id,
        target_cluster_id: ctx.cluster.cluster_id.clone(),
        ..Default::default()
    })
}

/// Builds the child `CreateSessionRequest` for a local delegation, inheriting from the parent
/// according to ADR 0010 §6:
///
/// 1. Effective child agent: `request.provider_id` if set; else `request.provider` if set; else
///    the parent's `provider_id` / `provider`. A non-empty `request.provider_id` is never
///    overridden by `parent.provider`.
/// 2. The parent's `profile_id` is inherited only when the effective child `provider_id` equals
///    the parent's.
fn local_child(parent: Session, request: DelegateTaskRequest) -> CreateSessionRequest {
    let parent_pid = effective_provider_id(&parent.provider_id, parent.provider);
    let req_pid = request.provider_id.trim();

    let (provider, provider_id) = if !req_pid.is_empty() {
        let wire_provider = ProviderId::parse(req_pid)
            .map_or(AgentProvider::AGENT_PROVIDER_CUSTOM, |p| p.agent_provider())
            .into();
        (wire_provider, req_pid.to_owned())
    } else if let Some(p) = request
        .provider
        .as_known()
        .filter(|p| *p != AgentProvider::AGENT_PROVIDER_UNSPECIFIED)
    {
        (
            p.into(),
            builtin_provider_id(p).unwrap_or_default().to_owned(),
        )
    } else {
        (parent.provider, parent_pid.clone())
    };

    let same_agent = if !provider_id.is_empty() || !parent_pid.is_empty() {
        provider_id == parent_pid
    } else {
        provider == parent.provider
    };
    let profile_id = if !request.profile_id.is_empty() {
        request.profile_id.clone()
    } else if same_agent {
        parent.profile_id.clone()
    } else {
        String::new()
    };
    let project_id = if request.project_id.is_empty() {
        parent.project_id.clone()
    } else {
        request.project_id.clone()
    };
    CreateSessionRequest {
        title: format!(
            "delegated: {}",
            request.prompt.chars().take(40).collect::<String>()
        ),
        provider,
        provider_id,
        profile_id,
        runtime_kind: request.runtime_kind,
        project_id,
        create_worktree: request.create_worktree,
        initial_prompt: request.prompt,
        parent_session_id: parent.session_id,
        inject_orchestrator_prompt: true,
        ..Default::default()
    }
}

impl Actor for CoordinationActor {
    type Msg = CoordinationMsg;
    type State = CoordinationState;
    type Arguments = SharedCtx;

    fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        ctx: SharedCtx,
    ) -> impl Future<Output = Result<Self::State, ActorProcessingErr>> + Send {
        std::future::ready(Ok(CoordinationState {
            ctx,
            waiters: HashMap::new(),
        }))
    }

    #[expect(clippy::too_many_lines, reason = "one arm per coordination message")]
    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            CoordinationMsg::AskHuman {
                request,
                waiter,
                reply: port,
            } => {
                let result = state.ask_human(request).await;
                if let (Ok(ask), Some(waiter)) = (&result, waiter) {
                    state
                        .waiters
                        .entry(ask.ask_id.clone())
                        .or_default()
                        .push(waiter);
                }
                reply(port, result);
            }
            CoordinationMsg::RegisterAsk { ask } => {
                match state.ctx.sqlite.insert_ask(&ask, false).await {
                    Ok(()) => state.ctx.publish(ask.into()),
                    Err(error) => {
                        tracing::error!(ask_id = %ask.ask_id, %error, "failed to persist ask");
                    }
                }
            }
            CoordinationMsg::Resolve {
                request,
                reply: port,
            } => {
                reply(port, state.resolve(request).await);
            }
            CoordinationMsg::MarkResolved {
                ask_id,
                cancelled,
                resolved_by,
            } => {
                match state
                    .ctx
                    .sqlite
                    .resolve_ask(&ask_id, "", "", cancelled, &resolved_by, now_ms())
                    .await
                {
                    Ok(Some(resolution)) => state.announce(resolution),
                    Ok(None) => {
                        tracing::debug!(%ask_id, "ask vanished before it was marked resolved");
                    }
                    Err(error) => tracing::error!(%ask_id, %error, "failed to mark ask resolved"),
                }
            }
            CoordinationMsg::ListPending { reply: port } => reply(
                port,
                state
                    .ctx
                    .sqlite
                    .list_pending_asks()
                    .await
                    .map_err(Into::into),
            ),
            CoordinationMsg::SendMessage {
                from_cluster_id,
                from_session_id,
                to_session_id,
                body,
                artifact_paths,
                reply: port,
            } => reply(
                port,
                state
                    .send_message(
                        from_cluster_id,
                        from_session_id,
                        to_session_id,
                        body,
                        artifact_paths,
                    )
                    .await,
            ),
            CoordinationMsg::ListMessages {
                session_id,
                limit,
                reply: port,
            } => {
                let result = async {
                    if limit > MAX_MESSAGE_LIMIT {
                        return Err(DaemonError::OutOfRange(format!(
                            "limit must be at most {MAX_MESSAGE_LIMIT}"
                        )));
                    }
                    require_session(&state.ctx, &session_id).await?;
                    let limit = if limit == 0 {
                        DEFAULT_MESSAGE_LIMIT
                    } else {
                        limit
                    };
                    Ok(state.ctx.sqlite.list_messages(&session_id, limit).await?)
                }
                .await;
                reply(port, result);
            }
            CoordinationMsg::Delegate {
                request,
                parent_cluster_id,
                reply: port,
            } => {
                // Session start-up can take a while; never block the inbox on it.
                let ctx = state.ctx.clone();
                tokio::spawn(async move {
                    reply(port, delegate(ctx, request, parent_cluster_id).await);
                });
            }
            CoordinationMsg::ReportTask {
                request,
                reply: port,
            } => {
                reply(port, state.report_task(request).await);
            }
        }
        Ok(())
    }
}

/// Marks an ask as resolved on the wire type (used when replying to a blocking `AskHuman`).
#[must_use]
pub fn with_resolution(mut ask: AskRequest, resolution: AskResolution) -> AskRequest {
    ask.resolved = true;
    ask.resolution = MessageField::some(resolution);
    ask
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_with(provider: AgentProvider, provider_id: &str, profile_id: &str) -> Session {
        Session {
            session_id: "parent-1".to_owned(),
            provider: provider.into(),
            provider_id: provider_id.to_owned(),
            profile_id: profile_id.to_owned(),
            project_id: "proj-1".to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn local_child_provider_id_precedence_and_profile_inheritance() {
        // Explicit provider_id beats parent.provider and does NOT inherit parent's profile.
        let parent = session_with(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            "claude_code",
            "prof-claude",
        );
        let child = local_child(
            parent.clone(),
            DelegateTaskRequest {
                provider_id: "custom:my-agent".to_owned(),
                prompt: "do work".to_owned(),
                ..Default::default()
            },
        );
        assert_eq!(child.provider_id, "custom:my-agent");
        assert_eq!(child.provider, AgentProvider::AGENT_PROVIDER_CUSTOM);
        assert_eq!(child.profile_id, "");

        // Same provider_id inherits parent's profile (including custom:* -> custom:*).
        let custom_parent = session_with(
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            "custom:alpha",
            "prof-custom-1",
        );
        let inherited = local_child(
            custom_parent.clone(),
            DelegateTaskRequest {
                prompt: "subtask".to_owned(),
                ..Default::default()
            },
        );
        assert_eq!(inherited.provider_id, "custom:alpha");
        assert_eq!(inherited.provider, AgentProvider::AGENT_PROVIDER_CUSTOM);
        assert_eq!(inherited.profile_id, "prof-custom-1");

        // Different custom:* provider_id does NOT inherit parent's CUSTOM profile.
        let sibling_custom = local_child(
            custom_parent,
            DelegateTaskRequest {
                provider_id: "custom:beta".to_owned(),
                prompt: "other custom".to_owned(),
                ..Default::default()
            },
        );
        assert_eq!(sibling_custom.provider_id, "custom:beta");
        assert_eq!(sibling_custom.profile_id, "");

        // Explicit request.provider overrides parent and does not inherit mismatched profile.
        let switched = local_child(
            parent,
            DelegateTaskRequest {
                provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
                prompt: "codex work".to_owned(),
                ..Default::default()
            },
        );
        assert_eq!(switched.provider_id, "codex");
        assert_eq!(switched.provider, AgentProvider::AGENT_PROVIDER_CODEX);
        assert_eq!(switched.profile_id, "");
    }

    #[test]
    fn remote_child_and_remote_inheritance_forward_provider_id() {
        // remote_child accepts provider_id with UNSPECIFIED provider enum.
        let child = remote_child(
            "peer-a",
            DelegateTaskRequest {
                parent_session_id: "p1".to_owned(),
                provider_id: "registry:goose".to_owned(),
                prompt: "remote work".to_owned(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(child.provider_id, "registry:goose");
        assert_eq!(child.provider, AgentProvider::AGENT_PROVIDER_CUSTOM);

        // Missing both provider and provider_id fails.
        assert!(
            remote_child(
                "peer-a",
                DelegateTaskRequest {
                    parent_session_id: "p1".to_owned(),
                    prompt: "remote work".to_owned(),
                    ..Default::default()
                },
            )
            .is_err()
        );

        // apply_remote_delegation_inheritance forwards parent.provider_id when unset...
        let custom_parent = session_with(
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            "registry:goose",
            "prof-1",
        );
        let mut inherited = DelegateTaskRequest {
            prompt: "work".to_owned(),
            ..Default::default()
        };
        apply_remote_delegation_inheritance(&custom_parent, &mut inherited);
        assert_eq!(inherited.provider_id, "registry:goose");
        assert_eq!(inherited.provider, AgentProvider::AGENT_PROVIDER_CUSTOM);

        // ...and never overrides an explicit request.provider_id with parent.provider.
        let claude_parent = session_with(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            "claude_code",
            "prof-c",
        );
        let mut explicit = DelegateTaskRequest {
            provider_id: "custom:reviewer".to_owned(),
            prompt: "review".to_owned(),
            ..Default::default()
        };
        apply_remote_delegation_inheritance(&claude_parent, &mut explicit);
        assert_eq!(explicit.provider_id, "custom:reviewer");
        assert_eq!(explicit.provider, AgentProvider::AGENT_PROVIDER_CUSTOM);
    }
}
