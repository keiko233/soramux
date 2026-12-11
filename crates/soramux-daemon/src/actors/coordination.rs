//! `CoordinationActor`: the human-in-the-loop inbox (asks), inter-session messages,
//! delegation and task reports (docs/standards/agent-prompt-template.md).
//!
//! - Every ask (agent question, ACP permission) is persisted, then announced with
//!   `DaemonEvent.ask_created`; the session `WAITING_ASK` transition is owned by the session.
//! - A blocking `AskHuman` parks a `oneshot` here; `ResolveAsk` wakes it, so `soramux ask
//!   --blocking` gets its answer without polling.
//! - Resolving an `ASK_KIND_PERMISSION` ask forwards the decision to the owning
//!   `SessionActor`, which answers the pending ACP `session/request_permission`.
//! - Delegation validates limits, persists the `delegated_tasks` row (with an idempotency key)
//!   and then starts the child **off-mailbox**: child start-up and `DELEGATE_MODE_WAIT` never
//!   block this actor, so `ReportTaskStatus` / turn-end events cannot deadlock a waiter.
//! - `LaunchSession` tracks `launched_by` **in memory** for Phase 1; it is lost on daemon
//!   restart (top-level sessions keep `parent_session_id = ""`).
//!
//! Calls into `SessionActor` are fire-and-forget: the session casts `RegisterAsk` here, so a
//! synchronous call in either direction could deadlock.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use buffa::{EnumValue, MessageField};
use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::agent::{ProviderId, builtin_provider_id};
use soramux_core::ids::{AskId, MessageId, ReportId, SessionId};
use soramux_core::orchestration::{
    DEFAULT_HOST_RUNTIME_MODE, MAX_CONCURRENT_CHILDREN, MAX_DELEGATION_DEPTH,
    clamp_delegate_wait_ms, is_terminal_work_state, normalize_delegate_role, render_parent_wakeup,
    resolve_child_runtime_mode, resolve_runtime_mode, resolve_task_isolation, should_wake_parent,
    work_state_from_report,
};
use soramux_core::proto::{
    AgentMessage, AgentProvider, AskHumanRequest, AskKind, AskRequest, AskResolution,
    CreateSessionRequest, DelegateMode, DelegateTaskRequest, DelegateTaskResponse, DelegatedTask,
    LaunchSessionRequest, ManagedSessionSummary, ReportTaskStatusRequest, ResolveAskRequest,
    Session, TaskIsolation, TaskReport, TaskWorkState,
};
use soramux_core::storage::{
    AskStore as _, DelegatedTaskStore as _, MessageStore as _, SessionStore as _,
    TaskReportStore as _, TranscriptStore as _,
};
use soramux_runtime::acp::AcpPermissionDecision;
use tokio::sync::oneshot;

use crate::actors::capability::CapabilityRegistryMsg;
use crate::actors::session::SessionMsg;
use crate::actors::session_supervisor::SessionSupervisorMsg;
use crate::context::{SharedCtx, call, call_infallible, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Agent-facing response for an existing or freshly created task.
fn task_response(task: &DelegatedTask, cluster_id: &str) -> DelegateTaskResponse {
    let state = task
        .work_state
        .as_known()
        .unwrap_or(TaskWorkState::TASK_WORK_STATE_UNSPECIFIED);
    DelegateTaskResponse {
        child_session_id: task.child_session_id.clone(),
        target_cluster_id: if task.cluster_id.is_empty() {
            cluster_id.to_owned()
        } else {
            task.cluster_id.clone()
        },
        task_id: task.task_id.clone(),
        work_state: task.work_state,
        summary: task.summary.clone(),
        next_hint: wakeup_hint(Some(state)),
        ..Default::default()
    }
}

fn wakeup_hint(state: Option<TaskWorkState>) -> String {
    match state {
        Some(
            TaskWorkState::TASK_WORK_STATE_RESULT_AVAILABLE
            | TaskWorkState::TASK_WORK_STATE_FAILED
            | TaskWorkState::TASK_WORK_STATE_CANCELLED
            | TaskWorkState::TASK_WORK_STATE_WAITING_ASK,
        ) => "The task reached a wake state; read soramux_task_status for details.".to_owned(),
        _ => "You will be woken automatically when this task finishes; do not poll.".to_owned(),
    }
}

/// Lean managed-session view over a persisted [`Session`].
pub(crate) fn managed_summary(
    session: &Session,
    launched_by: Option<&String>,
) -> ManagedSessionSummary {
    ManagedSessionSummary {
        session_id: session.session_id.clone(),
        cluster_id: session.cluster_id.clone(),
        title: session.title.clone(),
        provider_id: session.provider_id.clone(),
        profile_id: session.profile_id.clone(),
        model_id: session.model_id.clone(),
        reasoning_effort: session.reasoning_effort.clone(),
        project_id: session.project_id.clone(),
        working_dir: session.working_dir.clone(),
        git_branch: session.git_branch.clone(),
        status: session.status,
        parent_session_id: session.parent_session_id.clone(),
        runtime_mode: session.runtime_mode,
        created_unix_ms: session.created_unix_ms,
        updated_unix_ms: session.updated_unix_ms,
        launched_by_session_id: launched_by.cloned().unwrap_or_default(),
        ..Default::default()
    }
}

/// Valid `ReportTaskStatus.state` values.
pub const TASK_STATES: [&str; 4] = ["progress", "done", "blocked", "failed"];
/// Maximum `ListMessages.limit`.
pub const MAX_MESSAGE_LIMIT: u32 = 1_000;
/// Default `ListMessages.limit`.
pub const DEFAULT_MESSAGE_LIMIT: u32 = 100;
/// Persisted placeholder stored in SQLite `asks` and `redb` events for `ASK_KIND_SECRET` (ADR 0017).
pub const REDACTED_SECRET_ANSWER: &str = "[REDACTED]";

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
    /// Persist an ask that the daemon already auto-resolved (`RuntimeMode` auto-approval).
    RegisterResolvedAsk {
        /// The fully-formed ask.
        ask: AskRequest,
        /// The daemon-selected resolution.
        resolution: AskResolution,
    },
    /// Update the delegated task whose child session ended a prompt turn.
    ChildTurnEnded {
        /// Child session id.
        child_session_id: String,
        /// `true` when the turn ended in an error (task maps to `FAILED`).
        failed: bool,
    },
    /// Update the delegated task whose child session stopped or failed outside a turn.
    ChildSessionStopped {
        /// Child session id.
        child_session_id: String,
        /// `true` for `FAILED`, `false` for `CANCELLED`.
        failed: bool,
        /// Human-readable reason recorded as the task summary.
        reason: String,
    },
    /// Internal: the spawned child start-up completed.
    DelegationStarted {
        /// Task id.
        task_id: String,
        /// Cluster hosting the child.
        cluster_id: String,
        /// `true` for `DELEGATE_MODE_WAIT`.
        wait: bool,
        /// Clamped WAIT timeout.
        timeout_ms: u32,
        /// Reply with the delegation response.
        reply: RpcReplyPort<DaemonResult<DelegateTaskResponse>>,
        /// Woken when the task reaches a wake state (WAIT only).
        waiter: Option<oneshot::Receiver<TaskWorkState>>,
    },
    /// Internal: the spawned child start-up failed.
    DelegationFailed {
        /// Task id.
        task_id: String,
        /// Error returned to the caller.
        error: DaemonError,
        /// Reply with the error (after the task row has been marked failed).
        reply: RpcReplyPort<DaemonResult<DelegateTaskResponse>>,
    },
    /// Internal: a WAIT waiter finished (woken or timed out); reply from the latest task row.
    DelegationWaitFinished {
        /// Task id.
        task_id: String,
        /// Wake state when woken; `None` on timeout.
        state: Option<TaskWorkState>,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<DelegateTaskResponse>>,
    },
    /// Launch an independent top-level session (Phase 1 `launched_by` is in-memory).
    LaunchSession {
        /// Calling session id (empty for operators / peers).
        caller_session_id: String,
        /// The request.
        request: LaunchSessionRequest,
        /// Reply with the lean summary.
        reply: RpcReplyPort<DaemonResult<ManagedSessionSummary>>,
    },
    /// Who launched a top-level session (`None` when unknown / not launched through here).
    LaunchedBy {
        /// Target session id.
        session_id: String,
        /// Reply port.
        reply: RpcReplyPort<Option<String>>,
    },
    /// Cancel a delegated task: stop its child and mark it `CANCELLED`.
    CancelTask {
        /// Required parent session for agent callers (`None` = operator, any parent).
        parent_session_id: Option<String>,
        /// Task id.
        task_id: String,
        /// Recorded as the task summary.
        reason: String,
        /// Remove the child's worktree when clean.
        cleanup_worktree: bool,
        /// Reply with the updated task.
        reply: RpcReplyPort<DaemonResult<DelegatedTask>>,
    },
    /// Read a delegated task; optionally mark a terminal result delivered.
    TaskStatus {
        /// Required parent session for agent callers (`None` = operator, any parent).
        parent_session_id: Option<String>,
        /// Task id.
        task_id: String,
        /// Mark a terminal task's result as delivered.
        mark_delivered: bool,
        /// Reply with the task.
        reply: RpcReplyPort<DaemonResult<DelegatedTask>>,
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
    task_waiters: HashMap<String, Vec<oneshot::Sender<TaskWorkState>>>,
    wakeup_locks: HashMap<String, TaskWorkState>,
    launched_by: HashMap<String, String>,
    launch_requests: HashMap<(String, String), String>,
    /// Tasks that already received an explicit `ReportTaskStatus` during the current turn;
    /// the following turn end must not override that report with the transcript fallback.
    reported_tasks: HashSet<String>,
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
        let kind = match request
            .kind
            .as_known()
            .unwrap_or(AskKind::ASK_KIND_UNSPECIFIED)
        {
            AskKind::ASK_KIND_UNSPECIFIED | AskKind::ASK_KIND_QUESTION => {
                AskKind::ASK_KIND_QUESTION
            }
            AskKind::ASK_KIND_SECRET => AskKind::ASK_KIND_SECRET,
            AskKind::ASK_KIND_ELICITATION => AskKind::ASK_KIND_ELICITATION,
            AskKind::ASK_KIND_PERMISSION => {
                return Err(DaemonError::invalid(
                    "ASK_KIND_PERMISSION is reserved for ACP tool permission prompts",
                ));
            }
        };
        let ask = AskRequest {
            ask_id: AskId::new().to_string(),
            cluster_id: self.ctx.cluster.cluster_id.clone(),
            session_id: request.session_id,
            question: request.question,
            suggested_options: if kind == AskKind::ASK_KIND_SECRET {
                Vec::new()
            } else {
                request.suggested_options
            },
            created_unix_ms: now_ms(),
            resolved: false,
            kind: kind.into(),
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
        if kind == AskKind::ASK_KIND_SECRET && !request.cancelled && request.answer.is_empty() {
            return Err(DaemonError::invalid(
                "secret answer must not be empty unless cancelled",
            ));
        }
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
        // ADR 0017 §5.2: NEVER persist raw ASK_KIND_SECRET answers to SQLite or redb.
        let persisted_answer = if kind == AskKind::ASK_KIND_SECRET {
            REDACTED_SECRET_ANSWER
        } else {
            request.answer.as_str()
        };
        let persisted_resolution = self
            .ctx
            .sqlite
            .resolve_ask(
                &ask.ask_id,
                persisted_answer,
                &request.selected_option_id,
                request.cancelled,
                &resolved_by,
                now_ms(),
            )
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("ask `{}` not found", ask.ask_id)))?;

        if kind == AskKind::ASK_KIND_SECRET {
            let in_memory_resolution = AskResolution {
                answer: if request.cancelled {
                    String::new()
                } else {
                    request.answer
                },
                ..persisted_resolution.clone()
            };
            let _ = deliver_to_waiters(
                self.waiters.remove(&persisted_resolution.ask_id),
                &in_memory_resolution,
            );
            self.ctx.publish(persisted_resolution.clone().into());
            return Ok(persisted_resolution);
        }

        // Record and announce first, then unblock the agent: `ask_resolved` always precedes
        // anything the agent does with the decision.
        self.announce(persisted_resolution.clone()).await;
        if let Some(decision) = permission {
            self.route_permission(&ask, decision).await;
        }
        Ok(persisted_resolution)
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

    async fn announce(&mut self, resolution: AskResolution) {
        let delivered = deliver_to_waiters(self.waiters.remove(&resolution.ask_id), &resolution);
        self.ctx.publish(resolution.clone().into());
        if delivered {
            return;
        }
        let ask = match self.ctx.sqlite.get_ask(&resolution.ask_id).await {
            Ok(Some(ask)) => ask,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(ask_id = %resolution.ask_id, %error, "failed to read ask for reactive wakeup");
                return;
            }
        };
        // Only unresolved questions wake the agent; permissions are routed to the session
        // directly, and a resolved permission is either auto-approved or already handled.
        if !matches!(
            ask.kind.as_known().unwrap_or(AskKind::ASK_KIND_QUESTION),
            AskKind::ASK_KIND_QUESTION
        ) {
            return;
        }
        let text = render_ask_wakeup(&ask, &resolution);
        let Ok(supervisor) = self.ctx.sessions() else {
            return;
        };
        let session = call_infallible(
            &supervisor,
            |r| SessionSupervisorMsg::Lookup {
                session_id: ask.session_id.clone(),
                reply: r,
            },
            Some(Duration::from_secs(10)),
        )
        .await
        .ok()
        .flatten();
        let Some(session) = session else {
            tracing::debug!(
                ask_id = %ask.ask_id,
                session_id = %ask.session_id,
                "ask resolved for a session that is no longer running"
            );
            return;
        };
        if session
            .send_message(SessionMsg::AskResolvedWakeup { text })
            .is_err()
        {
            tracing::warn!(
                ask_id = %ask.ask_id,
                "session stopped before the ask wakeup arrived"
            );
        }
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

    /// Creates an independent top-level session (`parent_session_id = ""`).
    ///
    /// `launched_by` keeps the caller in an in-memory map (Phase 1); restarting the daemon loses
    /// the link but never the session.
    #[expect(
        clippy::too_many_lines,
        reason = "linear validation pipeline: inherit, bound the runtime mode, create the session"
    )]
    async fn launch_session(
        &mut self,
        caller_session_id: &str,
        request: LaunchSessionRequest,
    ) -> DaemonResult<ManagedSessionSummary> {
        if request.prompt.trim().is_empty() {
            return Err(DaemonError::invalid("prompt is required"));
        }
        let caller: Option<Session> = if caller_session_id.is_empty() {
            None
        } else {
            Some(
                self.ctx
                    .sqlite
                    .get_session(caller_session_id)
                    .await?
                    .ok_or_else(|| {
                        DaemonError::not_found(format!(
                            "caller session `{caller_session_id}` not found"
                        ))
                    })?,
            )
        };
        let key = caller_session_id.trim().to_owned();
        if !key.is_empty()
            && !request.client_request_id.trim().is_empty()
            && let Some(session_id) = self
                .launch_requests
                .get(&(key.clone(), request.client_request_id.trim().to_owned()))
                .cloned()
            && let Some(existing) = self.ctx.sqlite.get_session(&session_id).await?
        {
            return Ok(managed_summary(
                &existing,
                self.launched_by.get(&session_id),
            ));
        }
        let created = async {
            let project_id = if request.project_id.trim().is_empty() {
                caller
                    .as_ref()
                    .map_or_else(String::new, |c| c.project_id.clone())
            } else {
                request.project_id.clone()
            };
            let provider_id = if request.provider_id.trim().is_empty() {
                caller.as_ref().map_or_else(String::new, |c| {
                    effective_provider_id(&c.provider_id, c.provider)
                })
            } else {
                request.provider_id.trim().to_owned()
            };
            let profile_id = if !request.profile_id.trim().is_empty() {
                request.profile_id.trim().to_owned()
            } else if let Some(caller) = caller.as_ref()
                && effective_provider_id(&caller.provider_id, caller.provider) == provider_id
            {
                caller.profile_id.clone()
            } else {
                String::new()
            };
            let caller_mode = caller.as_ref().map_or(DEFAULT_HOST_RUNTIME_MODE, |c| {
                resolve_runtime_mode(
                    c.runtime_mode
                        .as_known()
                        .unwrap_or(soramux_core::proto::RuntimeMode::RUNTIME_MODE_UNSPECIFIED),
                    DEFAULT_HOST_RUNTIME_MODE,
                )
            });
            let requested_mode = request
                .runtime_mode
                .as_known()
                .unwrap_or(soramux_core::proto::RuntimeMode::RUNTIME_MODE_UNSPECIFIED);
            let runtime_mode =
                resolve_child_runtime_mode(requested_mode, caller_mode).ok_or_else(|| {
                    DaemonError::PermissionDenied(format!(
                        "runtime mode `{}` exceeds the caller ceiling `{}`",
                        soramux_core::orchestration::runtime_mode_slug(requested_mode),
                        soramux_core::orchestration::runtime_mode_slug(caller_mode)
                    ))
                })?;
            let strategy = request.workspace_strategy.trim().to_ascii_lowercase();
            let create_worktree = match strategy.as_str() {
                "" | "current" => false,
                "worktree" => true,
                other => {
                    return Err(DaemonError::invalid(format!(
                        "workspace_strategy `{other}` must be current or worktree"
                    )));
                }
            };
            let interaction = match request.interaction_mode.trim() {
                "" | "inherit" => caller
                    .as_ref()
                    .map_or_else(String::new, |c| c.current_mode_id.clone()),
                "default" | "plan" => request.interaction_mode.trim().to_owned(),
                other => {
                    return Err(DaemonError::invalid(format!(
                        "interaction_mode `{other}` must be inherit, default or plan"
                    )));
                }
            };
            let model_id = if request.model_id.trim().is_empty() {
                caller
                    .as_ref()
                    .map_or_else(String::new, |c| c.model_id.clone())
            } else {
                request.model_id.trim().to_owned()
            };
            let reasoning_effort = if !request.reasoning_effort.trim().is_empty() {
                request.reasoning_effort.trim().to_owned()
            } else if !model_id.is_empty() {
                self.default_effort(&provider_id, &model_id).await?
            } else {
                String::new()
            };
            let title = if request.title.trim().is_empty() {
                format!(
                    "session: {}",
                    request.prompt.chars().take(40).collect::<String>()
                )
            } else {
                request.title.trim().to_owned()
            };
            let mut create = CreateSessionRequest {
                title,
                provider_id,
                profile_id,
                project_id,
                create_worktree,
                initial_prompt: request.prompt,
                inject_orchestrator_prompt: true,
                model_id,
                reasoning_effort,
                runtime_mode: runtime_mode.into(),
                mode_id: interaction,
                ..Default::default()
            };
            if !request.base_branch.trim().is_empty() {
                create.branch_name = request.base_branch.trim().to_owned();
            }
            let supervisor = self.ctx.sessions()?;
            let timeout = self.ctx.tunables.agent_start_timeout + Duration::from_secs(30);
            let session = call(
                &supervisor,
                |r| SessionSupervisorMsg::Create {
                    request: Box::new(create),
                    reply: r,
                },
                Some(timeout),
            )
            .await?;
            Ok::<_, DaemonError>(session)
        }
        .await?;
        if !key.is_empty() {
            self.launched_by
                .insert(created.session_id.clone(), key.clone());
            if !request.client_request_id.trim().is_empty() {
                self.launch_requests.insert(
                    (key, request.client_request_id.trim().to_owned()),
                    created.session_id.clone(),
                );
            }
        }
        Ok(managed_summary(
            &created,
            self.launched_by.get(&created.session_id),
        ))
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

    /// Persists a human Ask; a permission Ask on a delegated child parks its task in
    /// `WAITING_ASK` and wakes the parent.
    async fn register_ask(&mut self, ask: AskRequest) -> DaemonResult<()> {
        self.ctx.sqlite.insert_ask(&ask, false).await?;
        self.ctx.publish(ask.clone().into());
        let kind = ask.kind.as_known().unwrap_or(AskKind::ASK_KIND_QUESTION);
        if kind == AskKind::ASK_KIND_PERMISSION
            && let Some(task) = self
                .ctx
                .sqlite
                .get_delegated_task_by_child(&ask.session_id)
                .await?
        {
            let summary = ask.question.lines().next().unwrap_or_default().to_owned();
            self.update_task(
                &task.task_id,
                TaskWorkState::TASK_WORK_STATE_WAITING_ASK,
                Some(summary),
                None,
            )
            .await?;
        }
        Ok(())
    }

    /// Persists the ask and records a daemon-chosen resolution.
    async fn register_resolved_ask(
        &mut self,
        ask: AskRequest,
        resolution: AskResolution,
    ) -> DaemonResult<()> {
        self.ctx.sqlite.insert_ask(&ask, false).await?;
        let answer = if ask.kind.as_known() == Some(AskKind::ASK_KIND_SECRET) {
            REDACTED_SECRET_ANSWER
        } else {
            resolution.answer.as_str()
        };
        let resolved = self
            .ctx
            .sqlite
            .resolve_ask(
                &ask.ask_id,
                answer,
                &resolution.selected_option_id,
                resolution.cancelled,
                "soramuxd (runtime mode)",
                resolution.resolved_unix_ms,
            )
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("ask `{}` disappeared", ask.ask_id)))?;
        // Announce the request already resolved so inbox UIs never show it as pending.
        self.ctx
            .publish(with_resolution(ask, resolved.clone()).into());
        self.ctx.publish(resolved.into());
        Ok(())
    }

    async fn task_by_id(&self, task_id: &str) -> DaemonResult<DelegatedTask> {
        self.ctx
            .sqlite
            .get_delegated_task(task_id)
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("task `{task_id}` not found")))
    }

    async fn child_depth(&self, session_id: &str) -> DaemonResult<u32> {
        let mut depth = 0u32;
        let mut current = session_id.to_owned();
        let mut seen = HashSet::new();
        while !current.is_empty() {
            if !seen.insert(current.clone()) {
                return Err(DaemonError::precondition(
                    "delegation parent chain contains a cycle",
                ));
            }
            let session = self
                .ctx
                .sqlite
                .get_session(&current)
                .await?
                .ok_or_else(|| {
                    DaemonError::not_found(format!("parent session `{current}` not found"))
                })?;
            current = session.parent_session_id;
            if !current.is_empty() {
                depth = depth.saturating_add(1);
            }
        }
        Ok(depth)
    }

    async fn active_child_count(&self, parent_session_id: &str) -> DaemonResult<u32> {
        let tasks = self
            .ctx
            .sqlite
            .list_delegated_tasks(parent_session_id, false)
            .await?;
        Ok(u32::try_from(tasks.len()).unwrap_or(u32::MAX))
    }

    async fn transcript_excerpt(&self, session_id: &str, max_chars: usize) -> String {
        let page = match self
            .ctx
            .sqlite
            .list_transcript_after(session_id, 0, 1_000)
            .await
        {
            Ok(page) => page,
            Err(error) => {
                tracing::warn!(%session_id, %error, "failed to read transcript excerpt");
                return String::new();
            }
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
            if text.len() >= max_chars {
                break;
            }
            let remaining = max_chars.saturating_sub(text.len());
            let prefix: String = chunk.chars().take(remaining).collect();
            text.insert_str(0, &prefix);
        }
        text.trim().to_owned()
    }

    async fn update_task(
        &mut self,
        task_id: &str,
        state: TaskWorkState,
        summary: Option<String>,
        artifacts: Option<Vec<String>>,
    ) -> DaemonResult<DelegatedTask> {
        let mut task = self.task_by_id(task_id).await?;
        if is_terminal_work_state(
            task.work_state
                .as_known()
                .unwrap_or(TaskWorkState::TASK_WORK_STATE_UNSPECIFIED),
        ) && !is_terminal_work_state(state)
        {
            return Ok(task);
        }
        let now = now_ms();
        let previous = task
            .work_state
            .as_known()
            .unwrap_or(TaskWorkState::TASK_WORK_STATE_UNSPECIFIED);
        task.work_state = state.into();
        if let Some(summary) = summary {
            task.summary = summary;
        }
        if let Some(artifacts) = artifacts {
            task.artifact_paths = artifacts;
        }
        task.updated_unix_ms = now;
        if is_terminal_work_state(state) {
            task.completed_unix_ms = now;
        }
        self.ctx.sqlite.upsert_delegated_task(&task).await?;
        self.ctx.publish(task.clone().into());
        if state != previous {
            self.wake_task_waiters(&task);
            if should_wake_parent(state)
                && self.wakeup_locks.get(&task.task_id).copied() != Some(state)
            {
                self.wakeup_locks.insert(task.task_id.clone(), state);
                self.wake_parent(&task).await;
            }
        }
        Ok(task)
    }

    fn wake_task_waiters(&mut self, task: &DelegatedTask) {
        let Some(waiters) = self.task_waiters.remove(&task.task_id) else {
            return;
        };
        let state = task
            .work_state
            .as_known()
            .unwrap_or(TaskWorkState::TASK_WORK_STATE_UNSPECIFIED);
        for waiter in waiters {
            let _ = waiter.send(state);
        }
    }

    async fn wake_parent(&self, task: &DelegatedTask) {
        let state = task
            .work_state
            .as_known()
            .unwrap_or(TaskWorkState::TASK_WORK_STATE_UNSPECIFIED);
        let text = render_parent_wakeup(
            &task.task_id,
            &task.child_session_id,
            state,
            &task.title,
            &task.summary,
        );
        let Ok(supervisor) = self.ctx.sessions() else {
            return;
        };
        let found = call_infallible(
            &supervisor,
            |r| SessionSupervisorMsg::Lookup {
                session_id: task.parent_session_id.clone(),
                reply: r,
            },
            Some(Duration::from_secs(10)),
        )
        .await;
        let Ok(Some(parent)) = found else {
            return;
        };
        if parent
            .send_message(SessionMsg::ChildTaskUpdate { text })
            .is_err()
        {
            tracing::warn!(parent = %task.parent_session_id, "parent session stopped before child-task wakeup");
        }
    }

    /// Resolves the target model's default effort for cross-provider/model delegation.
    async fn default_effort(&self, provider_id: &str, model_id: &str) -> DaemonResult<String> {
        if model_id.is_empty() || provider_id.is_empty() {
            return Ok(String::new());
        }
        let registry = self.ctx.capabilities()?;
        let agents = call(
            &registry,
            |r| CapabilityRegistryMsg::Get {
                provider: None,
                provider_id: Some(provider_id.to_owned()),
                profile_id: None,
                reply: r,
            },
            None,
        )
        .await?;
        Ok(agents
            .iter()
            .flat_map(|agent| agent.models.iter())
            .find(|model| model.id == model_id)
            .map_or_else(String::new, |model| model.default_effort.clone()))
    }

    /// Validates and registers a delegation, then starts the child off-mailbox.
    ///
    /// The `DelegatedTask` row is persisted (and WAIT waiters registered) before the spawn so
    /// child events can find it; the reply is sent from [`Self::finish_delegation`] once the
    /// child is up and, for `DELEGATE_MODE_WAIT`, once it reaches a wake state or times out.
    #[expect(
        clippy::too_many_lines,
        reason = "delegation validation, task row, spawn and reply in one ordered pipeline"
    )]
    async fn delegate(
        &mut self,
        request: DelegateTaskRequest,
        parent_cluster_id: Option<String>,
        reply: RpcReplyPort<DaemonResult<DelegateTaskResponse>>,
    ) {
        if request.prompt.trim().is_empty() {
            reply
                .send(Err(DaemonError::invalid("prompt is required")))
                .ok();
            return;
        }
        let parent = match self
            .ctx
            .sqlite
            .get_session(&request.parent_session_id)
            .await
        {
            Ok(Some(parent)) => parent,
            Ok(None) => {
                let result = match parent_cluster_id {
                    Some(origin) => self.delegate_remote_child(origin, request).await,
                    None => Err(DaemonError::not_found(format!(
                        "parent session `{}` not found",
                        request.parent_session_id
                    ))),
                };
                reply.send(result).ok();
                return;
            }
            Err(error) => {
                reply.send(Err(error.into())).ok();
                return;
            }
        };
        let idempotent = if request.client_request_id.trim().is_empty() {
            None
        } else {
            match self
                .ctx
                .sqlite
                .get_delegated_task_by_client_request(
                    &parent.session_id,
                    request.client_request_id.trim(),
                )
                .await
            {
                Ok(existing) => existing,
                Err(error) => {
                    reply.send(Err(error.into())).ok();
                    return;
                }
            }
        };
        if let Some(existing) = idempotent {
            reply
                .send(Ok(task_response(&existing, &self.ctx.cluster.cluster_id)))
                .ok();
            return;
        }
        let checked: DaemonResult<()> = async {
            let depth = self.child_depth(&parent.session_id).await?;
            if depth >= MAX_DELEGATION_DEPTH {
                return Err(DaemonError::ResourceExhausted(format!(
                    "delegation depth {depth} reached max_depth {MAX_DELEGATION_DEPTH}",
                )));
            }
            let active = self.active_child_count(&parent.session_id).await?;
            if active >= MAX_CONCURRENT_CHILDREN {
                return Err(DaemonError::FailedPrecondition(format!(
                    "parent `{}` already has {active} non-terminal children (max {MAX_CONCURRENT_CHILDREN})",
                    parent.session_id
                )));
            }
            Ok(())
        }
        .await;
        if let Err(error) = checked {
            reply.send(Err(error)).ok();
            return;
        }
        let prepared = async {
            let role = normalize_delegate_role(&request.role)
                .ok_or_else(|| DaemonError::invalid(format!("unknown role `{}`", request.role)))?;
            let isolation = resolve_task_isolation(
                request.isolation.as_known().unwrap_or_default(),
                request.create_worktree,
            );
            let parent_mode = parent
                .runtime_mode
                .as_known()
                .unwrap_or(soramux_core::proto::RuntimeMode::RUNTIME_MODE_UNSPECIFIED);
            let runtime_mode = resolve_child_runtime_mode(
                request
                    .runtime_mode
                    .as_known()
                    .unwrap_or(soramux_core::proto::RuntimeMode::RUNTIME_MODE_UNSPECIFIED),
                parent_mode,
            )
            .ok_or_else(|| {
                DaemonError::PermissionDenied(format!(
                    "child runtime mode exceeds parent ceiling ({parent_mode:?})",
                ))
            })?;
            let interaction_mode = match request.interaction_mode.trim() {
                "" | "inherit" => String::new(),
                "default" | "plan" => request.interaction_mode.trim().to_owned(),
                other => {
                    return Err(DaemonError::invalid(format!(
                        "interaction_mode `{other}` must be inherit, default or plan",
                    )));
                }
            };
            let (_, target_provider_id) = child_target(&parent, &request);
            let mut reasoning_effort = request.reasoning_effort.trim().to_owned();
            if reasoning_effort.is_empty() && request.model_id.trim() != parent.model_id {
                reasoning_effort = self
                    .default_effort(&target_provider_id, request.model_id.trim())
                    .await?;
            }
            Ok::<_, DaemonError>((
                role,
                isolation,
                runtime_mode,
                interaction_mode,
                target_provider_id,
                reasoning_effort,
            ))
        }
        .await;
        let (role, isolation, runtime_mode, interaction_mode, target_provider_id, reasoning_effort) =
            match prepared {
                Ok(prepared) => prepared,
                Err(error) => {
                    reply.send(Err(error)).ok();
                    return;
                }
            };
        let task_id = uuid::Uuid::now_v7().to_string();
        let child_session_id = SessionId::new().to_string();
        let title = if request.title.trim().is_empty() {
            format!(
                "delegated: {}",
                request.prompt.chars().take(40).collect::<String>()
            )
        } else {
            request.title.trim().to_owned()
        };
        let now = now_ms();
        let task = DelegatedTask {
            task_id: task_id.clone(),
            cluster_id: self.ctx.cluster.cluster_id.clone(),
            parent_session_id: parent.session_id.clone(),
            child_session_id: child_session_id.clone(),
            client_request_id: request.client_request_id.trim().to_owned(),
            role: role.to_owned(),
            title: title.clone(),
            isolation: isolation.into(),
            work_state: TaskWorkState::TASK_WORK_STATE_WORKING.into(),
            provider_id: target_provider_id,
            model_id: request.model_id.trim().to_owned(),
            reasoning_effort: reasoning_effort.clone(),
            created_unix_ms: now,
            updated_unix_ms: now,
            ..Default::default()
        };
        if let Err(error) = self.ctx.sqlite.upsert_delegated_task(&task).await {
            reply.send(Err(error.into())).ok();
            return;
        }
        self.ctx.publish(task.clone().into());
        let wait = request.mode.as_known() == Some(DelegateMode::DELEGATE_MODE_WAIT);
        let rx = if wait {
            let (tx, rx) = oneshot::channel();
            self.task_waiters
                .entry(task.task_id.clone())
                .or_default()
                .push(tx);
            Some(rx)
        } else {
            None
        };
        let shared =
            (isolation == TaskIsolation::TASK_ISOLATION_SHARED).then(|| parent.working_dir.clone());
        let mut child_request = request.clone();
        // The request is unchanged unless the daemon resolved the target model's default effort.
        child_request.reasoning_effort.clone_from(&reasoning_effort);
        let create = local_child(
            parent.clone(),
            child_request,
            isolation,
            &interaction_mode,
            runtime_mode,
        );
        let coordination = self.ctx.coordination().ok();
        let supervisor = self.ctx.sessions().ok();
        let timeout = self.ctx.tunables.agent_start_timeout + Duration::from_secs(30);
        let parent_session_id = parent.session_id.clone();
        tokio::spawn(async move {
            let started = match supervisor {
                Some(supervisor) => {
                    call(
                        &supervisor,
                        |r| SessionSupervisorMsg::CreateChild {
                            request: Box::new(create),
                            parent_session_id,
                            child_session_id: child_session_id.clone(),
                            shared_working_dir: shared,
                            reply: r,
                        },
                        Some(timeout),
                    )
                    .await
                }
                None => Err(DaemonError::unavailable(
                    "session supervisor is unavailable",
                )),
            };
            let Some(coordination) = coordination else {
                let message = "coordination actor is unavailable".to_owned();
                reply
                    .send(Err(DaemonError::unavailable(message.clone())))
                    .ok();
                return;
            };
            match started {
                Ok(child) => {
                    coordination
                        .send_message(CoordinationMsg::DelegationStarted {
                            task_id,
                            cluster_id: child.cluster_id,
                            wait,
                            timeout_ms: clamp_delegate_wait_ms(request.timeout_ms),
                            reply,
                            waiter: rx,
                        })
                        .ok();
                }
                Err(error) => {
                    coordination
                        .send_message(CoordinationMsg::DelegationFailed {
                            task_id,
                            error,
                            reply,
                        })
                        .ok();
                }
            }
        });
    }

    async fn delegate_remote_child(
        &self,
        parent_cluster_id: String,
        request: DelegateTaskRequest,
    ) -> DaemonResult<DelegateTaskResponse> {
        let create = remote_child(&parent_cluster_id, request)?;
        let supervisor = self.ctx.sessions()?;
        let timeout = self.ctx.tunables.agent_start_timeout + Duration::from_secs(30);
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
            target_cluster_id: self.ctx.cluster.cluster_id.clone(),
            ..Default::default()
        })
    }

    /// Handles the child's turn end: an explicit report during the turn wins, otherwise the
    /// transcript's final assistant text becomes the task summary.
    async fn child_turn_ended(&mut self, child_session_id: &str, failed: bool) -> DaemonResult<()> {
        let Some(task) = self
            .ctx
            .sqlite
            .get_delegated_task_by_child(child_session_id)
            .await?
        else {
            return Ok(());
        };
        if self.reported_tasks.remove(&task.task_id) {
            return Ok(());
        }
        let state = task
            .work_state
            .as_known()
            .unwrap_or(TaskWorkState::TASK_WORK_STATE_UNSPECIFIED);
        if is_terminal_work_state(state) {
            return Ok(());
        }
        let summary = self.transcript_excerpt(child_session_id, 2_000).await;
        let state = if failed {
            TaskWorkState::TASK_WORK_STATE_FAILED
        } else {
            TaskWorkState::TASK_WORK_STATE_RESULT_AVAILABLE
        };
        self.update_task(&task.task_id, state, Some(summary), None)
            .await?;
        Ok(())
    }

    /// Terminal update when a child session stops or fails outside a prompt turn.
    async fn child_session_stopped(
        &mut self,
        child_session_id: &str,
        failed: bool,
        reason: &str,
    ) -> DaemonResult<()> {
        let Some(task) = self
            .ctx
            .sqlite
            .get_delegated_task_by_child(child_session_id)
            .await?
        else {
            return Ok(());
        };
        let state = task
            .work_state
            .as_known()
            .unwrap_or(TaskWorkState::TASK_WORK_STATE_UNSPECIFIED);
        if is_terminal_work_state(state) {
            return Ok(());
        }
        let summary = if reason.trim().is_empty() {
            self.transcript_excerpt(child_session_id, 2_000).await
        } else {
            reason.trim().to_owned()
        };
        self.update_task(
            &task.task_id,
            if failed {
                TaskWorkState::TASK_WORK_STATE_FAILED
            } else {
                TaskWorkState::TASK_WORK_STATE_CANCELLED
            },
            Some(summary),
            None,
        )
        .await?;
        Ok(())
    }

    /// Records the child's hosting cluster and resolves the delegation reply.
    async fn delegation_started(
        &mut self,
        task_id: &str,
        cluster_id: &str,
        wait: bool,
        timeout_ms: u32,
        reply: RpcReplyPort<DaemonResult<DelegateTaskResponse>>,
        waiter: Option<oneshot::Receiver<TaskWorkState>>,
    ) {
        let task = match self.task_by_id(task_id).await {
            Ok(mut task) => {
                task.cluster_id = cluster_id.to_owned();
                task.updated_unix_ms = now_ms();
                if let Err(error) = self.ctx.sqlite.upsert_delegated_task(&task).await {
                    reply.send(Err(error.into())).ok();
                    return;
                }
                task
            }
            Err(error) => {
                reply.send(Err(error)).ok();
                return;
            }
        };
        if !wait {
            reply
                .send(Ok(task_response(&task, &self.ctx.cluster.cluster_id)))
                .ok();
            return;
        }
        let Some(waiter) = waiter else {
            reply
                .send(Ok(task_response(&task, &self.ctx.cluster.cluster_id)))
                .ok();
            return;
        };
        let current = task
            .work_state
            .as_known()
            .unwrap_or(TaskWorkState::TASK_WORK_STATE_UNSPECIFIED);
        if is_terminal_work_state(current) || current == TaskWorkState::TASK_WORK_STATE_WAITING_ASK
        {
            reply
                .send(Ok(task_response(&task, &self.ctx.cluster.cluster_id)))
                .ok();
            return;
        }
        // Wait off-mailbox: `ReportTaskStatus` and turn ends must be able to reach this actor.
        let coordination = self.ctx.coordination().ok();
        let task_id = task_id.to_owned();
        tokio::spawn(async move {
            let state = tokio::time::timeout(Duration::from_millis(u64::from(timeout_ms)), waiter)
                .await
                .ok()
                .and_then(Result::ok);
            let Some(coordination) = coordination else {
                reply
                    .send(Err(DaemonError::unavailable(
                        "coordination actor is unavailable",
                    )))
                    .ok();
                return;
            };
            if coordination
                .send_message(CoordinationMsg::DelegationWaitFinished {
                    task_id,
                    state,
                    reply,
                })
                .is_err()
            {
                tracing::warn!("coordination mailbox closed; WAIT reply dropped");
            }
        });
    }

    /// Marks the task failed and returns the start-up error to the caller.
    async fn delegation_failed(
        &mut self,
        task_id: &str,
        error: DaemonError,
        reply: RpcReplyPort<DaemonResult<DelegateTaskResponse>>,
    ) {
        if let Err(update) = self
            .update_task(
                task_id,
                TaskWorkState::TASK_WORK_STATE_FAILED,
                Some(format!("child failed to start: {error}")),
                None,
            )
            .await
        {
            tracing::warn!(%task_id, %update, "failed to mark delegation start-up failure");
        }
        reply.send(Err(error)).ok();
    }

    /// Replies to a WAIT delegation with its latest task row.
    async fn delegation_wait_finished(
        &self,
        task_id: &str,
        wake: Option<TaskWorkState>,
        reply: RpcReplyPort<DaemonResult<DelegateTaskResponse>>,
    ) {
        let result = async {
            let task = self.task_by_id(task_id).await?;
            let mut response = task_response(&task, &self.ctx.cluster.cluster_id);
            if wake.is_none() {
                response.next_hint = wakeup_hint(None);
            }
            Ok(response)
        }
        .await;
        reply.send(result).ok();
    }

    /// Stops a delegated child and marks its task `CANCELLED`.
    async fn cancel_task(
        &mut self,
        parent_session_id: Option<&str>,
        task_id: &str,
        reason: &str,
        cleanup_worktree: bool,
    ) -> DaemonResult<DelegatedTask> {
        let task = self.task_by_id(task_id).await?;
        if let Some(parent) = parent_session_id
            && task.parent_session_id != parent
        {
            return Err(DaemonError::PermissionDenied(
                "the task does not belong to this session".to_owned(),
            ));
        }
        let state = task
            .work_state
            .as_known()
            .unwrap_or(TaskWorkState::TASK_WORK_STATE_UNSPECIFIED);
        if is_terminal_work_state(state) {
            return Ok(task);
        }
        if let Ok(supervisor) = self.ctx.sessions() {
            let result = call(
                &supervisor,
                |r| SessionSupervisorMsg::Stop {
                    session_id: task.child_session_id.clone(),
                    force_kill: true,
                    cleanup_worktree,
                    reply: r,
                },
                Some(Duration::from_secs(30)),
            )
            .await;
            if let Err(error) = result {
                tracing::warn!(task_id = %task.task_id, %error, "failed to stop cancelled child");
            }
        }
        let summary = if reason.trim().is_empty() {
            "cancelled by the parent".to_owned()
        } else {
            reason.trim().to_owned()
        };
        self.update_task(
            task_id,
            TaskWorkState::TASK_WORK_STATE_CANCELLED,
            Some(summary),
            None,
        )
        .await
    }

    /// Reads a delegated task, optionally marking a terminal result delivered.
    async fn task_status(
        &mut self,
        parent_session_id: Option<&str>,
        task_id: &str,
        mark_delivered: bool,
    ) -> DaemonResult<DelegatedTask> {
        let mut task = self.task_by_id(task_id).await?;
        if let Some(parent) = parent_session_id
            && task.parent_session_id != parent
        {
            return Err(DaemonError::PermissionDenied(
                "the task does not belong to this session".to_owned(),
            ));
        }
        let state = task
            .work_state
            .as_known()
            .unwrap_or(TaskWorkState::TASK_WORK_STATE_UNSPECIFIED);
        if mark_delivered && is_terminal_work_state(state) && !task.delivered {
            let now = now_ms();
            if self
                .ctx
                .sqlite
                .mark_delegated_task_delivered(task_id, now)
                .await?
            {
                task.delivered = true;
                task.updated_unix_ms = now;
                self.ctx.publish(task.clone().into());
            }
        }
        Ok(task)
    }

    async fn report_task_and_update(
        &mut self,
        request: ReportTaskStatusRequest,
    ) -> DaemonResult<TaskReport> {
        let state = work_state_from_report(&request.state).ok_or_else(|| {
            DaemonError::invalid(format!("unknown task state `{}`", request.state))
        })?;
        let summary = request.summary.clone();
        let artifacts = request.artifact_paths.clone();
        let report = self.report_task(request).await?;
        if let Some(task) = self
            .ctx
            .sqlite
            .get_delegated_task_by_child(&report.session_id)
            .await?
        {
            // Only a wake state (`done`/`blocked`/`failed`) wins over the turn-end fallback; a
            // `progress` report must still let the turn end mark the result available.
            if should_wake_parent(state) {
                self.reported_tasks.insert(task.task_id.clone());
            }
            self.update_task(&task.task_id, state, Some(summary), Some(artifacts))
                .await?;
        }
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

/// Maximum question length in an `AskResolvedWakeup` (ADR 0015 §4.2.2).
pub const ASK_WAKEUP_QUESTION_CHARS: usize = 500;

/// Sends the resolution to every parked blocking waiter and reports whether at least one live
/// receiver accepted it. `None` (no waiter was ever registered) means the ask was non-blocking,
/// the caller disconnected, or the handler timed out: the resolution is undelivered.
#[must_use]
pub fn deliver_to_waiters(
    waiters: Option<Vec<oneshot::Sender<AskResolution>>>,
    resolution: &AskResolution,
) -> bool {
    let mut delivered = false;
    if let Some(waiters) = waiters {
        for waiter in waiters {
            // A failed send means the blocking caller disconnected or timed out.
            if waiter.send(resolution.clone()).is_ok() {
                delivered = true;
            }
        }
    }
    delivered
}

/// Renders the reactive wakeup text delivered when a question ask resolves without a live
/// blocking waiter: `[human answered ask <ask_id>] Question: <truncated> | Answer: <answer>`
/// (or `Cancelled by human`).
#[must_use]
pub fn render_ask_wakeup(ask: &AskRequest, resolution: &AskResolution) -> String {
    let question = ask.question.trim();
    let question = if question.chars().count() > ASK_WAKEUP_QUESTION_CHARS {
        format!(
            "{}…",
            question
                .chars()
                .take(ASK_WAKEUP_QUESTION_CHARS)
                .collect::<String>()
        )
    } else {
        question.to_owned()
    };
    let outcome = if resolution.cancelled {
        "Cancelled by human".to_owned()
    } else {
        let answer = if resolution.answer.trim().is_empty() {
            resolution.selected_option_id.trim()
        } else {
            resolution.answer.trim()
        };
        format!(
            "Answer: {}",
            if answer.is_empty() {
                "(no answer)"
            } else {
                answer
            }
        )
    };
    format!(
        "[human answered ask {}] Question: {question} | {outcome}",
        ask.ask_id
    )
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
        id.clone_into(&mut request.provider_id);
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
    let provider = if req_pid.is_empty() || has_provider {
        request.provider
    } else {
        ProviderId::parse(&req_pid)
            .map_or(AgentProvider::AGENT_PROVIDER_CUSTOM, |p| p.agent_provider())
            .into()
    };
    let provider_id = if req_pid.is_empty() {
        effective_provider_id("", provider)
    } else {
        req_pid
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

/// Target agent resolved from an explicit `provider_id`, the `provider` enum, or parent
/// inheritance (ADR 0010 §6).
fn child_target(
    parent: &Session,
    request: &DelegateTaskRequest,
) -> (EnumValue<AgentProvider>, String) {
    let parent_pid = effective_provider_id(&parent.provider_id, parent.provider);
    let req_pid = request.provider_id.trim();
    if !req_pid.is_empty() {
        let wire_provider = ProviderId::parse(req_pid)
            .map_or(AgentProvider::AGENT_PROVIDER_CUSTOM, |p| p.agent_provider())
            .into();
        return (wire_provider, req_pid.to_owned());
    }
    if let Some(provider) = request
        .provider
        .as_known()
        .filter(|p| *p != AgentProvider::AGENT_PROVIDER_UNSPECIFIED)
    {
        return (
            provider.into(),
            builtin_provider_id(provider).unwrap_or_default().to_owned(),
        );
    }
    (parent.provider, parent_pid)
}

/// Builds the child `CreateSessionRequest` for a local delegation, inheriting from the parent
/// according to ADR 0010 §6:
///
/// 1. Effective child agent: `request.provider_id` if set; else `request.provider` if set; else
///    the parent's `provider_id` / `provider`. A non-empty `request.provider_id` is never
///    overridden by `parent.provider`.
/// 2. The parent's `profile_id` is inherited only when the effective child `provider_id` equals
///    the parent's.
fn local_child(
    parent: Session,
    request: DelegateTaskRequest,
    isolation: TaskIsolation,
    interaction_mode: &str,
    runtime_mode: soramux_core::proto::RuntimeMode,
) -> CreateSessionRequest {
    let parent_pid = effective_provider_id(&parent.provider_id, parent.provider);
    let (provider, provider_id) = child_target(&parent, &request);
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
    let shared = isolation == TaskIsolation::TASK_ISOLATION_SHARED;
    let mut create = CreateSessionRequest {
        title: if request.title.trim().is_empty() {
            format!(
                "delegated: {}",
                request.prompt.chars().take(40).collect::<String>()
            )
        } else {
            request.title.trim().to_owned()
        },
        provider,
        provider_id,
        profile_id,
        runtime_kind: request.runtime_kind,
        project_id,
        create_worktree: !shared,
        initial_prompt: request.prompt,
        parent_session_id: parent.session_id,
        inject_orchestrator_prompt: true,
        model_id: request.model_id,
        reasoning_effort: request.reasoning_effort,
        runtime_mode: runtime_mode.into(),
        mode_id: interaction_mode.to_owned(),
        ..Default::default()
    };
    if shared && !parent.working_dir.is_empty() {
        create.project_id = parent.project_id;
    }
    create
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
            task_waiters: HashMap::new(),
            wakeup_locks: HashMap::new(),
            launched_by: HashMap::new(),
            launch_requests: HashMap::new(),
            reported_tasks: HashSet::new(),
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
                if let Err(error) = state.register_ask(ask).await {
                    tracing::error!(%error, "failed to persist ask");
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
                let is_secret = state
                    .ctx
                    .sqlite
                    .get_ask(&ask_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|a| a.kind.as_known() == Some(AskKind::ASK_KIND_SECRET));
                let stored_answer = if is_secret {
                    REDACTED_SECRET_ANSWER
                } else {
                    ""
                };
                match state
                    .ctx
                    .sqlite
                    .resolve_ask(
                        &ask_id,
                        stored_answer,
                        "",
                        cancelled,
                        &resolved_by,
                        now_ms(),
                    )
                    .await
                {
                    Ok(Some(resolution)) => state.announce(resolution).await,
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
                state.delegate(request, parent_cluster_id, port).await;
            }
            CoordinationMsg::DelegationStarted {
                task_id,
                cluster_id,
                wait,
                timeout_ms,
                reply: port,
                waiter,
            } => {
                state
                    .delegation_started(&task_id, &cluster_id, wait, timeout_ms, port, waiter)
                    .await;
            }
            CoordinationMsg::DelegationFailed {
                task_id,
                error,
                reply: port,
            } => {
                state.delegation_failed(&task_id, error, port).await;
            }
            CoordinationMsg::DelegationWaitFinished {
                task_id,
                state: wake,
                reply: port,
            } => {
                state.delegation_wait_finished(&task_id, wake, port).await;
            }
            CoordinationMsg::LaunchSession {
                caller_session_id,
                request,
                reply: port,
            } => {
                reply(
                    port,
                    state.launch_session(&caller_session_id, request).await,
                );
            }
            CoordinationMsg::LaunchedBy {
                session_id,
                reply: port,
            } => reply(port, state.launched_by.get(&session_id).cloned()),
            CoordinationMsg::CancelTask {
                parent_session_id,
                task_id,
                reason,
                cleanup_worktree,
                reply: port,
            } => {
                reply(
                    port,
                    state
                        .cancel_task(
                            parent_session_id.as_deref(),
                            &task_id,
                            &reason,
                            cleanup_worktree,
                        )
                        .await,
                );
            }
            CoordinationMsg::TaskStatus {
                parent_session_id,
                task_id,
                mark_delivered,
                reply: port,
            } => {
                reply(
                    port,
                    state
                        .task_status(parent_session_id.as_deref(), &task_id, mark_delivered)
                        .await,
                );
            }
            CoordinationMsg::ChildTurnEnded {
                child_session_id,
                failed,
            } => {
                if let Err(error) = state.child_turn_ended(&child_session_id, failed).await {
                    tracing::warn!(%child_session_id, %error, "failed to update delegated task");
                }
            }
            CoordinationMsg::ChildSessionStopped {
                child_session_id,
                failed,
                reason,
            } => {
                if let Err(error) = state
                    .child_session_stopped(&child_session_id, failed, &reason)
                    .await
                {
                    tracing::warn!(%child_session_id, %error, "failed to update delegated task");
                }
            }
            CoordinationMsg::ReportTask {
                request,
                reply: port,
            } => {
                reply(port, state.report_task_and_update(request).await);
            }
            CoordinationMsg::RegisterResolvedAsk { ask, resolution } => {
                if let Err(error) = state.register_resolved_ask(ask, resolution).await {
                    tracing::warn!(%error, "failed to record auto-approved permission request");
                }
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
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use soramux_core::ids::SessionId;
    use soramux_core::proto::ClusterRef;
    use soramux_core::storage::{ClusterRecord, ClusterStore as _};
    use soramux_runtime::host::HostDriver;
    use soramux_storage::SqliteStore;
    use soramux_transport::{LocalEndpoint, PeerIdentity, SessionTokenAuthority};
    use tokio::sync::watch;
    use tokio_util::sync::CancellationToken;

    use crate::adapter_installer::AdapterInstaller;
    use crate::context::{Ctx, Federation, OciSettings, Tunables};
    use crate::registry::WebPkiRegistryFetcher;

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

    fn stored_session(session_id: &str, parent_session_id: &str) -> Session {
        Session {
            session_id: session_id.to_owned(),
            cluster_id: "local".to_owned(),
            parent_session_id: parent_session_id.to_owned(),
            ..Default::default()
        }
    }

    fn stored_task(
        task_id: &str,
        parent: &str,
        child: &str,
        state: TaskWorkState,
    ) -> DelegatedTask {
        DelegatedTask {
            task_id: task_id.to_owned(),
            cluster_id: "local".to_owned(),
            parent_session_id: parent.to_owned(),
            child_session_id: child.to_owned(),
            work_state: state.into(),
            ..Default::default()
        }
    }

    async fn store_with(dir: &Path, sessions: &[Session]) -> SqliteStore {
        let sqlite = SqliteStore::open(&dir.join("soramux.db")).await.unwrap();
        // Sessions carry a foreign key to their hosting cluster.
        sqlite
            .upsert_cluster(&ClusterRecord {
                cluster_ref: ClusterRef {
                    cluster_id: "local".to_owned(),
                    ..Default::default()
                },
                daemon_version: None,
                created_unix_ms: 0,
                updated_unix_ms: 0,
            })
            .await
            .unwrap();
        for session in sessions {
            sqlite.upsert_session(session, None, None).await.unwrap();
        }
        sqlite
    }

    async fn test_ctx(dir: &Path, sqlite: SqliteStore) -> SharedCtx {
        let hot = soramux_storage::HotStore::open(&dir.join("hot.redb")).unwrap();
        let cluster = ClusterRef {
            cluster_id: "local".to_owned(),
            display_name: "test".to_owned(),
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            ..Default::default()
        };
        sqlite
            .upsert_cluster(&ClusterRecord {
                cluster_ref: cluster.clone(),
                daemon_version: Some("0.1.0".to_owned()),
                created_unix_ms: 1,
                updated_unix_ms: 1,
            })
            .await
            .unwrap();
        let identity = Arc::new(PeerIdentity::load_or_create(dir).unwrap());
        let (_catalog_tx, catalog_rx) = watch::channel(Arc::new(
            soramux_core::agent::AgentCatalog::builtin_default(),
        ));
        Arc::new(Ctx {
            ns: SessionId::new().to_string(),
            cluster,
            data_dir: dir.to_path_buf(),
            browse_roots: Vec::new(),
            home_dir: None,
            endpoint: LocalEndpoint::Unix(dir.join("d.sock")),
            sqlite,
            hot,
            tokens: SessionTokenAuthority::new().unwrap(),
            web_token: None,
            web_no_auth: false,
            driver: HostDriver::new(),
            oci: OciSettings::default(),
            shutdown: CancellationToken::new(),
            tunables: Tunables {
                session_token_ttl: Duration::from_hours(1),
                agent_start_timeout: Duration::from_secs(10),
                mcp_command: None,
                shutdown_grace: Duration::from_secs(5),
            },
            federation: Federation {
                identity,
                pq_policy: soramux_transport::PeerPqPolicy::default(),
                advertise_url: None,
                pairing_token: None,
                probe_interval: Duration::from_secs(30),
            },
            catalog_rx,
            adapter_installer: Arc::new(AdapterInstaller::new(Arc::new(
                WebPkiRegistryFetcher::new().unwrap(),
            ))),
            profile_fs_locks: Mutex::new(HashMap::new()),
        })
    }

    /// Depth walk over persisted parents: top-level = 0, child = 1, grandchild = 2.
    #[tokio::test]
    async fn parent_chain_depth_and_cycle_detection() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite = store_with(
            dir.path(),
            &[
                stored_session("top", ""),
                stored_session("child", "top"),
                stored_session("grandchild", "child"),
            ],
        )
        .await;
        let ctx = test_ctx(dir.path(), sqlite).await;
        let state = CoordinationState {
            ctx,
            waiters: HashMap::new(),
            task_waiters: HashMap::new(),
            wakeup_locks: HashMap::new(),
            launched_by: HashMap::new(),
            launch_requests: HashMap::new(),
            reported_tasks: HashSet::new(),
        };
        assert_eq!(state.child_depth("top").await.unwrap(), 0);
        assert_eq!(state.child_depth("child").await.unwrap(), 1);
        assert_eq!(state.child_depth("grandchild").await.unwrap(), 2);

        // A self-parented row is a cycle, not an infinite walk.
        state
            .ctx
            .sqlite
            .upsert_session(&stored_session("loop", "loop"), None, None)
            .await
            .unwrap();
        let error = state.child_depth("loop").await.unwrap_err();
        assert!(
            matches!(error, DaemonError::FailedPrecondition(_)),
            "{error}"
        );
    }

    /// Only non-terminal children count toward `MAX_CONCURRENT_CHILDREN`.
    #[tokio::test]
    async fn concurrency_limit_counts_non_terminal_children_only() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite = store_with(dir.path(), &[stored_session("top", "")]).await;
        let ctx = test_ctx(dir.path(), sqlite).await;
        ctx.sqlite
            .upsert_delegated_task(&stored_task(
                "t-done",
                "top",
                "c-done",
                TaskWorkState::TASK_WORK_STATE_RESULT_AVAILABLE,
            ))
            .await
            .unwrap();
        for index in 0..MAX_CONCURRENT_CHILDREN {
            ctx.sqlite
                .upsert_delegated_task(&stored_task(
                    &format!("t-{index}"),
                    "top",
                    &format!("c-{index}"),
                    TaskWorkState::TASK_WORK_STATE_WORKING,
                ))
                .await
                .unwrap();
        }
        let state = CoordinationState {
            ctx,
            waiters: HashMap::new(),
            task_waiters: HashMap::new(),
            wakeup_locks: HashMap::new(),
            launched_by: HashMap::new(),
            launch_requests: HashMap::new(),
            reported_tasks: HashSet::new(),
        };
        assert_eq!(
            state.active_child_count("top").await.unwrap(),
            MAX_CONCURRENT_CHILDREN,
            "finished tasks do not count"
        );
    }

    /// Idempotency keys are unique per parent, so a retry finds the existing row.
    #[tokio::test]
    async fn client_request_id_is_unique_per_parent() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite = store_with(
            dir.path(),
            &[stored_session("top", ""), stored_session("other", "")],
        )
        .await;
        let mut task = stored_task(
            "task-1",
            "top",
            "child-1",
            TaskWorkState::TASK_WORK_STATE_WORKING,
        );
        task.client_request_id = "retry-key".to_owned();
        sqlite
            .upsert_delegated_task(&task)
            .await
            .expect("first delegate");
        let found = sqlite
            .get_delegated_task_by_client_request("top", "retry-key")
            .await
            .unwrap()
            .expect("idempotent retry");
        assert_eq!(found.task_id, "task-1");
        assert!(
            sqlite
                .get_delegated_task_by_client_request("other", "retry-key")
                .await
                .unwrap()
                .is_none(),
            "keys are scoped to the parent"
        );
        // Empty keys are never idempotent.
        assert!(
            sqlite
                .get_delegated_task_by_client_request("top", "")
                .await
                .unwrap()
                .is_none()
        );
    }

    fn question_ask(ask_id: &str, question: &str, session_id: &str) -> AskRequest {
        AskRequest {
            ask_id: ask_id.to_owned(),
            cluster_id: "local".to_owned(),
            session_id: session_id.to_owned(),
            question: question.to_owned(),
            kind: AskKind::ASK_KIND_QUESTION.into(),
            created_unix_ms: 1,
            ..Default::default()
        }
    }

    fn ask_resolution(ask_id: &str, answer: &str) -> AskResolution {
        AskResolution {
            ask_id: ask_id.to_owned(),
            answer: answer.to_owned(),
            resolved_unix_ms: 2,
            ..Default::default()
        }
    }

    #[test]
    fn absent_waiter_is_not_delivered() {
        // Non-blocking asks, timed-out handlers, and disconnected clients all leave no
        // receiver: `remove` returns `None` and the resolution must wake the session instead.
        assert!(!deliver_to_waiters(None, &ask_resolution("ask-1", "yes")));
    }

    #[test]
    fn dropped_waiter_is_not_delivered() {
        let (tx, rx) = oneshot::channel();
        drop(rx);
        assert!(!deliver_to_waiters(
            Some(vec![tx]),
            &ask_resolution("ask-1", "yes")
        ));
    }

    #[test]
    fn live_waiter_is_delivered() {
        let (tx, mut rx) = oneshot::channel();
        assert!(deliver_to_waiters(
            Some(vec![tx]),
            &ask_resolution("ask-1", "yes")
        ));
        let resolution = rx.try_recv().expect("resolution delivered");
        assert_eq!(resolution.answer, "yes");
        assert_eq!(resolution.ask_id, "ask-1");
    }

    #[test]
    fn mixed_waiters_are_delivered_when_any_live_receiver_accepts() {
        let (live_tx, mut live_rx) = oneshot::channel();
        let (dead_tx, dead_rx) = oneshot::channel::<AskResolution>();
        drop(dead_rx);
        assert!(deliver_to_waiters(
            Some(vec![dead_tx, live_tx]),
            &ask_resolution("ask-2", "continue")
        ));
        assert!(live_rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn announce_sends_no_wakeup_when_waiter_was_delivered() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite = store_with(dir.path(), &[stored_session("top", "")]).await;
        let ctx = test_ctx(dir.path(), sqlite).await;
        let ask = question_ask("ask-live", "Which branch?", "top");
        ctx.sqlite
            .insert_ask(&ask, false)
            .await
            .expect("persist ask");
        let resolution = ask_resolution("ask-live", "main");
        let mut state = CoordinationState {
            ctx,
            waiters: HashMap::new(),
            task_waiters: HashMap::new(),
            wakeup_locks: HashMap::new(),
            launched_by: HashMap::new(),
            launch_requests: HashMap::new(),
            reported_tasks: HashSet::new(),
        };
        let (tx, mut rx) = oneshot::channel();
        state
            .waiters
            .entry(ask.ask_id.clone())
            .or_default()
            .push(tx);
        state.announce(resolution.clone()).await;
        assert!(rx.try_recv().is_ok());
        // With no live supervisor the wakeup cannot be routed; this test pins delivery to the
        // registered waiter and verifies `announce` does not panic on a missing session.
        assert!(state.waiters.is_empty());
    }

    #[test]
    fn wakeup_text_truncates_and_renders_outcomes() {
        let mut ask = question_ask("ask-3", &"q".repeat(ASK_WAKEUP_QUESTION_CHARS + 20), "top");
        ask.question = "q".repeat(ASK_WAKEUP_QUESTION_CHARS + 20);
        let answered = render_ask_wakeup(&ask, &ask_resolution("ask-3", "main"));
        assert!(answered.starts_with("[human answered ask ask-3] Question: "));
        assert!(answered.contains(" | Answer: main"));
        assert_eq!(
            answered.matches('q').count(),
            ASK_WAKEUP_QUESTION_CHARS,
            "question is truncated to the documented bound plus the ellipsis"
        );
        let cancelled = render_ask_wakeup(
            &ask,
            &AskResolution {
                ask_id: "ask-3".to_owned(),
                cancelled: true,
                resolved_unix_ms: 3,
                ..Default::default()
            },
        );
        assert!(
            cancelled.ends_with("Question: qqq… | Cancelled by human")
                || cancelled.contains("| Cancelled by human")
        );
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
            TaskIsolation::TASK_ISOLATION_WORKTREE,
            "",
            soramux_core::proto::RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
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
            TaskIsolation::TASK_ISOLATION_WORKTREE,
            "",
            soramux_core::proto::RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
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
            TaskIsolation::TASK_ISOLATION_WORKTREE,
            "",
            soramux_core::proto::RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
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
            TaskIsolation::TASK_ISOLATION_WORKTREE,
            "",
            soramux_core::proto::RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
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

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "end-to-end verification across in-memory waiter, SQLite, redb ring, and raw file bytes"
    )]
    async fn secret_ask_delivers_real_secret_in_memory_and_persists_only_redacted_to_sqlite_and_redb()
     {
        use buffa::Message as _;
        use soramux_core::proto::__buffa::oneof::daemon_event::Payload;
        use soramux_core::proto::DaemonEvent;
        use soramux_core::storage::EventLog as _;

        use crate::actors::event_bus::{EventBusActor, EventBusMsg};
        use crate::context::{ActorKind, call};

        let dir = tempfile::tempdir().unwrap();
        let sqlite = store_with(dir.path(), &[stored_session("top", "")]).await;
        let ctx = test_ctx(dir.path(), sqlite).await;

        let (bus, _bus_join) = Actor::spawn(
            Some(ctx.actor_name(ActorKind::EventBus)),
            EventBusActor,
            Arc::clone(&ctx),
        )
        .await
        .unwrap();
        let (coord, _coord_join) = Actor::spawn(
            Some(ctx.actor_name(ActorKind::Coordination)),
            CoordinationActor,
            Arc::clone(&ctx),
        )
        .await
        .unwrap();

        let (secret_tx, secret_rx) = oneshot::channel::<AskResolution>();
        let created = call(
            &coord,
            |r| CoordinationMsg::AskHuman {
                request: AskHumanRequest {
                    session_id: "top".to_owned(),
                    question: "Provide ephemeral STRIPE_SECRET_KEY".to_owned(),
                    blocking: true,
                    kind: AskKind::ASK_KIND_SECRET.into(),
                    ..Default::default()
                },
                waiter: Some(secret_tx),
                reply: r,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(created.kind, AskKind::ASK_KIND_SECRET);

        let sentinel = "sk-live-9942-ephemeral-zero-disk-secret";
        let rpc_resolution = call(
            &coord,
            |r| CoordinationMsg::Resolve {
                request: ResolveAskRequest {
                    ask_id: created.ask_id.clone(),
                    answer: sentinel.to_owned(),
                    resolved_by_client: "web-ui".to_owned(),
                    ..Default::default()
                },
                reply: r,
            },
            None,
        )
        .await
        .unwrap();

        // 1. Caller waiting in memory receives the actual secret value.
        let in_memory = secret_rx.await.expect("in-memory waiter woken");
        assert_eq!(in_memory.answer, sentinel);

        // 2. RPC return value and SQLite row contain ONLY `[REDACTED]`.
        assert_eq!(rpc_resolution.answer, REDACTED_SECRET_ANSWER);
        let stored_ask = ctx
            .sqlite
            .get_ask(&created.ask_id)
            .await
            .unwrap()
            .expect("ask persisted");
        assert!(stored_ask.resolved);
        assert_eq!(stored_ask.resolution.answer, REDACTED_SECRET_ANSWER);

        // 3. Flush EventBus and verify redb event ring records `[REDACTED]`.
        let _latest = call(&bus, |r| EventBusMsg::LatestSeq { reply: r }, None)
            .await
            .unwrap();
        let batch = ctx.hot.replay_after(0, 100).await.unwrap().unwrap();
        let mut saw_resolved = false;
        for (_seq, bytes) in batch {
            let decoded = DaemonEvent::decode_from_slice(&bytes).unwrap();
            if let Some(Payload::AskResolved(res)) = decoded.payload
                && res.ask_id == created.ask_id
            {
                assert_eq!(res.answer, REDACTED_SECRET_ANSWER);
                saw_resolved = true;
            }
        }
        assert!(saw_resolved, "AskResolved event must be recorded in redb");

        coord.stop(None);
        bus.stop(None);
        ctx.sqlite.close().await.unwrap();

        // 4. Raw on-disk byte audit across soramux.db (+ WAL/SHM if present) and hot.redb.
        for file_name in ["soramux.db", "soramux.db-wal", "soramux.db-shm", "hot.redb"] {
            let path = dir.path().join(file_name);
            if let Ok(raw) = tokio::fs::read(&path).await {
                assert!(
                    !raw.windows(sentinel.len())
                        .any(|window| window == sentinel.as_bytes()),
                    "sentinel secret leaked into raw bytes of {file_name}"
                );
            }
        }
    }
}
