//! Shared `TaskSpec` DAG orchestration, cross-provider review, and parallel `RaceGroup` mode (ADR 0020).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use soramux_core::proto::__buffa::oneof::daemon_event::Payload;
use soramux_core::proto::{
    CreateSessionRequest, ExecuteTaskSpecRequest, GetRaceGroupRequest, GetTaskSpecRequest,
    ListRaceGroupsRequest, ListRaceGroupsResponse, ListTaskSpecsRequest, ListTaskSpecsResponse,
    RaceContenderSpec, RaceContenderStatus, RaceGroup, RuntimeMode, SelectRaceWinnerRequest,
    SessionStatus, StartRaceRequest, TaskSpec, TaskTicket, TaskTicketState, UpsertTaskSpecRequest,
};
use soramux_core::storage::{ProjectStore as _, SessionStore as _};

use crate::actors::is_terminal_status;
use crate::actors::session_supervisor::SessionSupervisorMsg;
use crate::actors::worktree::WorktreeMsg;
use crate::context::{call, now_ms};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::automation::derive_slug;
use crate::rpc::coordination::CoordinationRpc;
use crate::rpc::{Caller, rpc};

/// Maximum automated cross-agent review rounds before escalating to human review (ADR 0020).
pub const MAX_AUTO_REVIEW_ROUNDS: u32 = 2;
/// Allowed range of parallel contenders in `StartRace`.
pub const MIN_RACE_CONTENDERS: usize = 2;
/// Maximum parallel contenders in `StartRace`.
pub const MAX_RACE_CONTENDERS: usize = 5;

/// Outcome of evaluating a cross-provider reviewer verdict on a [`TaskTicket`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossReviewOutcome {
    /// Ticket passed review and transitioned to `TASK_TICKET_STATE_APPROVED`.
    Approved,
    /// Changes requested within the auto-review budget; wake worker for revision.
    WakeWorkerForRevision {
        /// Updated 1-based review round count (`1..=MAX_AUTO_REVIEW_ROUNDS`).
        round: u32,
    },
    /// Auto-review round cap (`2`) reached; escalate to human operator (`AskHuman`).
    EscalateToHuman {
        /// Capped review round count.
        round: u32,
    },
}

impl CoordinationRpc {
    fn require_operator_for_race(ctx: &RequestContext) -> Result<(), ConnectError> {
        match Caller::of(ctx) {
            Caller::Operator | Caller::Peer(_) => Ok(()),
            Caller::Agent(_) | Caller::PairingPeer { .. } => Err(ConnectError::permission_denied(
                "procedure is restricted to operators",
            )),
        }
    }

    fn authorize_spec_caller(
        ctx: &RequestContext,
        project_id: &str,
    ) -> Result<Caller, ConnectError> {
        let caller = Caller::of(ctx);
        if matches!(caller, Caller::PairingPeer { .. }) {
            return Err(ConnectError::permission_denied(
                "unpaired peers cannot access TaskSpecs",
            ));
        }
        if !project_id.trim().is_empty() {
            caller.scope_project(project_id.trim())?;
        }
        Ok(caller)
    }

    pub(crate) async fn handle_upsert_task_spec(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, UpsertTaskSpecRequest>,
    ) -> ServiceResult<TaskSpec> {
        let req = request.to_owned_message();
        let res = async {
            let mut spec = req
                .spec
                .into_option()
                .ok_or_else(|| DaemonError::invalid("spec is required"))?;
            Self::authorize_spec_caller(ctx, &spec.project_id)
                .map_err(|e| DaemonError::PermissionDenied(e.to_string()))?;
            self.upsert_task_spec_inner(&mut spec).await?;
            Ok(spec)
        }
        .await;
        rpc(res)
    }

    pub(crate) async fn handle_get_task_spec(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, GetTaskSpecRequest>,
    ) -> ServiceResult<TaskSpec> {
        let req = request.to_owned_message();
        let res = async {
            let spec_id = req.spec_id.trim();
            if spec_id.is_empty() {
                return Err(DaemonError::invalid("spec_id is required"));
            }
            let spec = self
                .ctx
                .sqlite
                .get_task_spec(spec_id)
                .await?
                .ok_or_else(|| {
                    DaemonError::not_found(format!("task spec `{spec_id}` not found"))
                })?;
            Self::authorize_spec_caller(ctx, &spec.project_id)
                .map_err(|e| DaemonError::PermissionDenied(e.to_string()))?;
            Ok(spec)
        }
        .await;
        rpc(res)
    }

    pub(crate) async fn handle_list_task_specs(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, ListTaskSpecsRequest>,
    ) -> ServiceResult<ListTaskSpecsResponse> {
        let req = request.to_owned_message();
        let caller = Caller::of(ctx);
        if matches!(caller, Caller::PairingPeer { .. }) {
            return Err(ConnectError::permission_denied(
                "unpaired peers cannot list TaskSpecs",
            ));
        }
        let res = async {
            let filter_project = match &caller {
                Caller::Agent(claims) => {
                    if !req.project_id.trim().is_empty() {
                        caller.scope_project(req.project_id.trim())?;
                    }
                    claims.project_id.clone().unwrap_or_default()
                }
                Caller::Operator | Caller::Peer(_) => req.project_id.trim().to_owned(),
                Caller::PairingPeer { .. } => String::new(),
            };
            let specs = self.ctx.sqlite.list_task_specs(&filter_project).await?;
            Ok(ListTaskSpecsResponse {
                specs,
                ..Default::default()
            })
        }
        .await;
        rpc(res)
    }

    pub(crate) async fn handle_execute_task_spec(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, ExecuteTaskSpecRequest>,
    ) -> ServiceResult<TaskSpec> {
        Self::require_operator_for_race(ctx)?;
        let req = request.to_owned_message();
        rpc(self.execute_task_spec_inner(&req.spec_id).await)
    }

    pub(crate) async fn handle_start_race(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, StartRaceRequest>,
    ) -> ServiceResult<RaceGroup> {
        Self::require_operator_for_race(ctx)?;
        let req = request.to_owned_message();
        rpc(self.start_race_inner(req).await)
    }

    pub(crate) async fn handle_get_race_group(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, GetRaceGroupRequest>,
    ) -> ServiceResult<RaceGroup> {
        Self::require_operator_for_race(ctx)?;
        let req = request.to_owned_message();
        let res = async {
            let race_id = req.race_id.trim();
            if race_id.is_empty() {
                return Err(DaemonError::invalid("race_id is required"));
            }
            let mut race = self
                .ctx
                .sqlite
                .get_race_group(race_id)
                .await?
                .ok_or_else(|| {
                    DaemonError::not_found(format!("race group `{race_id}` not found"))
                })?;
            self.refresh_race_metrics(&mut race).await?;
            Ok(race)
        }
        .await;
        rpc(res)
    }

    pub(crate) async fn handle_list_race_groups(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, ListRaceGroupsRequest>,
    ) -> ServiceResult<ListRaceGroupsResponse> {
        Self::require_operator_for_race(ctx)?;
        let req = request.to_owned_message();
        let res = async {
            let mut races = self
                .ctx
                .sqlite
                .list_race_groups(req.project_id.trim())
                .await?;
            for race in &mut races {
                self.refresh_race_metrics(race).await?;
            }
            Ok(ListRaceGroupsResponse {
                races,
                ..Default::default()
            })
        }
        .await;
        rpc(res)
    }

    pub(crate) async fn handle_select_race_winner(
        &self,
        ctx: &RequestContext,
        request: ServiceRequest<'_, SelectRaceWinnerRequest>,
    ) -> ServiceResult<RaceGroup> {
        Self::require_operator_for_race(ctx)?;
        let req = request.to_owned_message();
        rpc(self.select_race_winner_inner(req).await)
    }

    // -----------------------------------------------------------------------------------------
    // Internal TaskSpec & RaceGroup Orchestration
    // -----------------------------------------------------------------------------------------

    async fn upsert_task_spec_inner(&self, spec: &mut TaskSpec) -> DaemonResult<()> {
        let title = spec.title.trim().to_owned();
        if title.is_empty() {
            return Err(DaemonError::invalid("TaskSpec title is required"));
        }
        spec.title = title;
        let trimmed_project = spec.project_id.trim().to_owned();
        spec.project_id = trimmed_project;

        if !spec.project_id.is_empty()
            && self
                .ctx
                .sqlite
                .get_project(&spec.project_id)
                .await?
                .is_none()
        {
            return Err(DaemonError::not_found(format!(
                "project `{}` not found",
                spec.project_id
            )));
        }

        if spec.spec_id.trim().is_empty() {
            spec.spec_id = format!("spec-{}", uuid::Uuid::now_v7());
        } else {
            let trimmed_spec_id = spec.spec_id.trim().to_owned();
            spec.spec_id = trimmed_spec_id;
        }

        validate_ticket_dag(&spec.tickets)?;

        let catalog_providers = self.available_acp_providers();
        for ticket in &mut spec.tickets {
            if matches!(
                ticket.state.as_known(),
                None | Some(TaskTicketState::TASK_TICKET_STATE_UNSPECIFIED)
            ) {
                ticket.state = TaskTicketState::TASK_TICKET_STATE_PENDING.into();
            }
            let (rev_provider, rev_model) =
                select_cross_provider_reviewer(ticket, &catalog_providers);
            ticket.reviewer_provider_id = rev_provider;
            ticket.reviewer_model_id = rev_model;

            if ticket.state.as_known() == Some(TaskTicketState::TASK_TICKET_STATE_READY_FOR_REVIEW)
                && !ticket.review_verdict_summary.trim().is_empty()
            {
                let summary_copy = ticket.review_verdict_summary.clone();
                let upper = summary_copy.trim().to_ascii_uppercase();
                if upper.starts_with("PASS") {
                    let _ = apply_cross_review_verdict(ticket, true, &summary_copy);
                } else if upper.starts_with("CHANGES_REQUESTED") {
                    match apply_cross_review_verdict(ticket, false, &summary_copy) {
                        CrossReviewOutcome::Approved => {}
                        CrossReviewOutcome::WakeWorkerForRevision { round } => {
                            tracing::info!(ticket_id = %ticket.ticket_id, round, "waking worker for cross-review revision");
                        }
                        CrossReviewOutcome::EscalateToHuman { round } => {
                            tracing::warn!(ticket_id = %ticket.ticket_id, round, "cross-review cap reached; escalating to operator");
                        }
                    }
                }
            }
        }

        let now = now_ms();
        if let Some(existing) = self.ctx.sqlite.get_task_spec(&spec.spec_id).await? {
            spec.created_unix_ms = existing.created_unix_ms;
            spec.version = existing.version.saturating_add(1).max(spec.version);
        } else {
            spec.created_unix_ms = now;
            if spec.version == 0 {
                spec.version = 1;
            }
        }
        spec.updated_unix_ms = now;
        if spec.status.trim().is_empty() {
            "draft".clone_into(&mut spec.status);
        }

        self.ctx.sqlite.upsert_task_spec(spec).await?;
        self.ctx
            .publish(Payload::TaskSpecUpdated(Box::new(spec.clone())));
        Ok(())
    }

    async fn execute_task_spec_inner(&self, raw_spec_id: &str) -> DaemonResult<TaskSpec> {
        let spec_id = raw_spec_id.trim();
        if spec_id.is_empty() {
            return Err(DaemonError::invalid("spec_id is required"));
        }
        let mut spec = self
            .ctx
            .sqlite
            .get_task_spec(spec_id)
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("task spec `{spec_id}` not found")))?;

        validate_ticket_dag(&spec.tickets)?;
        let catalog_providers = self.available_acp_providers();
        let short_spec = short_suffix(&spec.spec_id);

        let ready_indices = ready_ticket_indices(&spec.tickets);
        for idx in ready_indices {
            let (rev_provider, rev_model) =
                select_cross_provider_reviewer(&spec.tickets[idx], &catalog_providers);
            spec.tickets[idx].reviewer_provider_id = rev_provider;
            spec.tickets[idx].reviewer_model_id = rev_model;

            let ticket_slug = derive_slug(&spec.tickets[idx].ticket_id);
            let branch_name = format!("spec/{short_spec}-{ticket_slug}");
            let prompt = compose_ticket_worker_prompt(&spec, &spec.tickets[idx]);
            let create_req = CreateSessionRequest {
                title: format!("Spec {}: {}", spec.title, spec.tickets[idx].title),
                project_id: spec.project_id.clone(),
                provider_id: spec.tickets[idx].assigned_provider_id.clone(),
                model_id: spec.tickets[idx].assigned_model_id.clone(),
                create_worktree: !spec.project_id.is_empty(),
                branch_name,
                initial_prompt: prompt,
                ..Default::default()
            };

            match self.spawn_session(create_req).await {
                Ok(session) => {
                    spec.tickets[idx].worker_session_id = session.session_id;
                    spec.tickets[idx].state = TaskTicketState::TASK_TICKET_STATE_IN_PROGRESS.into();
                }
                Err(err) => {
                    spec.tickets[idx].state = TaskTicketState::TASK_TICKET_STATE_FAILED.into();
                    spec.tickets[idx].review_verdict_summary =
                        format!("Failed to launch worker session: {err}");
                }
            }
        }

        // Also dispatch cross-provider read-only reviewers for tickets waiting in READY_FOR_REVIEW.
        self.dispatch_pending_ticket_reviews(&mut spec, &catalog_providers)
            .await;

        spec.status = compute_spec_aggregate_status(&spec.tickets).to_owned();
        spec.updated_unix_ms = now_ms();
        self.ctx.sqlite.upsert_task_spec(&spec).await?;
        self.ctx
            .publish(Payload::TaskSpecUpdated(Box::new(spec.clone())));
        Ok(spec)
    }

    async fn dispatch_pending_ticket_reviews(
        &self,
        spec: &mut TaskSpec,
        catalog_providers: &[(String, String)],
    ) {
        for idx in 0..spec.tickets.len() {
            let is_ready_for_review = spec.tickets[idx].state.as_known()
                == Some(TaskTicketState::TASK_TICKET_STATE_READY_FOR_REVIEW);
            if !is_ready_for_review || !spec.tickets[idx].review_session_id.is_empty() {
                continue;
            }
            if spec.tickets[idx].review_rounds >= MAX_AUTO_REVIEW_ROUNDS {
                spec.tickets[idx].review_verdict_summary = format!(
                    "Escalated to human operator after {MAX_AUTO_REVIEW_ROUNDS} auto-review rounds"
                );
                continue;
            }
            let (rev_provider, rev_model) =
                select_cross_provider_reviewer(&spec.tickets[idx], catalog_providers);
            spec.tickets[idx]
                .reviewer_provider_id
                .clone_from(&rev_provider);
            spec.tickets[idx].reviewer_model_id.clone_from(&rev_model);

            let review_prompt = compose_ticket_reviewer_prompt(spec, &spec.tickets[idx]);
            let create_req = CreateSessionRequest {
                title: format!("Review [{}]: {}", spec.title, spec.tickets[idx].title),
                project_id: spec.project_id.clone(),
                provider_id: rev_provider,
                model_id: rev_model,
                runtime_mode: RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED.into(),
                create_worktree: false,
                initial_prompt: review_prompt,
                ..Default::default()
            };
            if let Ok(review_sess) = self.spawn_session(create_req).await {
                spec.tickets[idx].review_session_id = review_sess.session_id;
            }
        }
    }

    fn available_acp_providers(&self) -> Vec<(String, String)> {
        self.ctx
            .catalog()
            .entries
            .values()
            .filter(|e| e.transport == soramux_core::proto::AgentTransport::AGENT_TRANSPORT_ACP)
            .map(|e| (e.provider_id.clone(), String::new()))
            .collect()
    }

    async fn start_race_inner(&self, req: StartRaceRequest) -> DaemonResult<RaceGroup> {
        validate_start_race_request(&req)?;
        let project_id = req.project_id.trim();
        let _project = self
            .ctx
            .sqlite
            .get_project(project_id)
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("project `{project_id}` not found")))?;

        let now = now_ms();
        let race_id = format!("race-{}", uuid::Uuid::now_v7());
        let short_id = short_suffix(&race_id);
        let mut contenders = Vec::with_capacity(req.contenders.len());

        for (zero_idx, contender_spec) in req.contenders.iter().enumerate() {
            let idx = zero_idx + 1;
            let branch_name = format!("race/{short_id}-{idx}");
            let create_req = build_race_contender_session_request(
                project_id,
                &req.prompt,
                &req.attachment_ids,
                &branch_name,
                idx,
                contender_spec,
            );
            let session = self.spawn_session(create_req).await?;
            let effective_branch = if session.git_branch.is_empty() {
                branch_name
            } else {
                session.git_branch
            };
            contenders.push(RaceContenderStatus {
                session_id: session.session_id,
                provider_id: contender_spec.provider_id.clone(),
                profile_id: contender_spec.profile_id.clone(),
                model_id: contender_spec.model_id.clone(),
                reasoning_effort: contender_spec.reasoning_effort.clone(),
                worktree_path: session.working_dir,
                branch_name: effective_branch,
                status: session.status,
                duration_ms: 0,
                files_changed: 0,
                insertions: 0,
                deletions: 0,
                verification_exit_code: None,
                estimated_api_usd: 0.0,
                ..Default::default()
            });
        }

        let race = RaceGroup {
            race_id,
            project_id: project_id.to_owned(),
            prompt: req.prompt.trim().to_owned(),
            base_branch: req.base_branch.trim().to_owned(),
            verification_action_id: req.verification_action_id.trim().to_owned(),
            status: "running".to_owned(),
            winner_session_id: String::new(),
            contenders,
            created_unix_ms: now,
            updated_unix_ms: now,
            ..Default::default()
        };

        self.ctx.sqlite.upsert_race_group(&race).await?;
        self.ctx
            .publish(Payload::RaceGroupUpdated(Box::new(race.clone())));
        Ok(race)
    }

    async fn refresh_race_metrics(&self, race: &mut RaceGroup) -> DaemonResult<()> {
        let mut changed = false;
        let mut all_settled = !race.contenders.is_empty();

        for contender in &mut race.contenders {
            if let Some(sess) = self.ctx.sqlite.get_session(&contender.session_id).await? {
                if contender.status != sess.status {
                    contender.status = sess.status;
                    changed = true;
                }
                let elapsed = sess.updated_unix_ms.saturating_sub(sess.created_unix_ms);
                if elapsed > contender.duration_ms {
                    contender.duration_ms = elapsed;
                    changed = true;
                }
                let known = sess
                    .status
                    .as_known()
                    .unwrap_or(SessionStatus::SESSION_STATUS_UNSPECIFIED);
                if !is_terminal_status(known) && known != SessionStatus::SESSION_STATUS_IDLE {
                    all_settled = false;
                }
            }
            if !contender.worktree_path.is_empty()
                && let Some((files, ins, del)) =
                    collect_git_numstat(Path::new(&contender.worktree_path), &race.base_branch)
                        .await
                && (contender.files_changed != files
                    || contender.insertions != ins
                    || contender.deletions != del)
            {
                contender.files_changed = files;
                contender.insertions = ins;
                contender.deletions = del;
                changed = true;
            }
        }

        if race.status == "running" && all_settled {
            "ready_to_pick".clone_into(&mut race.status);
            changed = true;
        }
        if changed {
            race.updated_unix_ms = now_ms();
            self.ctx.sqlite.upsert_race_group(race).await?;
        }
        Ok(())
    }

    async fn select_race_winner_inner(
        &self,
        req: SelectRaceWinnerRequest,
    ) -> DaemonResult<RaceGroup> {
        let race_id = req.race_id.trim();
        let winner_id = req.winner_session_id.trim();
        if race_id.is_empty() || winner_id.is_empty() {
            return Err(DaemonError::invalid(
                "race_id and winner_session_id are required",
            ));
        }

        let mut race = self
            .ctx
            .sqlite
            .get_race_group(race_id)
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("race group `{race_id}` not found")))?;

        if !race.contenders.iter().any(|c| c.session_id == winner_id) {
            return Err(DaemonError::invalid(format!(
                "session `{winner_id}` is not a contender in race `{race_id}`"
            )));
        }
        if race.status == "winner_selected" && race.winner_session_id != winner_id {
            return Err(DaemonError::precondition(format!(
                "race `{race_id}` already selected winner `{}`",
                race.winner_session_id
            )));
        }

        for contender in &mut race.contenders {
            if contender.session_id == winner_id {
                continue;
            }
            self.stop_and_archive_loser(
                &race.project_id,
                &contender.session_id,
                &contender.worktree_path,
                req.prune_losers,
            )
            .await;
            contender.status = SessionStatus::SESSION_STATUS_STOPPED.into();
            if req.prune_losers {
                contender.worktree_path.clear();
            }
        }

        race.winner_session_id = winner_id.to_owned();
        "winner_selected".clone_into(&mut race.status);
        race.updated_unix_ms = now_ms();
        self.ctx.sqlite.upsert_race_group(&race).await?;
        self.ctx
            .publish(Payload::RaceGroupUpdated(Box::new(race.clone())));
        Ok(race)
    }

    async fn stop_and_archive_loser(
        &self,
        project_id: &str,
        session_id: &str,
        worktree_path: &str,
        prune_worktree: bool,
    ) {
        if let Ok(supervisor) = self.ctx.sessions() {
            let timeout = self.ctx.tunables.shutdown_grace + Duration::from_secs(15);
            let sid = session_id.to_owned();
            let _ = call(
                &supervisor,
                |r| SessionSupervisorMsg::Stop {
                    session_id: sid,
                    force_kill: true,
                    cleanup_worktree: prune_worktree,
                    reply: r,
                },
                Some(timeout),
            )
            .await;
        }
        let stopped_at = now_ms();
        let _ = self
            .ctx
            .sqlite
            .update_session_status(
                session_id,
                SessionStatus::SESSION_STATUS_STOPPED,
                None,
                stopped_at,
                Some(stopped_at),
            )
            .await;
        let _ = self.ctx.sqlite.set_session_archived(session_id, true).await;

        if prune_worktree && !worktree_path.is_empty() {
            if !project_id.is_empty()
                && let Ok(worktrees) = self.ctx.worktrees()
            {
                let pid = project_id.to_owned();
                let path = worktree_path.to_owned();
                let _ = call(
                    &worktrees,
                    |r| WorktreeMsg::Remove {
                        project_id: pid,
                        path,
                        reply: r,
                    },
                    None,
                )
                .await;
            }
            prune_worktree_dir_if_safe(worktree_path).await;
        }
    }

    async fn spawn_session(
        &self,
        request: CreateSessionRequest,
    ) -> DaemonResult<soramux_core::proto::Session> {
        let supervisor = self.ctx.sessions()?;
        let timeout = self.ctx.tunables.agent_start_timeout + Duration::from_secs(30);
        call(
            &supervisor,
            |r| SessionSupervisorMsg::Create {
                request: Box::new(request),
                reply: r,
            },
            Some(timeout),
        )
        .await
    }
}

// ---------------------------------------------------------------------------------------------
// Pure DAG Validation, Cross-Provider Reviewer & Race Helpers
// ---------------------------------------------------------------------------------------------

/// Validates a [`TaskSpec`]'s ticket dependency DAG using Kahn's topological sort.
///
/// Rejects empty or duplicate `ticket_id`s, self-dependencies, references to unknown tickets, and
/// dependency cycles (`INVALID_ARGUMENT`). Returns the topologically ordered `ticket_id`s.
///
/// # Errors
/// Returns [`DaemonError::InvalidArgument`] if the ticket graph is invalid or contains a cycle.
pub fn validate_ticket_dag(tickets: &[TaskTicket]) -> DaemonResult<Vec<String>> {
    let mut index_by_id: HashMap<&str, usize> = HashMap::with_capacity(tickets.len());
    for (idx, ticket) in tickets.iter().enumerate() {
        let id = ticket.ticket_id.trim();
        if id.is_empty() {
            return Err(DaemonError::invalid(
                "every TaskTicket must have a non-empty ticket_id",
            ));
        }
        if ticket.title.trim().is_empty() {
            return Err(DaemonError::invalid(format!(
                "TaskTicket `{id}` must have a non-empty title"
            )));
        }
        if index_by_id.insert(id, idx).is_some() {
            return Err(DaemonError::invalid(format!(
                "duplicate TaskTicket id `{id}` in TaskSpec"
            )));
        }
    }

    let mut in_degree = vec![0usize; tickets.len()];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); tickets.len()];

    for (idx, ticket) in tickets.iter().enumerate() {
        let id = ticket.ticket_id.trim();
        let mut seen_deps = BTreeMap::new();
        for raw_dep in &ticket.depends_on_ticket_ids {
            let dep = raw_dep.trim();
            if dep.is_empty() {
                continue;
            }
            if dep == id {
                return Err(DaemonError::invalid(format!(
                    "TaskTicket `{id}` cannot depend on itself"
                )));
            }
            let Some(&dep_idx) = index_by_id.get(dep) else {
                return Err(DaemonError::invalid(format!(
                    "TaskTicket `{id}` depends on unknown ticket `{dep}`"
                )));
            };
            if seen_deps.insert(dep, dep_idx).is_none() {
                in_degree[idx] += 1;
                dependents[dep_idx].push(idx);
            }
        }
    }

    let mut queue = VecDeque::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            queue.push_back(idx);
        }
    }

    let mut topo_order = Vec::with_capacity(tickets.len());
    while let Some(node) = queue.pop_front() {
        topo_order.push(tickets[node].ticket_id.trim().to_owned());
        for &child in &dependents[node] {
            in_degree[child] -= 1;
            if in_degree[child] == 0 {
                queue.push_back(child);
            }
        }
    }

    if topo_order.len() != tickets.len() {
        let cycle_members: Vec<&str> = in_degree
            .iter()
            .enumerate()
            .filter_map(|(i, &deg)| (deg > 0).then_some(tickets[i].ticket_id.trim()))
            .collect();
        return Err(DaemonError::invalid(format!(
            "TaskSpec ticket DAG contains a dependency cycle involving: {}",
            cycle_members.join(", ")
        )));
    }

    Ok(topo_order)
}

/// Returns the indices of `tickets` that are currently eligible for worker dispatch:
/// their state is `UNSPECIFIED` or `PENDING` and every dependency in `depends_on_ticket_ids` has
/// reached `TASK_TICKET_STATE_APPROVED`.
#[must_use]
pub fn ready_ticket_indices(tickets: &[TaskTicket]) -> Vec<usize> {
    let state_by_id: HashMap<&str, TaskTicketState> = tickets
        .iter()
        .map(|t| {
            (
                t.ticket_id.trim(),
                t.state
                    .as_known()
                    .unwrap_or(TaskTicketState::TASK_TICKET_STATE_UNSPECIFIED),
            )
        })
        .collect();

    tickets
        .iter()
        .enumerate()
        .filter_map(|(idx, ticket)| {
            let state = ticket
                .state
                .as_known()
                .unwrap_or(TaskTicketState::TASK_TICKET_STATE_UNSPECIFIED);
            let is_pending = matches!(
                state,
                TaskTicketState::TASK_TICKET_STATE_UNSPECIFIED
                    | TaskTicketState::TASK_TICKET_STATE_PENDING
            );
            if !is_pending {
                return None;
            }
            let deps_approved = ticket
                .depends_on_ticket_ids
                .iter()
                .map(|d| d.trim())
                .filter(|d| !d.is_empty())
                .all(|dep| {
                    state_by_id.get(dep).copied()
                        == Some(TaskTicketState::TASK_TICKET_STATE_APPROVED)
                });
            deps_approved.then_some(idx)
        })
        .collect()
}

/// Selects a cross-provider reviewer `(provider_id, model_id)` distinct from the worker's
/// `assigned_provider_id` whenever multiple providers are available (ADR 0020).
#[must_use]
pub fn select_cross_provider_reviewer(
    ticket: &TaskTicket,
    available_providers: &[(String, String)],
) -> (String, String) {
    if !ticket.reviewer_provider_id.trim().is_empty() {
        return (
            ticket.reviewer_provider_id.trim().to_owned(),
            ticket.reviewer_model_id.trim().to_owned(),
        );
    }

    let worker_provider = ticket.assigned_provider_id.trim();
    if let Some((distinct_provider, default_model)) = available_providers
        .iter()
        .find(|(pid, _)| !pid.is_empty() && pid != worker_provider)
    {
        return (distinct_provider.clone(), default_model.clone());
    }

    // Standard well-known cross-provider fallback pair when catalog has not yet probed models.
    let fallback_provider = match worker_provider {
        "claude_code" => "codex",
        "codex" => "claude_code",
        "" => available_providers
            .first()
            .map_or("codex", |(p, _)| p.as_str()),
        other => other,
    };
    (fallback_provider.to_owned(), String::new())
}

/// Applies a cross-agent review verdict (`passed` vs `CHANGES_REQUESTED`) to `ticket`, enforcing
/// the 2-round auto-review cap (`MAX_AUTO_REVIEW_ROUNDS = 2`).
pub fn apply_cross_review_verdict(
    ticket: &mut TaskTicket,
    passed: bool,
    summary: &str,
) -> CrossReviewOutcome {
    summary
        .trim()
        .clone_into(&mut ticket.review_verdict_summary);
    if passed {
        ticket.state = TaskTicketState::TASK_TICKET_STATE_APPROVED.into();
        return CrossReviewOutcome::Approved;
    }

    ticket.review_rounds = ticket.review_rounds.saturating_add(1);
    ticket.state = TaskTicketState::TASK_TICKET_STATE_CHANGES_REQUESTED.into();
    if ticket.review_rounds <= MAX_AUTO_REVIEW_ROUNDS {
        CrossReviewOutcome::WakeWorkerForRevision {
            round: ticket.review_rounds,
        }
    } else {
        CrossReviewOutcome::EscalateToHuman {
            round: ticket.review_rounds,
        }
    }
}

/// Validates a [`StartRaceRequest`] (`2..=5` contenders, non-empty project and prompt).
///
/// # Errors
/// Returns [`DaemonError::InvalidArgument`] if the request violates race constraints.
pub fn validate_start_race_request(req: &StartRaceRequest) -> DaemonResult<()> {
    if req.project_id.trim().is_empty() {
        return Err(DaemonError::invalid("project_id is required"));
    }
    if req.prompt.trim().is_empty() {
        return Err(DaemonError::invalid("prompt is required"));
    }
    let count = req.contenders.len();
    if !(MIN_RACE_CONTENDERS..=MAX_RACE_CONTENDERS).contains(&count) {
        return Err(DaemonError::invalid(format!(
            "StartRace requires {MIN_RACE_CONTENDERS}..={MAX_RACE_CONTENDERS} contenders, got {count}"
        )));
    }
    for (idx, contender) in req.contenders.iter().enumerate() {
        if contender.provider_id.trim().is_empty() {
            return Err(DaemonError::invalid(format!(
                "contender #{} must specify a provider_id",
                idx + 1
            )));
        }
    }
    Ok(())
}

fn build_race_contender_session_request(
    project_id: &str,
    prompt: &str,
    attachment_ids: &[String],
    branch_name: &str,
    contender_number: usize,
    spec: &RaceContenderSpec,
) -> CreateSessionRequest {
    let label = if spec.model_id.trim().is_empty() {
        spec.provider_id.trim().to_owned()
    } else {
        format!("{}:{}", spec.provider_id.trim(), spec.model_id.trim())
    };
    CreateSessionRequest {
        title: format!("Race #{contender_number} ({label})"),
        project_id: project_id.to_owned(),
        provider_id: spec.provider_id.trim().to_owned(),
        profile_id: spec.profile_id.trim().to_owned(),
        model_id: spec.model_id.trim().to_owned(),
        reasoning_effort: spec.reasoning_effort.trim().to_owned(),
        create_worktree: true,
        branch_name: branch_name.to_owned(),
        initial_prompt: prompt.trim().to_owned(),
        initial_attachment_ids: attachment_ids.to_vec(),
        ..Default::default()
    }
}

fn compute_spec_aggregate_status(tickets: &[TaskTicket]) -> &'static str {
    if tickets.is_empty() {
        return "draft";
    }
    let all_approved = tickets
        .iter()
        .all(|t| t.state.as_known() == Some(TaskTicketState::TASK_TICKET_STATE_APPROVED));
    if all_approved {
        return "completed";
    }
    let any_failed = tickets
        .iter()
        .any(|t| t.state.as_known() == Some(TaskTicketState::TASK_TICKET_STATE_FAILED));
    let any_active = tickets.iter().any(|t| {
        matches!(
            t.state.as_known(),
            Some(
                TaskTicketState::TASK_TICKET_STATE_IN_PROGRESS
                    | TaskTicketState::TASK_TICKET_STATE_READY_FOR_REVIEW
            )
        )
    });
    if any_failed && !any_active {
        "failed"
    } else {
        "executing"
    }
}

fn compose_ticket_worker_prompt(spec: &TaskSpec, ticket: &TaskTicket) -> String {
    format!(
        "# Shared TaskSpec: {}\n\n{}\n\n## Assigned Ticket `{}`: {}\n\n{}",
        spec.title.trim(),
        spec.spec_markdown.trim(),
        ticket.ticket_id.trim(),
        ticket.title.trim(),
        ticket.description.trim()
    )
}

fn compose_ticket_reviewer_prompt(spec: &TaskSpec, ticket: &TaskTicket) -> String {
    format!(
        "You are the cross-provider read-only reviewer for ticket `{}` ({}).\n\n## Specification\n{}\n\n## Ticket Scope\n{}\n\nInspect the worker branch diff against base and emit a structured `PASS` or `CHANGES_REQUESTED` verdict with file/line findings.",
        ticket.ticket_id.trim(),
        ticket.title.trim(),
        spec.spec_markdown.trim(),
        ticket.description.trim()
    )
}

fn short_suffix(id: &str) -> String {
    let chars: String = id
        .chars()
        .rev()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if chars.is_empty() {
        "id".to_owned()
    } else {
        chars.to_ascii_lowercase()
    }
}

async fn collect_git_numstat(worktree: &Path, base_branch: &str) -> Option<(u32, u32, u32)> {
    if !tokio::fs::metadata(worktree)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        return None;
    }
    let mut args = vec![
        "-C".to_owned(),
        worktree.to_string_lossy().into_owned(),
        "diff".to_owned(),
        "--numstat".to_owned(),
    ];
    if base_branch.trim().is_empty() {
        args.push("HEAD".to_owned());
    } else {
        args.push(base_branch.trim().to_owned());
    }
    let out = tokio::process::Command::new("git")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut files = 0u32;
    let mut insertions = 0u32;
    let mut deletions = 0u32;
    for line in stdout.lines().filter(|l| !l.trim().is_empty()) {
        let mut cols = line.split('\t');
        let added = cols.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        let removed = cols.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        files = files.saturating_add(1);
        insertions = insertions.saturating_add(added);
        deletions = deletions.saturating_add(removed);
    }
    Some((files, insertions, deletions))
}

async fn prune_worktree_dir_if_safe(worktree_path: &str) {
    let path = Path::new(worktree_path);
    // Defense in depth: only prune directories residing inside a `/.worktree/` parent directory.
    let inside_worktree_dir = path
        .parent()
        .and_then(|p| p.file_name())
        .is_some_and(|name| name == ".worktree");
    if inside_worktree_dir {
        let _ = tokio::fs::remove_dir_all(path).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::Mutex;

    use soramux_core::agent::AgentCatalog;
    use soramux_core::proto::ClusterRef;
    use soramux_runtime::host::HostDriver;
    use soramux_storage::{HotStore, SqliteStore};
    use soramux_transport::{LocalEndpoint, PeerIdentity, PeerPqPolicy, SessionTokenAuthority};
    use tempfile::TempDir;
    use tokio::sync::watch;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::adapter_installer::AdapterInstaller;
    use crate::context::{Ctx, Federation, OciSettings, SharedCtx, Tunables};

    async fn build_test_ctx(dir: &TempDir) -> SharedCtx {
        let data_dir = dir.path().to_path_buf();
        let sqlite = SqliteStore::open(&data_dir.join("soramux.db"))
            .await
            .unwrap();
        let hot = HotStore::open(&data_dir.join("hot.redb")).unwrap();
        let identity = Arc::new(PeerIdentity::load_or_create(&data_dir).unwrap());
        let (_tx, catalog_rx) = watch::channel(Arc::new(AgentCatalog::builtin_default()));
        let installer = Arc::new(AdapterInstaller::new(Arc::new(
            crate::registry::WebPkiRegistryFetcher::with_extra_roots(None).unwrap(),
        )));

        Arc::new(Ctx {
            ns: format!("test-{}", uuid::Uuid::now_v7()),
            cluster: ClusterRef {
                cluster_id: "local".to_owned(),
                display_name: "Local Test".to_owned(),
                os: "linux".to_owned(),
                arch: "x86_64".to_owned(),
                ..Default::default()
            },
            data_dir: data_dir.clone(),
            browse_roots: Vec::new(),
            home_dir: None,
            endpoint: LocalEndpoint::Unix(data_dir.join("test.sock")),
            sqlite,
            hot,
            tokens: SessionTokenAuthority::new().unwrap(),
            web_token: None,
            web_no_auth: true,
            driver: HostDriver::new(),
            oci: OciSettings::default(),
            shutdown: CancellationToken::new(),
            tunables: Tunables {
                session_token_ttl: Duration::from_secs(3600),
                agent_start_timeout: Duration::from_secs(5),
                mcp_command: None,
                shutdown_grace: Duration::from_secs(2),
            },
            federation: Federation {
                identity,
                advertise_url: None,
                pairing_token: None,
                pq_policy: PeerPqPolicy::default(),
                probe_interval: Duration::from_secs(60),
            },
            catalog_rx,
            adapter_installer: installer,
            profile_fs_locks: Mutex::new(HashMap::new()),
        })
    }

    fn ticket(id: &str, deps: &[&str], state: TaskTicketState) -> TaskTicket {
        TaskTicket {
            ticket_id: id.to_owned(),
            title: format!("Ticket {id}"),
            description: format!("Implement {id}"),
            depends_on_ticket_ids: deps.iter().map(|d| (*d).to_owned()).collect(),
            assigned_provider_id: "claude_code".to_owned(),
            state: state.into(),
            ..Default::default()
        }
    }

    #[test]
    fn dag_validation_rejects_cycles_self_loops_duplicates_and_unknown_deps() {
        let valid = vec![
            ticket("t1", &[], TaskTicketState::TASK_TICKET_STATE_PENDING),
            ticket("t2", &["t1"], TaskTicketState::TASK_TICKET_STATE_PENDING),
            ticket(
                "t3",
                &["t1", "t2"],
                TaskTicketState::TASK_TICKET_STATE_PENDING,
            ),
        ];
        assert_eq!(validate_ticket_dag(&valid).unwrap(), vec!["t1", "t2", "t3"]);

        // 3-node cycle: t1 -> t3 -> t2 -> t1
        let cycle = vec![
            ticket("t1", &["t3"], TaskTicketState::TASK_TICKET_STATE_PENDING),
            ticket("t2", &["t1"], TaskTicketState::TASK_TICKET_STATE_PENDING),
            ticket("t3", &["t2"], TaskTicketState::TASK_TICKET_STATE_PENDING),
        ];
        let err = validate_ticket_dag(&cycle).unwrap_err();
        assert!(matches!(err, DaemonError::InvalidArgument(_)));
        assert!(err.to_string().contains("cycle"));

        // Self-loop
        let self_loop = vec![ticket(
            "t1",
            &["t1"],
            TaskTicketState::TASK_TICKET_STATE_PENDING,
        )];
        assert!(validate_ticket_dag(&self_loop).is_err());

        // Unknown dependency
        let missing = vec![ticket(
            "t1",
            &["ghost"],
            TaskTicketState::TASK_TICKET_STATE_PENDING,
        )];
        assert!(validate_ticket_dag(&missing).is_err());

        // Duplicate ticket IDs
        let dup = vec![
            ticket("t1", &[], TaskTicketState::TASK_TICKET_STATE_PENDING),
            ticket("t1", &[], TaskTicketState::TASK_TICKET_STATE_PENDING),
        ];
        assert!(validate_ticket_dag(&dup).is_err());
    }

    #[test]
    fn topological_ready_ticket_selection_and_cross_provider_review_cap() {
        let mut tickets = vec![
            ticket("core", &[], TaskTicketState::TASK_TICKET_STATE_PENDING),
            ticket(
                "daemon",
                &["core"],
                TaskTicketState::TASK_TICKET_STATE_PENDING,
            ),
            ticket(
                "webui",
                &["core", "daemon"],
                TaskTicketState::TASK_TICKET_STATE_PENDING,
            ),
        ];

        // Initially only `core` (index 0) has all dependencies satisfied.
        assert_eq!(ready_ticket_indices(&tickets), vec![0]);

        // While `core` is IN_PROGRESS, no new tickets are ready.
        tickets[0].state = TaskTicketState::TASK_TICKET_STATE_IN_PROGRESS.into();
        assert_eq!(ready_ticket_indices(&tickets), Vec::<usize>::new());

        // Cross-provider reviewer picks a distinct provider from `claude_code`.
        let providers = vec![
            ("claude_code".to_owned(), "claude-sonnet-4-6".to_owned()),
            ("codex".to_owned(), "gpt-5.3-codex".to_owned()),
        ];
        let (reviewer_provider, reviewer_model) =
            select_cross_provider_reviewer(&tickets[0], &providers);
        assert_eq!(reviewer_provider, "codex");
        assert_eq!(reviewer_model, "gpt-5.3-codex");

        // Auto-review round 1 & 2 wake worker; round 3 escalates to human!
        assert_eq!(
            apply_cross_review_verdict(&mut tickets[0], false, "Missing DST test"),
            CrossReviewOutcome::WakeWorkerForRevision { round: 1 }
        );
        assert_eq!(
            apply_cross_review_verdict(&mut tickets[0], false, "Still missing edge case"),
            CrossReviewOutcome::WakeWorkerForRevision { round: 2 }
        );
        assert_eq!(
            apply_cross_review_verdict(&mut tickets[0], false, "Needs architectural decision"),
            CrossReviewOutcome::EscalateToHuman { round: 3 }
        );

        // Once `core` passes review (`APPROVED`), `daemon` (index 1) becomes ready!
        assert_eq!(
            apply_cross_review_verdict(&mut tickets[0], true, "PASS"),
            CrossReviewOutcome::Approved
        );
        assert_eq!(ready_ticket_indices(&tickets), vec![1]);

        // Once `daemon` is also `APPROVED`, `webui` (index 2) becomes ready!
        tickets[1].state = TaskTicketState::TASK_TICKET_STATE_APPROVED.into();
        assert_eq!(ready_ticket_indices(&tickets), vec![2]);
    }

    #[tokio::test]
    async fn select_race_winner_promotes_winner_and_prunes_only_loser_worktrees() {
        let dir = TempDir::new().unwrap();
        let ctx = build_test_ctx(&dir).await;
        let rpc_handler = CoordinationRpc::new(&ctx);

        // Validate contender bounds (2..=5).
        let single = StartRaceRequest {
            project_id: "proj-1".to_owned(),
            prompt: "Optimize parser".to_owned(),
            contenders: vec![RaceContenderSpec {
                provider_id: "claude_code".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(validate_start_race_request(&single).is_err());

        // Create two isolated `.worktree/` directories representing 2 parallel contenders.
        let wt_root = dir.path().join("repo").join(".worktree");
        let winner_wt = wt_root.join("race-abc-1");
        let loser_wt = wt_root.join("race-abc-2");
        tokio::fs::create_dir_all(&winner_wt).await.unwrap();
        tokio::fs::create_dir_all(&loser_wt).await.unwrap();

        let race = RaceGroup {
            race_id: "race-abc".to_owned(),
            project_id: String::new(),
            prompt: "Fix race condition".to_owned(),
            base_branch: "main".to_owned(),
            verification_action_id: "test".to_owned(),
            status: "ready_to_pick".to_owned(),
            winner_session_id: String::new(),
            contenders: vec![
                RaceContenderStatus {
                    session_id: "sess-win".to_owned(),
                    provider_id: "claude_code".to_owned(),
                    worktree_path: winner_wt.to_string_lossy().into_owned(),
                    branch_name: "race/abc-1".to_owned(),
                    status: SessionStatus::SESSION_STATUS_IDLE.into(),
                    duration_ms: 12_000,
                    files_changed: 2,
                    insertions: 30,
                    deletions: 5,
                    verification_exit_code: Some(0),
                    ..Default::default()
                },
                RaceContenderStatus {
                    session_id: "sess-lose".to_owned(),
                    provider_id: "codex".to_owned(),
                    worktree_path: loser_wt.to_string_lossy().into_owned(),
                    branch_name: "race/abc-2".to_owned(),
                    status: SessionStatus::SESSION_STATUS_IDLE.into(),
                    duration_ms: 18_000,
                    files_changed: 3,
                    insertions: 44,
                    deletions: 10,
                    verification_exit_code: Some(1),
                    ..Default::default()
                },
            ],
            created_unix_ms: 1_000,
            updated_unix_ms: 2_000,
            ..Default::default()
        };
        ctx.sqlite.upsert_race_group(&race).await.unwrap();

        let updated = rpc_handler
            .select_race_winner_inner(SelectRaceWinnerRequest {
                race_id: "race-abc".to_owned(),
                winner_session_id: "sess-win".to_owned(),
                prune_losers: true,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(updated.status, "winner_selected");
        assert_eq!(updated.winner_session_id, "sess-win");
        // Winning worktree MUST remain intact; losing worktree MUST be pruned!
        assert!(tokio::fs::metadata(&winner_wt).await.is_ok());
        assert!(tokio::fs::metadata(&loser_wt).await.is_err());
    }
}
