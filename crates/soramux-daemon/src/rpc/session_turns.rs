//! Turn checkpoints, persistent prompt queue, session forking, and auxiliary text generation (ADR 0017).

#[path = "session_turns_engine.rs"]
mod session_turns_engine;

use std::path::Path;
use std::time::Duration;

use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use ractor::ActorRef;
use soramux_core::agent::builtin_provider_id;
use soramux_core::ids::SessionId;
use soramux_core::proto::{
    AcpUpdate, AgentProvider, CreateSessionRequest, DeleteQueuedPromptRequest,
    EnqueuePromptRequest, ForkSessionRequest, GenerateSessionTextRequest,
    GenerateSessionTextResponse, GeneratedTextKind, GetPromptQueueRequest, ListCheckpointsRequest,
    ListCheckpointsResponse, PromptDispatchMode, PromptQueueState, RewindSessionRequest,
    RuntimeMode, SendPromptRequest, Session, SessionCheckpoint, SessionStatus,
    SetSessionGoalRequest, UpdateQueuedPromptRequest, WorkspaceInvalidated,
    WorkspaceInvalidationKind,
};
use soramux_core::storage::{
    AskStore as _, SessionStore as _, TaskReportStore as _, TranscriptStore as _,
};

use crate::actors::coordination::CoordinationMsg;
use crate::actors::session::SessionMsg;
use crate::actors::session_supervisor::SessionSupervisorMsg;
use crate::actors::{is_terminal_status, status_of};
use crate::context::{Ctx, SharedCtx, call, call_infallible, now_ms};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::session::SessionRpc;
use crate::rpc::{Caller, rpc};

use self::session_turns_engine::{
    capture_git_snapshot, generate_session_text, make_prompt_excerpt, restore_git_tree,
    seed_worktree_from_tree, synthesize_handoff_summary, transcript_signals_goal_complete,
};

impl Ctx {
    /// Captures and persists a turn checkpoint (`pre_turn` or `post_turn`) for a Git-backed
    /// session workspace, broadcasting `DaemonEvent.checkpoint_created` (`tag = 25`).
    ///
    /// Returns `None` without error when `working_dir` is not a Git repository/worktree.
    #[expect(
        clippy::too_many_arguments,
        reason = "explicit checkpoint phase and optional parent tree/commit OIDs avoid wrapper structs at call sites"
    )]
    pub(crate) async fn capture_turn_checkpoint(
        &self,
        session_id: &str,
        working_dir: &Path,
        phase: &str,
        turn_override: Option<u32>,
        prev_tree_oid: Option<&str>,
        prev_commit_oid: Option<&str>,
        prompt_text: &str,
    ) -> Option<SessionCheckpoint> {
        let turn_number = match turn_override {
            Some(turn) => turn,
            None => match self.sqlite.next_checkpoint_turn_number(session_id).await {
                Ok(turn) => turn,
                Err(error) => {
                    tracing::warn!(%session_id, %error, "failed to read next checkpoint turn number");
                    return None;
                }
            },
        };
        let transcript_index = match self.sqlite.latest_transcript_index(session_id).await {
            Ok(idx) => idx,
            Err(error) => {
                tracing::warn!(%session_id, %error, "failed to read latest transcript index");
                return None;
            }
        };
        let now = now_ms();
        let snapshot = match capture_git_snapshot(
            working_dir,
            session_id,
            turn_number,
            phase,
            prev_tree_oid,
            prev_commit_oid,
            now,
        )
        .await
        {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!(%session_id, %phase, %error, "failed to capture git turn checkpoint");
                return None;
            }
        };
        let checkpoint = SessionCheckpoint {
            checkpoint_id: uuid::Uuid::now_v7().to_string(),
            session_id: session_id.to_owned(),
            turn_number,
            phase: phase.to_owned(),
            tree_oid: snapshot.tree_oid,
            commit_oid: snapshot.commit_oid,
            transcript_index,
            prompt_excerpt: make_prompt_excerpt(prompt_text),
            files_changed: snapshot.files_changed,
            insertions: snapshot.insertions,
            deletions: snapshot.deletions,
            created_unix_ms: now,
            ..Default::default()
        };
        if let Err(error) = self.sqlite.insert_checkpoint(&checkpoint).await {
            tracing::warn!(%session_id, %error, "failed to persist turn checkpoint");
            return None;
        }
        self.publish(checkpoint.clone().into());
        Some(checkpoint)
    }

    /// Evaluates whether an active `/goal` loop was satisfied during the most recent turn via
    /// either `ReportTaskStatus{state: "done"}` or an explicit `[GOAL_COMPLETE]` assistant marker.
    pub(crate) async fn is_session_goal_satisfied(
        &self,
        session_id: &str,
        goal_updated_unix_ms: i64,
    ) -> bool {
        if let Ok(reports) = self.sqlite.list_task_reports(session_id).await
            && reports
                .iter()
                .any(|r| r.unix_ms >= goal_updated_unix_ms && r.state == "done")
        {
            return true;
        }
        let Ok(updates) = load_transcript_up_to(self, session_id, None).await else {
            return false;
        };
        transcript_signals_goal_complete(&updates)
    }
}

async fn lookup_live_actor(ctx: &SharedCtx, session_id: &str) -> Option<ActorRef<SessionMsg>> {
    let supervisor = ctx.sessions().ok()?;
    call_infallible(
        &supervisor,
        |r| SessionSupervisorMsg::Lookup {
            session_id: session_id.to_owned(),
            reply: r,
        },
        None,
    )
    .await
    .ok()
    .flatten()
}

async fn require_hydrated_session(ctx: &SharedCtx, session_id: &str) -> DaemonResult<Session> {
    if session_id.trim().is_empty() {
        return Err(DaemonError::invalid("session_id is required"));
    }
    let mut session = ctx
        .sqlite
        .get_session(session_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("session `{session_id}` not found")))?;
    ctx.sqlite.hydrate_session_turn_meta(&mut session).await?;
    Ok(session)
}

async fn load_transcript_up_to(
    ctx: &Ctx,
    session_id: &str,
    max_index: Option<u64>,
) -> DaemonResult<Vec<AcpUpdate>> {
    let mut all = Vec::new();
    let mut cursor = 0_u64;
    loop {
        let page = ctx
            .sqlite
            .list_transcript_after(session_id, cursor, 1_000)
            .await?;
        for update in page.updates {
            if max_index.is_some_and(|bound| update.index > bound) {
                return Ok(all);
            }
            cursor = update.index;
            all.push(update);
        }
        if !page.has_more {
            break;
        }
    }
    Ok(all)
}

async fn cancel_pending_session_asks(ctx: &SharedCtx, session_id: &str) {
    let Ok(pending) = ctx.sqlite.list_pending_asks().await else {
        return;
    };
    let coordination = ctx.coordination().ok();
    for ask in pending.into_iter().filter(|a| a.session_id == session_id) {
        if let Some(coord) = &coordination {
            let _ = coord.send_message(CoordinationMsg::MarkResolved {
                ask_id: ask.ask_id,
                cancelled: true,
                resolved_by: "soramuxd (session rewind)".to_owned(),
            });
        } else {
            let _ = ctx
                .sqlite
                .resolve_ask(
                    &ask.ask_id,
                    "",
                    "",
                    true,
                    "soramuxd (session rewind)",
                    now_ms(),
                )
                .await;
        }
    }
}

fn effective_source_provider_id(source: &Session) -> String {
    if !source.provider_id.trim().is_empty() {
        return source.provider_id.trim().to_owned();
    }
    let provider = source
        .provider
        .as_known()
        .unwrap_or(AgentProvider::AGENT_PROVIDER_CUSTOM);
    builtin_provider_id(provider).unwrap_or_default().to_owned()
}

impl SessionRpc {
    pub(crate) fn require_operator(ctx: &RequestContext) -> Result<(), ConnectError> {
        match Caller::of(ctx) {
            Caller::Operator | Caller::Peer(_) => Ok(()),
            Caller::Agent(_) | Caller::PairingPeer { .. } => Err(ConnectError::permission_denied(
                "procedure is restricted to operators",
            )),
        }
    }

    async fn list_checkpoints_inner(
        &self,
        request: ListCheckpointsRequest,
    ) -> DaemonResult<ListCheckpointsResponse> {
        let _session = require_hydrated_session(&self.ctx, &request.session_id).await?;
        let checkpoints = self
            .ctx
            .sqlite
            .list_checkpoints(&request.session_id)
            .await?;
        Ok(ListCheckpointsResponse {
            checkpoints,
            ..Default::default()
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "sequential safety-backup, file restore, transcript truncation, actor quiesce, and invalidation steps"
    )]
    async fn rewind_session_inner(&self, request: RewindSessionRequest) -> DaemonResult<Session> {
        if request.checkpoint_id.trim().is_empty() {
            return Err(DaemonError::invalid("checkpoint_id is required"));
        }
        let session = require_hydrated_session(&self.ctx, &request.session_id).await?;
        let target = self
            .ctx
            .sqlite
            .get_checkpoint(&request.session_id, request.checkpoint_id.trim())
            .await?
            .ok_or_else(|| {
                DaemonError::not_found(format!(
                    "checkpoint `{}` not found for session `{}`",
                    request.checkpoint_id, request.session_id
                ))
            })?;

        let working_dir = Path::new(&session.working_dir);
        let now = now_ms();
        let current_turn = self
            .ctx
            .sqlite
            .next_checkpoint_turn_number(&request.session_id)
            .await?
            .saturating_sub(1)
            .max(target.turn_number);
        let current_transcript_idx = self
            .ctx
            .sqlite
            .latest_transcript_index(&request.session_id)
            .await?;

        // 1. Always capture a mandatory `pre_rewind` safety backup checkpoint first.
        let backup_git = capture_git_snapshot(
            working_dir,
            &request.session_id,
            current_turn,
            "pre_rewind",
            None,
            None,
            now,
        )
        .await?;
        if request.restore_files && (backup_git.is_none() || target.tree_oid.trim().is_empty()) {
            return Err(DaemonError::precondition(
                "cannot restore files: session workspace or target checkpoint has no Git snapshot",
            ));
        }
        let pre_rewind = SessionCheckpoint {
            checkpoint_id: uuid::Uuid::now_v7().to_string(),
            session_id: request.session_id.clone(),
            turn_number: current_turn,
            phase: "pre_rewind".to_owned(),
            tree_oid: backup_git
                .as_ref()
                .map_or_else(String::new, |s| s.tree_oid.clone()),
            commit_oid: backup_git
                .as_ref()
                .map_or_else(String::new, |s| s.commit_oid.clone()),
            transcript_index: current_transcript_idx,
            prompt_excerpt: format!("Safety backup before rewind to turn {}", target.turn_number),
            created_unix_ms: now,
            ..Default::default()
        };
        self.ctx.sqlite.insert_checkpoint(&pre_rewind).await?;
        self.ctx.publish(pre_rewind.clone().into());

        // 2. Restore working tree files when requested.
        if request.restore_files {
            restore_git_tree(working_dir, &pre_rewind.tree_oid, &target.tree_oid).await?;
        }

        // 3. Truncate transcript entries and superseded checkpoints after target boundary.
        self.ctx
            .sqlite
            .truncate_session_after_checkpoint(
                &request.session_id,
                target.transcript_index,
                &target.phase,
                target.turn_number,
            )
            .await?;
        cancel_pending_session_asks(&self.ctx, &request.session_id).await;

        // 4. Quiesce live SessionActor and prepare deterministic replay primer if running.
        if let Some(live) = lookup_live_actor(&self.ctx, &request.session_id).await {
            let truncated_updates = load_transcript_up_to(
                &self.ctx,
                &request.session_id,
                Some(target.transcript_index),
            )
            .await?;
            let replay_primer = if truncated_updates.is_empty() {
                Some(
                    "[Session rewound to initial state; disregard turns after this point.]"
                        .to_owned(),
                )
            } else {
                Some(
                    synthesize_handoff_summary(
                        &session,
                        &truncated_updates,
                        &target.checkpoint_id,
                        session.is_side_chat,
                    )
                    .await,
                )
            };
            let _ = call(
                &live,
                |r| SessionMsg::PrepareRewind {
                    target_transcript_index: target.transcript_index,
                    replay_primer,
                    reply: r,
                },
                None,
            )
            .await;
        }

        // 5. Publish workspace invalidation and updated session snapshot.
        self.ctx.publish(
            WorkspaceInvalidated {
                session_id: request.session_id.clone(),
                kinds: vec![
                    WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_GIT_STATUS.into(),
                    WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_FILES.into(),
                    WorkspaceInvalidationKind::WORKSPACE_INVALIDATION_KIND_PR_STATUS.into(),
                ],
                reason: "session_rewound".to_owned(),
                ..Default::default()
            }
            .into(),
        );

        let updated = require_hydrated_session(&self.ctx, &request.session_id).await?;
        self.ctx.publish(updated.clone().into());
        Ok(updated)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "covers STEER, immediate IDLE dispatch, persistent FIFO enqueue, and race-guard drain"
    )]
    async fn enqueue_prompt_inner(
        &self,
        request: EnqueuePromptRequest,
    ) -> DaemonResult<PromptQueueState> {
        let session = require_hydrated_session(&self.ctx, &request.session_id).await?;
        if request.text.trim().is_empty()
            && request.attachment_ids.is_empty()
            && request.resource_paths.is_empty()
        {
            return Err(DaemonError::invalid(
                "one of text, attachment_ids, or resource_paths is required",
            ));
        }

        let mode = request
            .mode
            .as_known()
            .unwrap_or(PromptDispatchMode::PROMPT_DISPATCH_MODE_UNSPECIFIED);

        if is_terminal_status(status_of(&session)) {
            return Err(DaemonError::precondition(
                "cannot dispatch or enqueue prompts on a stopped session",
            ));
        }

        let live = lookup_live_actor(&self.ctx, &request.session_id).await;

        if mode == PromptDispatchMode::PROMPT_DISPATCH_MODE_STEER {
            let actor = live.ok_or_else(|| {
                DaemonError::precondition(format!(
                    "session `{}` is not running",
                    request.session_id
                ))
            })?;
            let send_req = SendPromptRequest {
                session_id: request.session_id.clone(),
                text: request.text,
                attachment_ids: request.attachment_ids,
                resource_paths: request.resource_paths,
                ..Default::default()
            };
            call(
                &actor,
                |r| SessionMsg::SteerPrompt {
                    request: send_req,
                    reply: r,
                },
                None,
            )
            .await?;
            return Ok(self
                .ctx
                .sqlite
                .get_prompt_queue(&request.session_id)
                .await?);
        }

        // Immediate dispatch when mode is UNSPECIFIED and a live actor is currently IDLE.
        if mode == PromptDispatchMode::PROMPT_DISPATCH_MODE_UNSPECIFIED
            && status_of(&session) == SessionStatus::SESSION_STATUS_IDLE
            && let Some(actor) = &live
        {
            let existing_queue = self
                .ctx
                .sqlite
                .get_prompt_queue(&request.session_id)
                .await?;
            if existing_queue.items.is_empty() {
                let send_req = SendPromptRequest {
                    session_id: request.session_id.clone(),
                    text: request.text.clone(),
                    attachment_ids: request.attachment_ids.clone(),
                    resource_paths: request.resource_paths.clone(),
                    ..Default::default()
                };
                if call(
                    actor,
                    |r| SessionMsg::SendPrompt {
                        request: send_req,
                        reply: r,
                    },
                    None,
                )
                .await
                .is_ok()
                {
                    return Ok(existing_queue);
                }
            }
        }

        let queue_id = uuid::Uuid::now_v7().to_string();
        let state = self
            .ctx
            .sqlite
            .enqueue_prompt_item(
                &request.session_id,
                &queue_id,
                &request.text,
                &request.attachment_ids,
                &request.resource_paths,
                now_ms(),
            )
            .await?;
        self.ctx.publish(state.clone().into());

        // Guard against turn-end races: if UNSPECIFIED fell back to enqueue right as the live
        // actor settled to IDLE, nudge the actor to drain immediately.
        if mode == PromptDispatchMode::PROMPT_DISPATCH_MODE_UNSPECIFIED
            && let Some(actor) = live
        {
            let _ = actor.send_message(SessionMsg::DrainPromptQueue);
        }

        Ok(state)
    }

    async fn update_queued_prompt_inner(
        &self,
        request: UpdateQueuedPromptRequest,
    ) -> DaemonResult<PromptQueueState> {
        let _session = require_hydrated_session(&self.ctx, &request.session_id).await?;
        if request.queue_id.trim().is_empty() {
            return Err(DaemonError::invalid("queue_id is required"));
        }
        if let Some(text) = &request.text
            && text.trim().is_empty()
        {
            return Err(DaemonError::invalid("queued prompt text must not be empty"));
        }

        if request.steer_now {
            let actor = lookup_live_actor(&self.ctx, &request.session_id)
                .await
                .ok_or_else(|| {
                    DaemonError::precondition(format!(
                        "session `{}` is not running; cannot steer immediately",
                        request.session_id
                    ))
                })?;
            let (mut item, state) = self
                .ctx
                .sqlite
                .delete_queued_prompt_item(&request.session_id, &request.queue_id)
                .await?
                .ok_or_else(|| {
                    DaemonError::not_found(format!(
                        "queued prompt `{}` not found",
                        request.queue_id
                    ))
                })?;
            if let Some(edited) = request.text {
                item.text = edited;
            }
            self.ctx.publish(state.clone().into());
            let steer_req = SendPromptRequest {
                session_id: request.session_id,
                text: item.text,
                attachment_ids: item.attachment_ids,
                resource_paths: item.resource_paths,
                ..Default::default()
            };
            call(
                &actor,
                |r| SessionMsg::SteerPrompt {
                    request: steer_req,
                    reply: r,
                },
                None,
            )
            .await?;
            return Ok(state);
        }

        let (_updated, state) = self
            .ctx
            .sqlite
            .update_queued_prompt_item(
                &request.session_id,
                &request.queue_id,
                request.text.as_deref(),
                request.new_position,
            )
            .await?
            .ok_or_else(|| {
                DaemonError::not_found(format!("queued prompt `{}` not found", request.queue_id))
            })?;
        self.ctx.publish(state.clone().into());
        Ok(state)
    }

    async fn delete_queued_prompt_inner(
        &self,
        request: DeleteQueuedPromptRequest,
    ) -> DaemonResult<PromptQueueState> {
        let _session = require_hydrated_session(&self.ctx, &request.session_id).await?;
        if request.queue_id.trim().is_empty() {
            return Err(DaemonError::invalid("queue_id is required"));
        }
        let (_removed, state) = self
            .ctx
            .sqlite
            .delete_queued_prompt_item(&request.session_id, &request.queue_id)
            .await?
            .ok_or_else(|| {
                DaemonError::not_found(format!("queued prompt `{}` not found", request.queue_id))
            })?;
        self.ctx.publish(state.clone().into());
        Ok(state)
    }

    async fn get_prompt_queue_inner(
        &self,
        request: GetPromptQueueRequest,
    ) -> DaemonResult<PromptQueueState> {
        let _session = require_hydrated_session(&self.ctx, &request.session_id).await?;
        Ok(self
            .ctx
            .sqlite
            .get_prompt_queue(&request.session_id)
            .await?)
    }

    async fn set_session_goal_inner(
        &self,
        request: SetSessionGoalRequest,
    ) -> DaemonResult<Session> {
        let mut session = require_hydrated_session(&self.ctx, &request.session_id).await?;
        let meta = self
            .ctx
            .sqlite
            .set_session_goal(
                &request.session_id,
                &request.goal,
                request.max_iterations,
                request.paused,
                now_ms(),
            )
            .await?;
        meta.apply_to_session(&mut session);
        if let Some(actor) = lookup_live_actor(&self.ctx, &request.session_id).await
            && let Ok(live_snapshot) =
                call_infallible(&actor, |r| SessionMsg::SyncTurnMeta { reply: r }, None).await
        {
            session = live_snapshot;
        }
        self.ctx.publish(session.clone().into());
        Ok(session)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "linear fork pipeline: load source + checkpoint, synthesize handoff, spawn target session, seed worktree, and dispatch initial prompt"
    )]
    async fn fork_session_inner(&self, request: ForkSessionRequest) -> DaemonResult<Session> {
        let source = require_hydrated_session(&self.ctx, &request.source_session_id).await?;
        let checkpoint = if request.checkpoint_id.trim().is_empty() {
            self.ctx
                .sqlite
                .list_checkpoints(&source.session_id)
                .await?
                .into_iter()
                .rev()
                .find(|ckpt| ckpt.phase != "pre_rewind")
        } else {
            Some(
                self.ctx
                    .sqlite
                    .get_checkpoint(&source.session_id, request.checkpoint_id.trim())
                    .await?
                    .ok_or_else(|| {
                        DaemonError::not_found(format!(
                            "checkpoint `{}` not found for session `{}`",
                            request.checkpoint_id, source.session_id
                        ))
                    })?,
            )
        };

        let transcript = load_transcript_up_to(
            &self.ctx,
            &source.session_id,
            checkpoint.as_ref().map(|c| c.transcript_index),
        )
        .await?;
        let ckpt_label = checkpoint
            .as_ref()
            .map_or("latest", |c| c.checkpoint_id.as_str());
        let handoff =
            synthesize_handoff_summary(&source, &transcript, ckpt_label, request.is_side_chat)
                .await;

        let source_provider_id = effective_source_provider_id(&source);
        let target_provider_id = if request.target_provider_id.trim().is_empty() {
            source_provider_id.clone()
        } else {
            request.target_provider_id.trim().to_owned()
        };
        let same_provider = target_provider_id == source_provider_id;
        let target_profile_id = if !request.target_profile_id.trim().is_empty() {
            request.target_profile_id.trim().to_owned()
        } else if same_provider {
            source.profile_id.clone()
        } else {
            String::new()
        };
        let target_model_id = if !request.target_model_id.trim().is_empty() {
            request.target_model_id.trim().to_owned()
        } else if same_provider {
            source.model_id.clone()
        } else {
            String::new()
        };
        let target_effort = if !request.target_reasoning_effort.trim().is_empty() {
            request.target_reasoning_effort.trim().to_owned()
        } else if same_provider {
            source.reasoning_effort.clone()
        } else {
            String::new()
        };

        let should_create_worktree =
            request.create_worktree && !request.is_side_chat && !source.project_id.is_empty();
        let runtime_mode = if request.is_side_chat || !should_create_worktree {
            RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED
        } else {
            source
                .runtime_mode
                .as_known()
                .unwrap_or(RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED)
        };
        let title = if request.is_side_chat {
            format!("/side · {}", source.title)
        } else {
            format!("Fork · {}", source.title)
        };

        let create_req = CreateSessionRequest {
            title,
            provider: if same_provider && target_provider_id.is_empty() {
                source.provider
            } else {
                AgentProvider::AGENT_PROVIDER_UNSPECIFIED.into()
            },
            provider_id: target_provider_id,
            profile_id: target_profile_id,
            runtime_kind: source.runtime_kind,
            project_id: source.project_id.clone(),
            create_worktree: should_create_worktree,
            parent_session_id: if request.is_side_chat {
                source.session_id.clone()
            } else {
                String::new()
            },
            inject_orchestrator_prompt: !request.is_side_chat,
            transport: source.transport,
            mode_id: if request.is_side_chat {
                "plan".to_owned()
            } else {
                source.current_mode_id.clone()
            },
            model_id: target_model_id,
            reasoning_effort: target_effort,
            runtime_mode: runtime_mode.into(),
            tool_integration_mode: source.tool_integration_mode,
            ..Default::default()
        };

        let supervisor = self.ctx.sessions()?;
        let timeout = self.ctx.tunables.agent_start_timeout + Duration::from_secs(30);
        let mut created = if request.is_side_chat || !should_create_worktree {
            let child_id = SessionId::new().to_string();
            let shared_dir = Some(source.working_dir.clone());
            if request.is_side_chat {
                call(
                    &supervisor,
                    |r| SessionSupervisorMsg::CreateChild {
                        request: Box::new(create_req),
                        parent_session_id: source.session_id.clone(),
                        child_session_id: child_id,
                        shared_working_dir: shared_dir,
                        reply: r,
                    },
                    Some(timeout),
                )
                .await?
            } else {
                call(
                    &supervisor,
                    |r| SessionSupervisorMsg::Create {
                        request: Box::new(create_req),
                        reply: r,
                    },
                    Some(timeout),
                )
                .await?
            }
        } else {
            call(
                &supervisor,
                |r| SessionSupervisorMsg::Create {
                    request: Box::new(create_req),
                    reply: r,
                },
                Some(timeout),
            )
            .await?
        };

        let now = now_ms();
        let meta = self
            .ctx
            .sqlite
            .set_session_fork_meta(
                &created.session_id,
                request.is_side_chat,
                &source.session_id,
                now,
            )
            .await?;
        meta.apply_to_session(&mut created);

        if should_create_worktree
            && let Some(ckpt) = &checkpoint
            && !ckpt.tree_oid.is_empty()
            && let Err(error) = seed_worktree_from_tree(
                Path::new(&created.working_dir),
                &created.session_id,
                &ckpt.tree_oid,
                now,
            )
            .await
        {
            tracing::warn!(
                session_id = %created.session_id,
                %error,
                "failed to seed forked worktree from checkpoint tree"
            );
        }

        if let Some(actor) = lookup_live_actor(&self.ctx, &created.session_id).await {
            let _ = call_infallible(&actor, |r| SessionMsg::SyncTurnMeta { reply: r }, None).await;
            let trimmed_prompt = request.initial_prompt.trim();
            if trimmed_prompt.is_empty() {
                let _ = actor.send_message(SessionMsg::SetForkPrimer { primer: handoff });
            } else {
                let combined = format!("{handoff}\n\n{trimmed_prompt}");
                let send_req = SendPromptRequest {
                    session_id: created.session_id.clone(),
                    text: combined,
                    ..Default::default()
                };
                if call(
                    &actor,
                    |r| SessionMsg::SendPrompt {
                        request: send_req,
                        reply: r,
                    },
                    None,
                )
                .await
                .is_ok()
                {
                    created = require_hydrated_session(&self.ctx, &created.session_id).await?;
                }
            }
        }

        self.ctx.publish(created.clone().into());
        Ok(created)
    }

    async fn generate_session_text_inner(
        &self,
        request: GenerateSessionTextRequest,
    ) -> DaemonResult<GenerateSessionTextResponse> {
        let session = require_hydrated_session(&self.ctx, &request.session_id).await?;
        let kind = request
            .kind
            .as_known()
            .unwrap_or(GeneratedTextKind::GENERATED_TEXT_KIND_UNSPECIFIED);
        let updates = load_transcript_up_to(&self.ctx, &session.session_id, None).await?;
        generate_session_text(&session, &updates, kind).await
    }

    pub(crate) async fn handle_list_checkpoints(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, ListCheckpointsRequest>,
    ) -> ServiceResult<ListCheckpointsResponse> {
        Self::require_operator(ctx)?;
        rpc(self
            .list_checkpoints_inner(request.to_owned_message())
            .await)
    }

    pub(crate) async fn handle_rewind_session(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, RewindSessionRequest>,
    ) -> ServiceResult<Session> {
        Self::require_operator(ctx)?;
        rpc(self.rewind_session_inner(request.to_owned_message()).await)
    }

    pub(crate) async fn handle_enqueue_prompt(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, EnqueuePromptRequest>,
    ) -> ServiceResult<PromptQueueState> {
        Self::require_operator(ctx)?;
        rpc(self.enqueue_prompt_inner(request.to_owned_message()).await)
    }

    pub(crate) async fn handle_update_queued_prompt(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, UpdateQueuedPromptRequest>,
    ) -> ServiceResult<PromptQueueState> {
        Self::require_operator(ctx)?;
        rpc(self
            .update_queued_prompt_inner(request.to_owned_message())
            .await)
    }

    pub(crate) async fn handle_delete_queued_prompt(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, DeleteQueuedPromptRequest>,
    ) -> ServiceResult<PromptQueueState> {
        Self::require_operator(ctx)?;
        rpc(self
            .delete_queued_prompt_inner(request.to_owned_message())
            .await)
    }

    pub(crate) async fn handle_get_prompt_queue(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, GetPromptQueueRequest>,
    ) -> ServiceResult<PromptQueueState> {
        Self::require_operator(ctx)?;
        rpc(self
            .get_prompt_queue_inner(request.to_owned_message())
            .await)
    }

    pub(crate) async fn handle_set_session_goal(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, SetSessionGoalRequest>,
    ) -> ServiceResult<Session> {
        Self::require_operator(ctx)?;
        rpc(self
            .set_session_goal_inner(request.to_owned_message())
            .await)
    }

    pub(crate) async fn handle_fork_session(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, ForkSessionRequest>,
    ) -> ServiceResult<Session> {
        Self::require_operator(ctx)?;
        rpc(self.fork_session_inner(request.to_owned_message()).await)
    }

    pub(crate) async fn handle_generate_session_text(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, GenerateSessionTextRequest>,
    ) -> ServiceResult<GenerateSessionTextResponse> {
        Self::require_operator(ctx)?;
        rpc(self
            .generate_session_text_inner(request.to_owned_message())
            .await)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    reason = "end-to-end unit tests assert multi-turn Git + SQLite + redb invariants in one scenario"
)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use soramux_core::proto::{AgentTransport, ClusterRef, RuntimeKind};
    use soramux_core::storage::{ClusterRecord, ClusterStore as _};
    use soramux_runtime::host::HostDriver;
    use soramux_storage::{HotStore, SqliteStore};
    use soramux_transport::{LocalEndpoint, PeerIdentity, SessionTokenAuthority};
    use tokio::process::Command;
    use tokio::sync::watch;
    use tokio_util::sync::CancellationToken;

    use crate::adapter_installer::AdapterInstaller;
    use crate::context::{Federation, OciSettings, Tunables};
    use crate::registry::WebPkiRegistryFetcher;

    use super::*;

    async fn git_cmd(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@soramux.local")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@soramux.local")
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    async fn build_test_ctx(data_dir: &Path, working_dir: &Path) -> SharedCtx {
        let sqlite = SqliteStore::open(&data_dir.join("soramux.db"))
            .await
            .unwrap();
        let hot = HotStore::open(&data_dir.join("hot.redb")).unwrap();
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
                daemon_version: Some("0.2.0".to_owned()),
                created_unix_ms: 1,
                updated_unix_ms: 1,
            })
            .await
            .unwrap();
        let session = Session {
            session_id: "sess-turns".to_owned(),
            cluster_id: "local".to_owned(),
            title: "Turn engine test".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            provider_id: "claude_code".to_owned(),
            runtime_kind: RuntimeKind::RUNTIME_KIND_HOST.into(),
            working_dir: working_dir.to_string_lossy().into_owned(),
            git_branch: "main".to_owned(),
            status: SessionStatus::SESSION_STATUS_RUNNING.into(),
            transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
            runtime_mode: RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED.into(),
            created_unix_ms: 10,
            updated_unix_ms: 10,
            ..Default::default()
        };
        sqlite.upsert_session(&session, None, None).await.unwrap();

        let identity = Arc::new(PeerIdentity::load_or_create(data_dir).unwrap());
        let (_catalog_tx, catalog_rx) = watch::channel(Arc::new(
            soramux_core::agent::AgentCatalog::builtin_default(),
        ));
        Arc::new(Ctx {
            ns: SessionId::new().to_string(),
            cluster,
            data_dir: data_dir.to_path_buf(),
            browse_roots: Vec::new(),
            home_dir: None,
            endpoint: LocalEndpoint::Unix(data_dir.join("d.sock")),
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
                agent_start_timeout: Duration::from_secs(5),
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

    #[tokio::test]
    async fn zero_pollution_git_checkpoints_and_rewind_preserve_index_head_and_caches() {
        let data_dir = tempfile::tempdir().unwrap();
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = repo_dir.path();

        git_cmd(repo, &["init", "-b", "main"]).await;
        tokio::fs::write(repo.join(".gitignore"), "target/\n")
            .await
            .unwrap();
        tokio::fs::write(repo.join("a.rs"), "fn a() -> i32 { 0 }\n")
            .await
            .unwrap();
        tokio::fs::write(repo.join("b.rs"), "fn b() -> i32 { 42 }\n")
            .await
            .unwrap();
        git_cmd(repo, &["add", "."]).await;
        git_cmd(repo, &["commit", "-m", "initial"]).await;

        // Stage a partial change in the user's real index before turns run.
        tokio::fs::write(repo.join("staged.txt"), "staged-only\n")
            .await
            .unwrap();
        git_cmd(repo, &["add", "staged.txt"]).await;
        let head_before = git_cmd(repo, &["rev-parse", "HEAD"]).await;
        let branches_before = git_cmd(repo, &["branch", "-a"]).await;
        let real_index_before = tokio::fs::read(repo.join(".git/index")).await.unwrap();

        // Create ignored cache and `.worktree/` directory that must survive rewind.
        tokio::fs::create_dir_all(repo.join("target"))
            .await
            .unwrap();
        tokio::fs::write(repo.join("target/cache.bin"), "keep-cache")
            .await
            .unwrap();
        tokio::fs::create_dir_all(repo.join(".worktree/fork-1"))
            .await
            .unwrap();
        tokio::fs::write(repo.join(".worktree/fork-1/note.txt"), "keep-worktree")
            .await
            .unwrap();

        let ctx = build_test_ctx(data_dir.path(), repo).await;
        let rpc = SessionRpc::new(&ctx);

        // Turn 1: pre_turn -> edit a.rs -> transcript 1..=2 -> post_turn.
        let t1_pre = ctx
            .capture_turn_checkpoint(
                "sess-turns",
                repo,
                "pre_turn",
                None,
                None,
                None,
                "Edit a.rs",
            )
            .await
            .unwrap();
        tokio::fs::write(repo.join("a.rs"), "fn a() -> i32 { 1 }\n// line 2\n")
            .await
            .unwrap();
        for idx in 1..=2_u64 {
            ctx.sqlite
                .append_transcript(&AcpUpdate {
                    session_id: "sess-turns".to_owned(),
                    index: idx,
                    kind: "user_message_chunk".to_owned(),
                    update_json: r#"{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"Edit a.rs"}}"#.to_owned(),
                    acp_protocol_version: 1,
                    unix_ms: 100,
                    ..Default::default()
                })
                .await
                .unwrap();
        }
        let t1_post = ctx
            .capture_turn_checkpoint(
                "sess-turns",
                repo,
                "post_turn",
                Some(t1_pre.turn_number),
                Some(&t1_pre.tree_oid),
                Some(&t1_pre.commit_oid),
                "Edit a.rs",
            )
            .await
            .unwrap();
        assert_eq!(t1_post.files_changed, 1);
        assert_eq!(t1_post.insertions, 2);
        assert_eq!(t1_post.deletions, 1);

        // Turn 2: pre_turn -> overwrite a.rs, delete b.rs, create untracked sub/c.rs -> post_turn.
        let t2_pre = ctx
            .capture_turn_checkpoint(
                "sess-turns",
                repo,
                "pre_turn",
                None,
                None,
                None,
                "Break b.rs",
            )
            .await
            .unwrap();
        tokio::fs::write(repo.join("a.rs"), "corrupted\n")
            .await
            .unwrap();
        tokio::fs::remove_file(repo.join("b.rs")).await.unwrap();
        tokio::fs::create_dir_all(repo.join("sub")).await.unwrap();
        tokio::fs::write(repo.join("sub/c.rs"), "untracked turn 2\n")
            .await
            .unwrap();
        ctx.sqlite
            .append_transcript(&AcpUpdate {
                session_id: "sess-turns".to_owned(),
                index: 3,
                kind: "user_message_chunk".to_owned(),
                update_json: r#"{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"Break b.rs"}}"#.to_owned(),
                acp_protocol_version: 1,
                unix_ms: 200,
                ..Default::default()
            })
            .await
            .unwrap();
        let _t2_post = ctx
            .capture_turn_checkpoint(
                "sess-turns",
                repo,
                "post_turn",
                Some(t2_pre.turn_number),
                Some(&t2_pre.tree_oid),
                Some(&t2_pre.commit_oid),
                "Break b.rs",
            )
            .await
            .unwrap();

        // Assert zero pollution of HEAD, branches, stash, and real user index!
        assert_eq!(git_cmd(repo, &["rev-parse", "HEAD"]).await, head_before);
        assert_eq!(git_cmd(repo, &["branch", "-a"]).await, branches_before);
        assert_eq!(git_cmd(repo, &["stash", "list"]).await, "");
        assert_eq!(
            tokio::fs::read(repo.join(".git/index")).await.unwrap(),
            real_index_before
        );

        // Rewind to Turn 1 `post_turn` with `restore_files = true`.
        let rewound = rpc
            .rewind_session_inner(RewindSessionRequest {
                session_id: "sess-turns".to_owned(),
                checkpoint_id: t1_post.checkpoint_id.clone(),
                restore_files: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(rewound.session_id, "sess-turns");

        assert_eq!(
            tokio::fs::read_to_string(repo.join("a.rs")).await.unwrap(),
            "fn a() -> i32 { 1 }\n// line 2\n"
        );
        assert_eq!(
            tokio::fs::read_to_string(repo.join("b.rs")).await.unwrap(),
            "fn b() -> i32 { 42 }\n"
        );
        assert!(tokio::fs::metadata(repo.join("sub/c.rs")).await.is_err());
        assert_eq!(
            tokio::fs::read_to_string(repo.join("target/cache.bin"))
                .await
                .unwrap(),
            "keep-cache"
        );
        assert_eq!(
            tokio::fs::read_to_string(repo.join(".worktree/fork-1/note.txt"))
                .await
                .unwrap(),
            "keep-worktree"
        );
        assert_eq!(
            tokio::fs::read(repo.join(".git/index")).await.unwrap(),
            real_index_before
        );
        assert_eq!(
            ctx.sqlite
                .latest_transcript_index("sess-turns")
                .await
                .unwrap(),
            2
        );

        let listed = rpc
            .list_checkpoints_inner(ListCheckpointsRequest {
                session_id: "sess-turns".to_owned(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            listed
                .checkpoints
                .iter()
                .any(|c| c.phase == "pre_rewind" && !c.tree_oid.is_empty()),
            "pre_rewind safety backup checkpoint must be persisted"
        );
    }

    #[tokio::test]
    async fn prompt_queue_goal_text_gen_and_handoff_summary_round_trip() {
        let data_dir = tempfile::tempdir().unwrap();
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = repo_dir.path();
        git_cmd(repo, &["init", "-b", "main"]).await;
        tokio::fs::create_dir_all(repo.join("crates/soramux-daemon/src"))
            .await
            .unwrap();
        tokio::fs::write(
            repo.join("crates/soramux-daemon/src/main.rs"),
            "fn main() {}\n",
        )
        .await
        .unwrap();
        git_cmd(repo, &["add", "."]).await;
        git_cmd(repo, &["commit", "-m", "init"]).await;
        tokio::fs::write(
            repo.join("crates/soramux-daemon/src/main.rs"),
            "fn main() { println!(\"fixed\"); }\n",
        )
        .await
        .unwrap();

        let ctx = build_test_ctx(data_dir.path(), repo).await;
        let rpc = SessionRpc::new(&ctx);

        ctx.sqlite
            .append_transcript(&AcpUpdate {
                session_id: "sess-turns".to_owned(),
                index: 1,
                kind: "user_message_chunk".to_owned(),
                update_json: r#"{"sessionUpdate":"user_message_chunk","messageId":"u1","content":{"type":"text","text":"Fix crash in daemon checkpoint rewind handler"}}"#.to_owned(),
                acp_protocol_version: 1,
                unix_ms: 100,
                ..Default::default()
            })
            .await
            .unwrap();
        ctx.sqlite
            .append_transcript(&AcpUpdate {
                session_id: "sess-turns".to_owned(),
                index: 2,
                kind: "agent_message_chunk".to_owned(),
                update_json: r#"{"sessionUpdate":"agent_message_chunk","messageId":"a1","content":{"type":"text","text":"Patched the rewind handler and verified temporary index cleanup."}}"#.to_owned(),
                acp_protocol_version: 1,
                unix_ms: 120,
                ..Default::default()
            })
            .await
            .unwrap();

        // Queue 2 prompts while session is RUNNING, edit + reorder, then delete one.
        let q1 = rpc
            .enqueue_prompt_inner(EnqueuePromptRequest {
                session_id: "sess-turns".to_owned(),
                text: "Run cargo test next".to_owned(),
                mode: PromptDispatchMode::PROMPT_DISPATCH_MODE_QUEUE.into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(q1.items.len(), 1);
        let q2 = rpc
            .enqueue_prompt_inner(EnqueuePromptRequest {
                session_id: "sess-turns".to_owned(),
                text: "Check clippy warnings".to_owned(),
                mode: PromptDispatchMode::PROMPT_DISPATCH_MODE_UNSPECIFIED.into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(q2.items.len(), 2);
        let second_id = q2.items[1].queue_id.clone();

        let reordered = rpc
            .update_queued_prompt_inner(UpdateQueuedPromptRequest {
                session_id: "sess-turns".to_owned(),
                queue_id: second_id.clone(),
                text: Some("Check all clippy lints first".to_owned()),
                new_position: Some(0),
                steer_now: false,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(reordered.items[0].queue_id, second_id);
        assert_eq!(reordered.items[0].text, "Check all clippy lints first");

        let after_del = rpc
            .delete_queued_prompt_inner(DeleteQueuedPromptRequest {
                session_id: "sess-turns".to_owned(),
                queue_id: second_id,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(after_del.items.len(), 1);

        // SetSessionGoal defaults 0 -> 5 and caps > 20 -> 20.
        let with_goal = rpc
            .set_session_goal_inner(SetSessionGoalRequest {
                session_id: "sess-turns".to_owned(),
                goal: "All daemon unit tests pass".to_owned(),
                max_iterations: 0,
                paused: false,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(with_goal.goal, "All daemon unit tests pass");
        assert_eq!(with_goal.goal_max_iterations, 5);

        // GenerateSessionText covers all 4 kinds deterministically.
        let branch = rpc
            .generate_session_text_inner(GenerateSessionTextRequest {
                session_id: "sess-turns".to_owned(),
                kind: GeneratedTextKind::GENERATED_TEXT_KIND_BRANCH_NAME.into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(branch.title.starts_with("fix/"), "got {}", branch.title);

        let commit = rpc
            .generate_session_text_inner(GenerateSessionTextRequest {
                session_id: "sess-turns".to_owned(),
                kind: GeneratedTextKind::GENERATED_TEXT_KIND_COMMIT_MESSAGE.into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            commit.title.starts_with("fix(daemon):"),
            "got {}",
            commit.title
        );
        assert!(commit.body.contains("crates/soramux-daemon/src/main.rs"));

        let pr = rpc
            .generate_session_text_inner(GenerateSessionTextRequest {
                session_id: "sess-turns".to_owned(),
                kind: GeneratedTextKind::GENERATED_TEXT_KIND_PR_DESCRIPTION.into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(pr.body.contains("## Summary"));

        let title = rpc
            .generate_session_text_inner(GenerateSessionTextRequest {
                session_id: "sess-turns".to_owned(),
                kind: GeneratedTextKind::GENERATED_TEXT_KIND_SESSION_TITLE.into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_ne!(title.title, "");

        let updates = load_transcript_up_to(&ctx, "sess-turns", None)
            .await
            .unwrap();
        let handoff = synthesize_handoff_summary(&with_goal, &updates, "latest", false).await;
        assert!(handoff.contains("<soramux_fork_handoff"));
        assert!(handoff.contains("Fix crash in daemon checkpoint rewind handler"));
    }
}
