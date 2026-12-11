//! `AutomationService`: autonomous bots, Markdown memory, HMAC webhook verification,
//! unified issue triage, and PR CI watch (ADR 0020).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use connectrpc::{ConnectError, RequestContext, ServiceRequest, ServiceResult};
use hmac::{Hmac, Mac as _};
use http::HeaderMap;
use http_body_util::{BodyExt as _, Full};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use sha2::{Digest as _, Sha256};
use soramux_core::cron::CronSchedule;
use soramux_core::proto::__buffa::oneof::daemon_event::Payload;
use soramux_core::proto::{
    AutomationBot, AutomationRun, BotMemoryFiles, CreateSessionRequest, DeleteBotRequest, Empty,
    ExternalIssue, GetBotMemoryFilesRequest, ListAutomationRunsRequest, ListAutomationRunsResponse,
    ListBotsRequest, ListBotsResponse, ListProjectIssuesRequest, ListProjectIssuesResponse,
    PrWatchStatus, RuntimeKind, RuntimeMode, SetSessionPrWatchRequest,
    StartSessionFromIssueRequest, StartSessionFromIssueResponse, TriggerBotNowRequest, TriggerKind,
    UpdateBotMemoryFilesRequest, UpsertBotRequest,
};
use soramux_core::storage::{ProjectStore as _, SessionStore as _};
use soramux_proto::connect::soramux::v1::AutomationService;
use soramux_storage::SqliteStore;
use subtle::ConstantTimeEq as _;

use crate::actors::is_terminal_status;
use crate::actors::session_supervisor::SessionSupervisorMsg;
use crate::context::{SharedCtx, call, now_ms};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::{Caller, rpc};

/// Maximum size in bytes for `<data_dir>/bots/<slug>/SOUL.md` and `MEMORY.md` (64 KiB).
pub const MAX_BOT_MEMORY_BYTES: usize = 64 * 1024;
/// Maximum allowed clock skew for inbound webhook timestamps (300 seconds).
pub const WEBHOOK_MAX_SKEW_SECONDS: i64 = 300;
/// Retention window for deduplicated webhook delivery IDs (24 hours).
pub const WEBHOOK_DEDUP_RETENTION_MS: i64 = 24 * 60 * 60 * 1_000;
/// Timeout for forge CLI (`gh` / `glab`) and `Linear` GraphQL issue queries.
const ISSUE_QUERY_TIMEOUT: Duration = Duration::from_secs(10);

type HmacSha256 = Hmac<Sha256>;

/// Verified inbound webhook delivery metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedWebhookDelivery {
    /// Canonical provider name (`"github"`, `"linear"`, `"slack"`).
    pub provider: &'static str,
    /// Deduplicated delivery identifier.
    pub delivery_id: String,
}

/// `AutomationService` implementation.
#[derive(Debug)]
pub struct AutomationRpc {
    pub(crate) ctx: SharedCtx,
}

impl AutomationRpc {
    pub(crate) fn new(ctx: &SharedCtx) -> Self {
        Self { ctx: ctx.clone() }
    }

    fn require_operator(ctx: &RequestContext) -> Result<(), ConnectError> {
        match Caller::of(ctx) {
            Caller::Operator | Caller::Peer(_) => Ok(()),
            Caller::Agent(_) | Caller::PairingPeer { .. } => Err(ConnectError::permission_denied(
                "procedure is restricted to operators",
            )),
        }
    }

    async fn upsert_bot_inner(&self, req: UpsertBotRequest) -> DaemonResult<AutomationBot> {
        let mut bot = req
            .bot
            .into_option()
            .ok_or_else(|| DaemonError::invalid("bot is required"))?;
        let name = bot.name.trim().to_owned();
        if name.is_empty() {
            return Err(DaemonError::invalid("bot name is required"));
        }
        bot.name = name;

        let raw_slug = if bot.slug.trim().is_empty() {
            derive_slug(&bot.name)
        } else {
            bot.slug.trim().to_ascii_lowercase()
        };
        validate_bot_slug(&raw_slug)?;
        bot.slug = raw_slug;

        if bot.bot_id.trim().is_empty() {
            bot.bot_id = format!("bot-{}", uuid::Uuid::now_v7());
        } else {
            bot.bot_id = bot.bot_id.trim().to_owned();
        }

        if let Some(existing_by_slug) = self
            .ctx
            .sqlite
            .get_automation_bot_by_slug(&bot.slug)
            .await?
            && existing_by_slug.bot_id != bot.bot_id
        {
            return Err(DaemonError::AlreadyExists(format!(
                "bot slug `{}` is already in use",
                bot.slug
            )));
        }

        let default_runtime = self
            .resolve_project_default_runtime(&bot.project_id)
            .await?;
        let (runtime_kind, runtime_mode) = enforce_unattended_runtime_policy(
            bot.runtime_kind
                .as_known()
                .unwrap_or(RuntimeKind::RUNTIME_KIND_UNSPECIFIED),
            bot.runtime_mode
                .as_known()
                .unwrap_or(RuntimeMode::RUNTIME_MODE_UNSPECIFIED),
            default_runtime,
        )?;
        bot.runtime_kind = runtime_kind.into();
        bot.runtime_mode = runtime_mode.into();

        let trigger = match bot.trigger_kind.as_known() {
            None | Some(TriggerKind::TRIGGER_KIND_UNSPECIFIED) => TriggerKind::TRIGGER_KIND_MANUAL,
            Some(other) => other,
        };
        bot.trigger_kind = trigger.into();
        bot.timezone = normalize_timezone(&bot.timezone);
        bot.concurrency_policy = normalize_concurrency_policy(&bot.concurrency_policy)?;

        let now = now_ms();
        bot.next_run_unix_ms = compute_bot_next_run(&bot, trigger, now)?;

        if let Some(prev) = self.ctx.sqlite.get_automation_bot(&bot.bot_id).await?
            && bot.last_run_unix_ms == 0
        {
            bot.last_run_unix_ms = prev.last_run_unix_ms;
        }

        let (secret_opt, hash_opt) = if req.webhook_secret.is_empty() {
            (None, None)
        } else {
            let digest = sha256_hex(req.webhook_secret.as_bytes());
            (Some(req.webhook_secret.as_str()), Some(digest))
        };

        self.ctx
            .sqlite
            .upsert_automation_bot(&bot, secret_opt, hash_opt.as_deref(), now)
            .await?;

        let dir = bot_dir(&self.ctx.data_dir, &bot.slug)?;
        tokio::fs::create_dir_all(&dir).await.map_err(|e| {
            DaemonError::Internal(format!("create bot dir `{}`: {e}", dir.display()))
        })?;

        Ok(bot)
    }

    async fn resolve_project_default_runtime(&self, project_id: &str) -> DaemonResult<RuntimeKind> {
        let trimmed = project_id.trim();
        if trimmed.is_empty() {
            return Ok(RuntimeKind::RUNTIME_KIND_HOST);
        }
        let project = self
            .ctx
            .sqlite
            .get_project(trimmed)
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("project `{trimmed}` not found")))?;
        Ok(match project.default_runtime.as_known() {
            None | Some(RuntimeKind::RUNTIME_KIND_UNSPECIFIED) => RuntimeKind::RUNTIME_KIND_HOST,
            Some(kind) => kind,
        })
    }

    async fn read_bot_files(&self, bot_id: &str) -> DaemonResult<(AutomationBot, BotMemoryFiles)> {
        let trimmed = bot_id.trim();
        if trimmed.is_empty() {
            return Err(DaemonError::invalid("bot_id is required"));
        }
        let bot = self
            .ctx
            .sqlite
            .get_automation_bot(trimmed)
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("bot `{trimmed}` not found")))?;
        let dir = bot_dir(&self.ctx.data_dir, &bot.slug)?;
        let soul = read_optional_bounded_markdown(&dir.join("SOUL.md")).await?;
        let memory = read_optional_bounded_markdown(&dir.join("MEMORY.md")).await?;
        Ok((
            bot,
            BotMemoryFiles {
                bot_id: trimmed.to_owned(),
                soul_markdown: soul,
                memory_markdown: memory,
                ..Default::default()
            },
        ))
    }

    async fn update_bot_files_inner(
        &self,
        req: UpdateBotMemoryFilesRequest,
    ) -> DaemonResult<BotMemoryFiles> {
        let (bot, mut files) = self.read_bot_files(&req.bot_id).await?;
        let dir = bot_dir(&self.ctx.data_dir, &bot.slug)?;
        tokio::fs::create_dir_all(&dir).await.map_err(|e| {
            DaemonError::Internal(format!("create bot dir `{}`: {e}", dir.display()))
        })?;

        if let Some(soul) = req.soul_markdown {
            validate_markdown_size("SOUL.md", &soul)?;
            write_markdown_atomic(&dir.join("SOUL.md"), &soul).await?;
            files.soul_markdown = soul;
        }
        if let Some(memory) = req.memory_markdown {
            validate_markdown_size("MEMORY.md", &memory)?;
            write_markdown_atomic(&dir.join("MEMORY.md"), &memory).await?;
            files.memory_markdown = memory;
        }
        Ok(files)
    }

    async fn trigger_bot_inner(&self, req: TriggerBotNowRequest) -> DaemonResult<AutomationRun> {
        let (mut bot, files) = self.read_bot_files(&req.bot_id).await?;
        let now = now_ms();
        let run_id = format!("run-{}", uuid::Uuid::now_v7());

        if bot.concurrency_policy == "skip_if_running"
            && self.has_active_bot_run(&bot.bot_id).await?
        {
            let skipped = AutomationRun {
                run_id,
                bot_id: bot.bot_id.clone(),
                session_id: String::new(),
                trigger_kind: TriggerKind::TRIGGER_KIND_MANUAL.into(),
                status: "skipped".to_owned(),
                started_unix_ms: now,
                completed_unix_ms: now,
                summary: "Skipped because an existing run is still active".to_owned(),
                ..Default::default()
            };
            self.ctx.sqlite.upsert_automation_run(&skipped).await?;
            self.ctx
                .publish(Payload::AutomationRunUpdated(Box::new(skipped.clone())));
            return Ok(skipped);
        }

        let (trigger_kind, resolved_task_prompt) = self
            .resolve_trigger_payload(
                &bot.bot_id,
                req.prompt_override.trim(),
                &bot.prompt_template,
                now,
            )
            .await?;
        let prompt = compose_bot_prompt(
            &files.soul_markdown,
            &files.memory_markdown,
            &resolved_task_prompt,
        );
        let short_run = short_id_suffix(&run_id);
        let branch_name = if bot.create_worktree {
            format!("bot/{}-{short_run}", bot.slug)
        } else {
            String::new()
        };

        let create_req = CreateSessionRequest {
            title: format!("Bot: {}", bot.name),
            project_id: bot.project_id.clone(),
            provider_id: bot.provider_id.clone(),
            profile_id: bot.profile_id.clone(),
            model_id: bot.model_id.clone(),
            reasoning_effort: bot.reasoning_effort.clone(),
            runtime_kind: bot.runtime_kind,
            runtime_mode: bot.runtime_mode,
            create_worktree: bot.create_worktree,
            branch_name,
            initial_prompt: prompt,
            ..Default::default()
        };

        let run = match self.spawn_session_via_supervisor(create_req).await {
            Ok(session) => AutomationRun {
                run_id,
                bot_id: bot.bot_id.clone(),
                session_id: session.session_id.clone(),
                trigger_kind: trigger_kind.into(),
                status: "running".to_owned(),
                started_unix_ms: now,
                completed_unix_ms: 0,
                summary: format!("Started session {}", session.session_id),
                ..Default::default()
            },
            Err(err) => AutomationRun {
                run_id,
                bot_id: bot.bot_id.clone(),
                session_id: String::new(),
                trigger_kind: trigger_kind.into(),
                status: "failed".to_owned(),
                started_unix_ms: now,
                completed_unix_ms: now,
                summary: err.to_string(),
                ..Default::default()
            },
        };

        bot.last_run_unix_ms = now;
        let trigger = bot
            .trigger_kind
            .as_known()
            .unwrap_or(TriggerKind::TRIGGER_KIND_MANUAL);
        if let Ok(next) = compute_bot_next_run(&bot, trigger, now) {
            bot.next_run_unix_ms = next;
        }
        self.ctx
            .sqlite
            .upsert_automation_bot(&bot, None, None, now)
            .await?;
        self.ctx.sqlite.upsert_automation_run(&run).await?;
        self.ctx
            .publish(Payload::AutomationRunUpdated(Box::new(run.clone())));
        Ok(run)
    }

    async fn resolve_trigger_payload(
        &self,
        bot_id: &str,
        prompt_override: &str,
        prompt_template: &str,
        now_unix_ms: i64,
    ) -> DaemonResult<(TriggerKind, String)> {
        if prompt_override.starts_with('{')
            && let Ok(env) = serde_json::from_str::<serde_json::Value>(prompt_override)
            && env
                .get("soramux_webhook_v1")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        {
            let mut headers = HeaderMap::new();
            if let Some(hdr_obj) = env.get("headers").and_then(serde_json::Value::as_object) {
                for (k, v) in hdr_obj {
                    if let (Ok(hname), Some(vstr)) = (
                        http::header::HeaderName::from_bytes(k.as_bytes()),
                        v.as_str(),
                    ) && let Ok(hval) = http::header::HeaderValue::from_str(vstr)
                    {
                        headers.insert(hname, hval);
                    }
                }
            }
            let body_str = env
                .get("body")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let verified = verify_webhook_delivery(
                &self.ctx.sqlite,
                bot_id,
                &headers,
                body_str.as_bytes(),
                now_unix_ms,
            )
            .await?;
            let rendered = format!(
                "{prompt_template}\n\n## Verified Inbound Webhook ({}, delivery `{}`)\n```json\n{body_str}\n```",
                verified.provider, verified.delivery_id
            );
            return Ok((TriggerKind::TRIGGER_KIND_WEBHOOK, rendered));
        }

        let text = if prompt_override.is_empty() {
            prompt_template.to_owned()
        } else {
            prompt_override.to_owned()
        };
        Ok((TriggerKind::TRIGGER_KIND_MANUAL, text))
    }

    async fn has_active_bot_run(&self, bot_id: &str) -> DaemonResult<bool> {
        let recent = self.ctx.sqlite.list_automation_runs(bot_id, 20).await?;
        for item in recent {
            if item.status == "running"
                && !item.session_id.is_empty()
                && let Some(sess) = self.ctx.sqlite.get_session(&item.session_id).await?
            {
                let status = sess
                    .status
                    .as_known()
                    .unwrap_or(soramux_core::proto::SessionStatus::SESSION_STATUS_UNSPECIFIED);
                if !is_terminal_status(status) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    async fn spawn_session_via_supervisor(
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

    async fn list_issues_inner(
        &self,
        req: ListProjectIssuesRequest,
    ) -> DaemonResult<ListProjectIssuesResponse> {
        let project_id = req.project_id.trim();
        if project_id.is_empty() {
            return Err(DaemonError::invalid("project_id is required"));
        }
        let project = self
            .ctx
            .sqlite
            .get_project(project_id)
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("project `{project_id}` not found")))?;

        let limit = match req.limit {
            0 => 25,
            n => n.min(100),
        };
        let requested_source = req.source.trim().to_ascii_lowercase();
        let effective_source = if requested_source.is_empty() {
            detect_issue_source(Path::new(&project.repo_root)).await
        } else {
            requested_source
        };

        let issues = match effective_source.as_str() {
            "github" => {
                fetch_github_issues(Path::new(&project.repo_root), req.query.trim(), limit).await
            }
            "gitlab" => {
                fetch_gitlab_issues(Path::new(&project.repo_root), req.query.trim(), limit).await
            }
            "linear" => fetch_linear_issues(req.query.trim(), limit).await,
            other => {
                return Err(DaemonError::invalid(format!(
                    "unsupported issue source `{other}`; expected `github`, `gitlab`, or `linear`"
                )));
            }
        };

        Ok(ListProjectIssuesResponse {
            issues,
            ..Default::default()
        })
    }

    async fn start_from_issue_inner(
        &self,
        req: StartSessionFromIssueRequest,
    ) -> DaemonResult<StartSessionFromIssueResponse> {
        let project_id = req.project_id.trim();
        if project_id.is_empty() {
            return Err(DaemonError::invalid("project_id is required"));
        }
        let _project = self
            .ctx
            .sqlite
            .get_project(project_id)
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("project `{project_id}` not found")))?;

        let issue = req
            .issue
            .into_option()
            .ok_or_else(|| DaemonError::invalid("issue is required"))?;
        if issue.external_id.trim().is_empty() || issue.title.trim().is_empty() {
            return Err(DaemonError::invalid(
                "issue external_id and title are required",
            ));
        }

        let branch_name = derive_issue_branch_name(&issue.external_id, &issue.title);
        let initial_prompt = compose_issue_prompt(&issue);
        let create_req = CreateSessionRequest {
            title: truncate_title(&format!(
                "{}: {}",
                issue.external_id.trim(),
                issue.title.trim()
            )),
            project_id: project_id.to_owned(),
            provider_id: req.provider_id,
            profile_id: req.profile_id,
            model_id: req.model_id,
            reasoning_effort: req.reasoning_effort,
            create_worktree: req.create_worktree,
            branch_name: branch_name.clone(),
            initial_prompt,
            ..Default::default()
        };

        let session = self.spawn_session_via_supervisor(create_req).await?;
        let effective_branch = if session.git_branch.is_empty() {
            branch_name
        } else {
            session.git_branch
        };
        Ok(StartSessionFromIssueResponse {
            session_id: session.session_id,
            working_dir: session.working_dir,
            branch_name: effective_branch,
            ..Default::default()
        })
    }

    async fn set_pr_watch_inner(
        &self,
        req: SetSessionPrWatchRequest,
    ) -> DaemonResult<PrWatchStatus> {
        let session_id = req.session_id.trim();
        if session_id.is_empty() {
            return Err(DaemonError::invalid("session_id is required"));
        }
        if self.ctx.sqlite.get_session(session_id).await?.is_none() {
            return Err(DaemonError::not_found(format!(
                "session `{session_id}` not found"
            )));
        }
        let existing = self
            .ctx
            .sqlite
            .get_session_pr_watch(session_id)
            .await?
            .map(|(status, _)| status);

        let status = PrWatchStatus {
            session_id: session_id.to_owned(),
            enabled: req.enabled,
            last_ci_status: existing
                .as_ref()
                .map_or_else(String::new, |s| s.last_ci_status.clone()),
            last_checked_unix_ms: existing.as_ref().map_or(0, |s| s.last_checked_unix_ms),
            wakeups_triggered: existing.as_ref().map_or(0, |s| s.wakeups_triggered),
            ..Default::default()
        };
        self.ctx
            .sqlite
            .upsert_session_pr_watch(&status, req.poll_interval_seconds, now_ms())
            .await?;
        Ok(status)
    }
}

#[allow(
    refining_impl_trait,
    clippy::unused_async_trait_impl,
    reason = "handlers return owned response messages, which implement Encodable"
)]
impl AutomationService for AutomationRpc {
    async fn list_bots(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ListBotsRequest>,
    ) -> ServiceResult<ListBotsResponse> {
        Self::require_operator(&ctx)?;
        let req = request.to_owned_message();
        let res = async {
            let bots = self
                .ctx
                .sqlite
                .list_automation_bots(req.project_id.trim())
                .await?;
            Ok(ListBotsResponse {
                bots,
                ..Default::default()
            })
        }
        .await;
        rpc(res)
    }

    async fn upsert_bot(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, UpsertBotRequest>,
    ) -> ServiceResult<AutomationBot> {
        Self::require_operator(&ctx)?;
        let req = request.to_owned_message();
        rpc(self.upsert_bot_inner(req).await)
    }

    async fn delete_bot(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, DeleteBotRequest>,
    ) -> ServiceResult<Empty> {
        Self::require_operator(&ctx)?;
        let req = request.to_owned_message();
        let res = async {
            let bot_id = req.bot_id.trim();
            if bot_id.is_empty() {
                return Err(DaemonError::invalid("bot_id is required"));
            }
            let removed = self.ctx.sqlite.delete_automation_bot(bot_id).await?;
            if removed {
                Ok(Empty::default())
            } else {
                Err(DaemonError::not_found(format!("bot `{bot_id}` not found")))
            }
        }
        .await;
        rpc(res)
    }

    async fn get_bot_memory_files(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, GetBotMemoryFilesRequest>,
    ) -> ServiceResult<BotMemoryFiles> {
        Self::require_operator(&ctx)?;
        let req = request.to_owned_message();
        let res = self
            .read_bot_files(&req.bot_id)
            .await
            .map(|(_, files)| files);
        rpc(res)
    }

    async fn update_bot_memory_files(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, UpdateBotMemoryFilesRequest>,
    ) -> ServiceResult<BotMemoryFiles> {
        Self::require_operator(&ctx)?;
        let req = request.to_owned_message();
        rpc(self.update_bot_files_inner(req).await)
    }

    async fn trigger_bot_now(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, TriggerBotNowRequest>,
    ) -> ServiceResult<AutomationRun> {
        Self::require_operator(&ctx)?;
        let req = request.to_owned_message();
        rpc(self.trigger_bot_inner(req).await)
    }

    async fn list_automation_runs(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ListAutomationRunsRequest>,
    ) -> ServiceResult<ListAutomationRunsResponse> {
        Self::require_operator(&ctx)?;
        let req = request.to_owned_message();
        let res = async {
            let runs = self
                .ctx
                .sqlite
                .list_automation_runs(req.bot_id.trim(), req.limit)
                .await?;
            Ok(ListAutomationRunsResponse {
                runs,
                ..Default::default()
            })
        }
        .await;
        rpc(res)
    }

    async fn list_project_issues(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, ListProjectIssuesRequest>,
    ) -> ServiceResult<ListProjectIssuesResponse> {
        Self::require_operator(&ctx)?;
        let req = request.to_owned_message();
        rpc(self.list_issues_inner(req).await)
    }

    async fn start_session_from_issue(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, StartSessionFromIssueRequest>,
    ) -> ServiceResult<StartSessionFromIssueResponse> {
        Self::require_operator(&ctx)?;
        let req = request.to_owned_message();
        rpc(self.start_from_issue_inner(req).await)
    }

    async fn set_session_pr_watch(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, SetSessionPrWatchRequest>,
    ) -> ServiceResult<PrWatchStatus> {
        Self::require_operator(&ctx)?;
        let req = request.to_owned_message();
        rpc(self.set_pr_watch_inner(req).await)
    }
}

// ---------------------------------------------------------------------------------------------
// Pure Policy, Bot Memory Confinement & Webhook HMAC-SHA256 Verifier
// ---------------------------------------------------------------------------------------------

/// Enforces ADR 0020 least-privilege unattended execution:
/// rejects `RUNTIME_MODE_FULL_ACCESS` on `RUNTIME_KIND_HOST`, and defaults `UNSPECIFIED` mode to
/// `AUTO` for isolated container runtimes or `APPROVAL_REQUIRED` on host/other runtimes.
///
/// # Errors
/// Returns [`DaemonError::InvalidArgument`] when `RUNTIME_KIND_HOST` is paired with
/// `RUNTIME_MODE_FULL_ACCESS`.
pub fn enforce_unattended_runtime_policy(
    requested_kind: RuntimeKind,
    requested_mode: RuntimeMode,
    project_default_kind: RuntimeKind,
) -> DaemonResult<(RuntimeKind, RuntimeMode)> {
    let kind = match requested_kind {
        RuntimeKind::RUNTIME_KIND_UNSPECIFIED => match project_default_kind {
            RuntimeKind::RUNTIME_KIND_UNSPECIFIED => RuntimeKind::RUNTIME_KIND_HOST,
            other => other,
        },
        other => other,
    };

    let mode = match requested_mode {
        RuntimeMode::RUNTIME_MODE_UNSPECIFIED => match kind {
            RuntimeKind::RUNTIME_KIND_PODMAN
            | RuntimeKind::RUNTIME_KIND_DOCKER
            | RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER => RuntimeMode::RUNTIME_MODE_AUTO,
            _ => RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED,
        },
        other => other,
    };

    if kind == RuntimeKind::RUNTIME_KIND_HOST && mode == RuntimeMode::RUNTIME_MODE_FULL_ACCESS {
        return Err(DaemonError::invalid(
            "unattended bots on RUNTIME_KIND_HOST cannot use RUNTIME_MODE_FULL_ACCESS; use an isolated container runtime or RUNTIME_MODE_APPROVAL_REQUIRED",
        ));
    }

    Ok((kind, mode))
}

fn compute_bot_next_run(
    bot: &AutomationBot,
    trigger: TriggerKind,
    now_unix_ms: i64,
) -> DaemonResult<i64> {
    if trigger == TriggerKind::TRIGGER_KIND_CRON {
        if bot.cron_expr.trim().is_empty() {
            return Err(DaemonError::invalid(
                "cron_expr is required when trigger_kind is TRIGGER_KIND_CRON",
            ));
        }
        let schedule = CronSchedule::parse(&bot.cron_expr)?;
        let next = schedule.next_after(now_unix_ms, &bot.timezone)?;
        Ok(if bot.enabled { next } else { 0 })
    } else if !bot.cron_expr.trim().is_empty() {
        let schedule = CronSchedule::parse(&bot.cron_expr)?;
        let next = schedule.next_after(now_unix_ms, &bot.timezone)?;
        Ok(if bot.enabled { next } else { 0 })
    } else {
        Ok(0)
    }
}

fn normalize_timezone(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "UTC".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn normalize_concurrency_policy(raw: &str) -> DaemonResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok("skip_if_running".to_owned());
    }
    let normalized = trimmed.to_ascii_lowercase();
    match normalized.as_str() {
        "skip_if_running" | "queue" | "parallel_worktree" => Ok(normalized),
        _ => Err(DaemonError::invalid(format!(
            "invalid concurrency_policy `{trimmed}`; expected `skip_if_running`, `queue`, or `parallel_worktree`"
        ))),
    }
}

/// Validates a bot slug (`[a-z0-9][a-z0-9_-]{0,62}`, no path separators or traversal).
///
/// # Errors
/// Returns [`DaemonError::InvalidArgument`] if the slug is empty, too long, or contains disallowed
/// characters.
pub fn validate_bot_slug(slug: &str) -> DaemonResult<()> {
    if slug.is_empty() || slug.len() > 63 {
        return Err(DaemonError::invalid(
            "bot slug must be between 1 and 63 characters",
        ));
    }
    let mut chars = slug.chars();
    let Some(first) = chars.next() else {
        return Err(DaemonError::invalid("bot slug cannot be empty"));
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(DaemonError::invalid(
            "bot slug must start with a lowercase ASCII letter or digit",
        ));
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return Err(DaemonError::invalid(
            "bot slug may only contain lowercase ASCII letters, digits, `-`, and `_`",
        ));
    }
    Ok(())
}

/// Derives a clean lowercase kebab-case slug from free-form text.
#[must_use]
pub fn derive_slug(input: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "bot".to_owned()
    } else {
        slug
    }
}

/// Derives a git-ref-safe branch name `fix/<external_id>-<title_slug>` for an external issue.
#[must_use]
pub fn derive_issue_branch_name(external_id: &str, title: &str) -> String {
    let id_slug = derive_slug(external_id);
    let title_slug = derive_slug(title);
    format!("fix/{id_slug}-{title_slug}")
}

fn bot_dir(data_dir: &Path, slug: &str) -> DaemonResult<PathBuf> {
    validate_bot_slug(slug)?;
    Ok(data_dir.join("bots").join(slug))
}

fn validate_markdown_size(file_name: &str, content: &str) -> DaemonResult<()> {
    if content.len() > MAX_BOT_MEMORY_BYTES {
        return Err(DaemonError::invalid(format!(
            "`{file_name}` is {} bytes; maximum allowed size is {MAX_BOT_MEMORY_BYTES} bytes (64 KiB)",
            content.len()
        )));
    }
    Ok(())
}

async fn read_optional_bounded_markdown(path: &Path) -> DaemonResult<String> {
    match tokio::fs::read(path).await {
        Ok(bytes) => {
            let capped = if bytes.len() > MAX_BOT_MEMORY_BYTES {
                &bytes[..MAX_BOT_MEMORY_BYTES]
            } else {
                &bytes[..]
            };
            Ok(String::from_utf8_lossy(capped).into_owned())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(DaemonError::Internal(format!(
            "read `{}`: {err}",
            path.display()
        ))),
    }
}

async fn write_markdown_atomic(path: &Path, content: &str) -> DaemonResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| DaemonError::Internal("missing bot dir parent".to_owned()))?;
    let tmp = parent.join(format!(".tmp-{}.md", uuid::Uuid::now_v7()));
    tokio::fs::write(&tmp, content.as_bytes())
        .await
        .map_err(|e| DaemonError::Internal(format!("write `{}`: {e}", tmp.display())))?;
    if let Err(err) = tokio::fs::rename(&tmp, path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(DaemonError::Internal(format!(
            "rename `{}`: {err}",
            path.display()
        )));
    }
    Ok(())
}

/// Composes the session initial prompt by injecting `SOUL.md` and `MEMORY.md` before the task.
#[must_use]
pub fn compose_bot_prompt(soul_md: &str, memory_md: &str, task_prompt: &str) -> String {
    let mut sections = Vec::new();
    if !soul_md.trim().is_empty() {
        sections.push(format!("<bot_soul>\n{}\n</bot_soul>", soul_md.trim()));
    }
    if !memory_md.trim().is_empty() {
        sections.push(format!("<bot_memory>\n{}\n</bot_memory>", memory_md.trim()));
    }
    let body = if task_prompt.trim().is_empty() {
        "Execute your scheduled autonomous bot run according to SOUL.md and MEMORY.md."
    } else {
        task_prompt.trim()
    };
    sections.push(body.to_owned());
    sections.join("\n\n")
}

fn compose_issue_prompt(issue: &ExternalIssue) -> String {
    use std::fmt::Write as _;
    let mut out = format!(
        "Resolve {} issue {}: {}\n",
        if issue.source.is_empty() {
            "external"
        } else {
            issue.source.as_str()
        },
        issue.external_id.trim(),
        issue.title.trim()
    );
    if !issue.url.trim().is_empty() {
        let _ = writeln!(out, "URL: {}", issue.url.trim());
    }
    if !issue.labels.is_empty() {
        let _ = writeln!(out, "Labels: {}", issue.labels.join(", "));
    }
    if !issue.body_markdown.trim().is_empty() {
        let _ = write!(
            out,
            "\n## Issue Description\n{}\n",
            issue.body_markdown.trim()
        );
    }
    out
}

fn truncate_title(raw: &str) -> String {
    const MAX_CHARS: usize = 180;
    if raw.chars().count() <= MAX_CHARS {
        raw.to_owned()
    } else {
        let mut s: String = raw.chars().take(MAX_CHARS - 1).collect();
        s.push('…');
        s
    }
}

fn short_id_suffix(id: &str) -> String {
    let alnum: String = id
        .chars()
        .rev()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if alnum.is_empty() {
        "run".to_owned()
    } else {
        alnum.to_ascii_lowercase()
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(&digest)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
    }
    out
}

fn decode_hex_32(hex_str: &str) -> Option<[u8; 32]> {
    if hex_str.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let bytes = hex_str.as_bytes();
    for (idx, slot) in out.iter_mut().enumerate() {
        let hi = (bytes[idx * 2] as char).to_digit(16)?;
        let lo = (bytes[idx * 2 + 1] as char).to_digit(16)?;
        *slot = u8::try_from((hi << 4) | lo).ok()?;
    }
    Some(out)
}

/// Verifies an inbound webhook delivery using constant-time HMAC-SHA256 (`hmac::Hmac<Sha256>` +
/// `subtle::ConstantTimeEq`), enforces the 300-second replay timestamp window, and deduplicates
/// `(bot_id, delivery_id)` in `SQLite` `webhook_deliveries` (ADR 0020).
///
/// Supported providers & headers:
/// - **GitHub**: `X-Hub-Signature-256: sha256=<hex>` + `X-GitHub-Delivery` (and optional
///   `X-Webhook-Timestamp`).
/// - **Linear**: `Linear-Signature: <hex>` (or `sha256=<hex>`) + `Linear-Delivery` + JSON
///   `webhookTimestamp` (or `X-Webhook-Timestamp`).
/// - **Slack**: `X-Slack-Signature: v0=<hex>` + `X-Slack-Request-Timestamp` (signed over
///   `v0:<timestamp>:<body>`).
///
/// # Errors
/// Returns [`DaemonError::Unauthenticated`] on missing/invalid HMAC signatures or expired
/// timestamps, [`DaemonError::AlreadyExists`] on replayed delivery IDs, or [`DaemonError::NotFound`]
/// if `bot_id` has no configured webhook secret.
pub async fn verify_webhook_delivery(
    sqlite: &SqliteStore,
    bot_id: &str,
    headers: &HeaderMap,
    body: &[u8],
    now_unix_ms: i64,
) -> DaemonResult<VerifiedWebhookDelivery> {
    let (secret, _) = sqlite
        .get_automation_bot_webhook_secret(bot_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("bot `{bot_id}` not found")))?;
    if secret.is_empty() {
        return Err(DaemonError::Unauthenticated(
            "bot has no configured webhook secret".to_owned(),
        ));
    }

    let verified = if let Some(slack_sig) = header_str(headers, "x-slack-signature") {
        verify_slack_hmac(&secret, headers, slack_sig, body, now_unix_ms)?
    } else if let Some(gh_sig) = header_str(headers, "x-hub-signature-256") {
        verify_github_hmac(&secret, headers, gh_sig, body, now_unix_ms)?
    } else if let Some(linear_sig) = header_str(headers, "linear-signature") {
        verify_linear_hmac(&secret, headers, linear_sig, body, now_unix_ms)?
    } else {
        return Err(DaemonError::Unauthenticated(
            "missing webhook signature header (`X-Hub-Signature-256`, `Linear-Signature`, or `X-Slack-Signature`)".to_owned(),
        ));
    };

    let fresh = sqlite
        .record_webhook_delivery(
            bot_id,
            &verified.delivery_id,
            now_unix_ms,
            WEBHOOK_DEDUP_RETENTION_MS,
        )
        .await?;
    if !fresh {
        return Err(DaemonError::AlreadyExists(format!(
            "duplicate webhook delivery `{}` rejected",
            verified.delivery_id
        )));
    }

    Ok(verified)
}

fn verify_github_hmac(
    secret: &str,
    headers: &HeaderMap,
    sig_header: &str,
    body: &[u8],
    now_unix_ms: i64,
) -> DaemonResult<VerifiedWebhookDelivery> {
    let hex_part = sig_header.trim().strip_prefix("sha256=").ok_or_else(|| {
        DaemonError::Unauthenticated("X-Hub-Signature-256 must start with `sha256=`".to_owned())
    })?;
    verify_constant_time_hmac(secret.as_bytes(), &[body], hex_part)?;

    if let Some(ts_raw) = header_str(headers, "x-webhook-timestamp") {
        verify_timestamp_str(ts_raw, now_unix_ms)?;
    }

    let delivery_id = header_str(headers, "x-github-delivery")
        .or_else(|| header_str(headers, "x-webhook-delivery"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DaemonError::Unauthenticated("missing `X-GitHub-Delivery` header".to_owned())
        })?
        .to_owned();

    Ok(VerifiedWebhookDelivery {
        provider: "github",
        delivery_id,
    })
}

fn verify_linear_hmac(
    secret: &str,
    headers: &HeaderMap,
    sig_header: &str,
    body: &[u8],
    now_unix_ms: i64,
) -> DaemonResult<VerifiedWebhookDelivery> {
    let trimmed = sig_header.trim();
    let hex_part = trimmed.strip_prefix("sha256=").unwrap_or(trimmed);
    verify_constant_time_hmac(secret.as_bytes(), &[body], hex_part)?;

    if let Some(ts_raw) = header_str(headers, "x-webhook-timestamp") {
        verify_timestamp_str(ts_raw, now_unix_ms)?;
    }
    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(ts_val) = json
            .get("webhookTimestamp")
            .and_then(serde_json::Value::as_i64)
    {
        verify_timestamp_epoch(ts_val, now_unix_ms)?;
    }

    let delivery_id = header_str(headers, "linear-delivery")
        .or_else(|| header_str(headers, "x-webhook-delivery"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DaemonError::Unauthenticated("missing `Linear-Delivery` header".to_owned()))?
        .to_owned();

    Ok(VerifiedWebhookDelivery {
        provider: "linear",
        delivery_id,
    })
}

fn verify_slack_hmac(
    secret: &str,
    headers: &HeaderMap,
    sig_header: &str,
    body: &[u8],
    now_unix_ms: i64,
) -> DaemonResult<VerifiedWebhookDelivery> {
    let hex_part = sig_header.trim().strip_prefix("v0=").ok_or_else(|| {
        DaemonError::Unauthenticated("X-Slack-Signature must start with `v0=`".to_owned())
    })?;
    let ts_raw = header_str(headers, "x-slack-request-timestamp")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DaemonError::Unauthenticated("missing `X-Slack-Request-Timestamp` header".to_owned())
        })?;
    verify_timestamp_str(ts_raw, now_unix_ms)?;

    verify_constant_time_hmac(
        secret.as_bytes(),
        &[b"v0:", ts_raw.as_bytes(), b":", body],
        hex_part,
    )?;

    let delivery_id = header_str(headers, "x-slack-delivery-id")
        .or_else(|| header_str(headers, "x-webhook-delivery"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || format!("slack:{ts_raw}:{}", hex_part.to_ascii_lowercase()),
            str::to_owned,
        );

    Ok(VerifiedWebhookDelivery {
        provider: "slack",
        delivery_id,
    })
}

fn verify_constant_time_hmac(
    secret: &[u8],
    chunks: &[&[u8]],
    presented_hex: &str,
) -> DaemonResult<()> {
    let Some(presented) = decode_hex_32(presented_hex) else {
        return Err(DaemonError::Unauthenticated(
            "malformed HMAC-SHA256 hex digest".to_owned(),
        ));
    };
    let mut mac = HmacSha256::new_from_slice(secret)
        .map_err(|_| DaemonError::Internal("HMAC key initialization failed".to_owned()))?;
    for chunk in chunks {
        mac.update(chunk);
    }
    let expected = mac.finalize().into_bytes();
    if bool::from(expected.as_slice().ct_eq(&presented)) {
        Ok(())
    } else {
        Err(DaemonError::Unauthenticated(
            "webhook HMAC-SHA256 signature mismatch".to_owned(),
        ))
    }
}

fn verify_timestamp_str(raw: &str, now_unix_ms: i64) -> DaemonResult<()> {
    let parsed: i64 = raw
        .trim()
        .parse()
        .map_err(|_| DaemonError::Unauthenticated(format!("invalid webhook timestamp `{raw}`")))?;
    verify_timestamp_epoch(parsed, now_unix_ms)
}

fn verify_timestamp_epoch(epoch_sec_or_ms: i64, now_unix_ms: i64) -> DaemonResult<()> {
    // Values >= 10^11 are Unix milliseconds; smaller positive values are Unix seconds.
    let ts_ms = if epoch_sec_or_ms >= 100_000_000_000 {
        epoch_sec_or_ms
    } else {
        epoch_sec_or_ms.saturating_mul(1_000)
    };
    let skew_ms = (now_unix_ms - ts_ms).abs();
    let max_skew_ms = WEBHOOK_MAX_SKEW_SECONDS * 1_000;
    if skew_ms > max_skew_ms {
        return Err(DaemonError::Unauthenticated(format!(
            "webhook timestamp skew {skew_ms}ms exceeds {max_skew_ms}ms replay window"
        )));
    }
    Ok(())
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

// ---------------------------------------------------------------------------------------------
// Unified Issue Hub Providers (`gh`, `glab`, `Linear` GraphQL)
// ---------------------------------------------------------------------------------------------

async fn detect_issue_source(repo_root: &Path) -> String {
    let out = tokio::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["remote", "get-url", "origin"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await;
    if let Ok(output) = out
        && output.status.success()
    {
        let remote = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
        if remote.contains("gitlab") {
            return "gitlab".to_owned();
        }
        if remote.contains("github") {
            return "github".to_owned();
        }
    }
    if std::env::var("LINEAR_API_KEY").is_ok_and(|v| !v.trim().is_empty()) {
        return "linear".to_owned();
    }
    "github".to_owned()
}

async fn run_cli_json(repo_root: &Path, program: &str, args: &[String]) -> Option<Vec<u8>> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .current_dir(repo_root)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let Ok(Ok(output)) = tokio::time::timeout(ISSUE_QUERY_TIMEOUT, cmd.output()).await else {
        tracing::debug!(program, "issue CLI invocation timed out or binary missing");
        return None;
    };
    if output.status.success() {
        Some(output.stdout)
    } else {
        tracing::debug!(
            program,
            stderr = %String::from_utf8_lossy(&output.stderr).trim(),
            "issue CLI returned non-zero status"
        );
        None
    }
}

async fn fetch_github_issues(repo_root: &Path, query: &str, limit: u32) -> Vec<ExternalIssue> {
    let mut args = vec![
        "issue".to_owned(),
        "list".to_owned(),
        "--json".to_owned(),
        "number,title,body,url,state,labels,assignees,updatedAt".to_owned(),
        "--limit".to_owned(),
        limit.to_string(),
    ];
    if !query.is_empty() {
        args.push("--search".to_owned());
        args.push(query.to_owned());
    }
    let Some(stdout) = run_cli_json(repo_root, "gh", &args).await else {
        return Vec::new();
    };
    parse_github_issues_json(&stdout)
}

async fn fetch_gitlab_issues(repo_root: &Path, query: &str, limit: u32) -> Vec<ExternalIssue> {
    let mut args = vec![
        "issue".to_owned(),
        "list".to_owned(),
        "-F".to_owned(),
        "json".to_owned(),
        "--per-page".to_owned(),
        limit.to_string(),
    ];
    if !query.is_empty() {
        args.push("--search".to_owned());
        args.push(query.to_owned());
    }
    let Some(stdout) = run_cli_json(repo_root, "glab", &args).await else {
        return Vec::new();
    };
    parse_gitlab_issues_json(&stdout)
}

async fn fetch_linear_issues(query: &str, limit: u32) -> Vec<ExternalIssue> {
    let Ok(api_key) = std::env::var("LINEAR_API_KEY") else {
        return Vec::new();
    };
    let trimmed_key = api_key.trim();
    if trimmed_key.is_empty() {
        return Vec::new();
    }

    let payload = serde_json::json!({
        "query": "query SoramuxIssues($first: Int!) { issues(first: $first) { nodes { identifier title description url updatedAt state { name } assignee { name } labels { nodes { name } } } } }",
        "variables": { "first": limit }
    });
    let Ok(body_bytes) = serde_json::to_vec(&payload) else {
        return Vec::new();
    };

    let Some(resp_bytes) = post_linear_graphql(trimmed_key, body_bytes).await else {
        return Vec::new();
    };
    let mut issues = parse_linear_issues_json(&resp_bytes);
    if !query.is_empty() {
        let needle = query.to_ascii_lowercase();
        issues.retain(|issue| {
            issue.title.to_ascii_lowercase().contains(&needle)
                || issue.external_id.to_ascii_lowercase().contains(&needle)
                || issue.body_markdown.to_ascii_lowercase().contains(&needle)
        });
    }
    issues
}

async fn post_linear_graphql(api_key: &str, body_bytes: Vec<u8>) -> Option<Vec<u8>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls_config =
        rustls::ClientConfig::builder_with_provider(soramux_transport::webpki_crypto_provider())
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(roots)
            .with_no_client_auth();
    let https = HttpsConnectorBuilder::new()
        .with_tls_config(tls_config)
        .https_only()
        .enable_http1()
        .enable_http2()
        .build();
    let client: Client<_, Full<buffa::bytes::Bytes>> =
        Client::builder(TokioExecutor::new()).build(https);

    let req = http::Request::builder()
        .method(http::Method::POST)
        .uri("https://api.linear.app/graphql")
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::AUTHORIZATION, api_key)
        .header(
            http::header::USER_AGENT,
            format!("soramuxd/{}", env!("CARGO_PKG_VERSION")),
        )
        .body(Full::new(buffa::bytes::Bytes::from(body_bytes)))
        .ok()?;

    let Ok(Ok(resp)) = tokio::time::timeout(ISSUE_QUERY_TIMEOUT, client.request(req)).await else {
        return None;
    };
    if !resp.status().is_success() {
        return None;
    }
    let collected = tokio::time::timeout(ISSUE_QUERY_TIMEOUT, resp.into_body().collect())
        .await
        .ok()?
        .ok()?;
    Some(collected.to_bytes().to_vec())
}

/// Parses `gh issue list --json ...` stdout into [`ExternalIssue`] entries.
#[must_use]
pub fn parse_github_issues_json(raw: &[u8]) -> Vec<ExternalIssue> {
    let Ok(items) = serde_json::from_slice::<Vec<serde_json::Value>>(raw) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| {
            let number = item.get("number")?.as_u64()?;
            let title = item.get("title")?.as_str()?.to_owned();
            let body = item
                .get("body")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let url = item
                .get("url")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let state = item
                .get("state")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("OPEN")
                .to_owned();
            let labels = item
                .get("labels")
                .and_then(serde_json::Value::as_array)
                .map_or_default(|arr| {
                    arr.iter()
                        .filter_map(|l| {
                            l.get("name")
                                .and_then(serde_json::Value::as_str)
                                .or_else(|| l.as_str())
                                .map(str::to_owned)
                        })
                        .collect()
                });
            let assignee = item
                .get("assignees")
                .and_then(serde_json::Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|a| a.get("login").and_then(serde_json::Value::as_str))
                .unwrap_or_default()
                .to_owned();
            let updated_unix_ms = item
                .get("updatedAt")
                .and_then(serde_json::Value::as_str)
                .and_then(parse_rfc3339_ms)
                .unwrap_or(0);

            Some(ExternalIssue {
                source: "github".to_owned(),
                external_id: number.to_string(),
                title,
                body_markdown: body,
                url,
                state,
                labels,
                assignee,
                updated_unix_ms,
                ..Default::default()
            })
        })
        .collect()
}

/// Parses `glab issue list -F json` stdout into [`ExternalIssue`] entries.
#[must_use]
pub fn parse_gitlab_issues_json(raw: &[u8]) -> Vec<ExternalIssue> {
    let Ok(items) = serde_json::from_slice::<Vec<serde_json::Value>>(raw) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| {
            let iid = item.get("iid")?.as_u64()?;
            let title = item.get("title")?.as_str()?.to_owned();
            let body = item
                .get("description")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let url = item
                .get("web_url")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let state = item
                .get("state")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("opened")
                .to_owned();
            let labels = item
                .get("labels")
                .and_then(serde_json::Value::as_array)
                .map_or_default(|arr| {
                    arr.iter()
                        .filter_map(|l| l.as_str().map(str::to_owned))
                        .collect()
                });
            let assignee = item
                .get("assignees")
                .and_then(serde_json::Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|a| a.get("username").and_then(serde_json::Value::as_str))
                .unwrap_or_default()
                .to_owned();
            let updated_unix_ms = item
                .get("updated_at")
                .and_then(serde_json::Value::as_str)
                .and_then(parse_rfc3339_ms)
                .unwrap_or(0);

            Some(ExternalIssue {
                source: "gitlab".to_owned(),
                external_id: iid.to_string(),
                title,
                body_markdown: body,
                url,
                state,
                labels,
                assignee,
                updated_unix_ms,
                ..Default::default()
            })
        })
        .collect()
}

/// Parses `Linear` GraphQL `issues.nodes` response JSON into [`ExternalIssue`] entries.
#[must_use]
pub fn parse_linear_issues_json(raw: &[u8]) -> Vec<ExternalIssue> {
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let Some(nodes) = doc
        .get("data")
        .and_then(|d| d.get("issues"))
        .and_then(|i| i.get("nodes"))
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    nodes
        .iter()
        .filter_map(|node| {
            let id = node.get("identifier")?.as_str()?.to_owned();
            let title = node.get("title")?.as_str()?.to_owned();
            let body = node
                .get("description")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let url = node
                .get("url")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let state = node
                .get("state")
                .and_then(|s| s.get("name"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Todo")
                .to_owned();
            let assignee = node
                .get("assignee")
                .and_then(|a| a.get("name"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let labels = node
                .get("labels")
                .and_then(|l| l.get("nodes"))
                .and_then(serde_json::Value::as_array)
                .map_or_default(|arr| {
                    arr.iter()
                        .filter_map(|l| l.get("name").and_then(serde_json::Value::as_str))
                        .map(str::to_owned)
                        .collect()
                });
            let updated_unix_ms = node
                .get("updatedAt")
                .and_then(serde_json::Value::as_str)
                .and_then(parse_rfc3339_ms)
                .unwrap_or(0);

            Some(ExternalIssue {
                source: "linear".to_owned(),
                external_id: id,
                title,
                body_markdown: body,
                url,
                state,
                labels,
                assignee,
                updated_unix_ms,
                ..Default::default()
            })
        })
        .collect()
}

fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    raw.parse::<jiff::Timestamp>()
        .ok()
        .map(jiff::Timestamp::as_millisecond)
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;
    use tempfile::TempDir;

    use super::*;

    fn sign_hmac_hex(secret: &str, parts: &[&[u8]]) -> String {
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        for p in parts {
            mac.update(p);
        }
        hex_encode(&mac.finalize().into_bytes())
    }

    async fn store_with_webhook_bot(secret: &str) -> (TempDir, SqliteStore) {
        let dir = TempDir::new().unwrap();
        let store = SqliteStore::open(&dir.path().join("soramux.db"))
            .await
            .unwrap();
        let bot = AutomationBot {
            bot_id: "bot-wh".to_owned(),
            slug: "ci-healer".to_owned(),
            name: "CI Healer".to_owned(),
            runtime_kind: RuntimeKind::RUNTIME_KIND_PODMAN.into(),
            runtime_mode: RuntimeMode::RUNTIME_MODE_AUTO.into(),
            trigger_kind: TriggerKind::TRIGGER_KIND_WEBHOOK.into(),
            enabled: true,
            ..Default::default()
        };
        let hash = sha256_hex(secret.as_bytes());
        store
            .upsert_automation_bot(&bot, Some(secret), Some(&hash), 1_000)
            .await
            .unwrap();
        (dir, store)
    }

    #[test]
    fn enforces_least_privilege_unattended_guard_and_slug_rules() {
        // Host + FULL_ACCESS MUST be rejected!
        let rejected = enforce_unattended_runtime_policy(
            RuntimeKind::RUNTIME_KIND_HOST,
            RuntimeMode::RUNTIME_MODE_FULL_ACCESS,
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        assert!(matches!(rejected, Err(DaemonError::InvalidArgument(_))));

        // Unspecified kind on host project + FULL_ACCESS MUST also be rejected!
        let rejected_default = enforce_unattended_runtime_policy(
            RuntimeKind::RUNTIME_KIND_UNSPECIFIED,
            RuntimeMode::RUNTIME_MODE_FULL_ACCESS,
            RuntimeKind::RUNTIME_KIND_HOST,
        );
        assert!(matches!(
            rejected_default,
            Err(DaemonError::InvalidArgument(_))
        ));

        // Unspecified mode defaults to APPROVAL_REQUIRED on host, AUTO on Podman.
        assert_eq!(
            enforce_unattended_runtime_policy(
                RuntimeKind::RUNTIME_KIND_HOST,
                RuntimeMode::RUNTIME_MODE_UNSPECIFIED,
                RuntimeKind::RUNTIME_KIND_HOST,
            )
            .unwrap(),
            (
                RuntimeKind::RUNTIME_KIND_HOST,
                RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED
            )
        );
        assert_eq!(
            enforce_unattended_runtime_policy(
                RuntimeKind::RUNTIME_KIND_PODMAN,
                RuntimeMode::RUNTIME_MODE_UNSPECIFIED,
                RuntimeKind::RUNTIME_KIND_HOST,
            )
            .unwrap(),
            (
                RuntimeKind::RUNTIME_KIND_PODMAN,
                RuntimeMode::RUNTIME_MODE_AUTO
            )
        );

        // Slug traversal attempts are rejected.
        assert!(validate_bot_slug("../escape").is_err());
        assert!(validate_bot_slug("bad/slug").is_err());
        assert!(validate_bot_slug(".hidden").is_err());
        assert!(validate_bot_slug("nightly-triage_1").is_ok());

        // Issue branch derivation & SOUL/MEMORY prompt injection.
        assert_eq!(
            derive_issue_branch_name("ACME-412", "Fix flaky SQLite pool!"),
            "fix/acme-412-fix-flaky-sqlite-pool"
        );
        let prompt = compose_bot_prompt("# Role\nReviewer", "- Remember lock order", "Audit PR #6");
        assert!(prompt.contains("<bot_soul>\n# Role\nReviewer\n</bot_soul>"));
        assert!(prompt.contains("<bot_memory>\n- Remember lock order\n</bot_memory>"));
        assert!(prompt.ends_with("Audit PR #6"));
    }

    #[tokio::test]
    async fn verifies_github_hmac_and_rejects_tamper_and_replay() {
        let (_dir, store) = store_with_webhook_bot("gh-top-secret").await;
        let body = br#"{"action":"completed","check_run":{"conclusion":"failure"}}"#;
        let sig = format!("sha256={}", sign_hmac_hex("gh-top-secret", &[body]));

        let mut headers = HeaderMap::new();
        headers.insert("x-hub-signature-256", HeaderValue::from_str(&sig).unwrap());
        headers.insert("x-github-delivery", HeaderValue::from_static("gh-deliv-1"));

        let ok = verify_webhook_delivery(&store, "bot-wh", &headers, body, 1_000_000)
            .await
            .unwrap();
        assert_eq!(ok.provider, "github");
        assert_eq!(ok.delivery_id, "gh-deliv-1");

        // Replaying the same delivery ID must be rejected!
        let replay = verify_webhook_delivery(&store, "bot-wh", &headers, body, 1_000_500).await;
        assert!(matches!(replay, Err(DaemonError::AlreadyExists(_))));

        // Tampered payload with a fresh delivery ID must be rejected!
        headers.insert("x-github-delivery", HeaderValue::from_static("gh-deliv-2"));
        let tampered = verify_webhook_delivery(
            &store,
            "bot-wh",
            &headers,
            br#"{"action":"tampered"}"#,
            1_000_500,
        )
        .await;
        assert!(matches!(tampered, Err(DaemonError::Unauthenticated(_))));
    }

    #[tokio::test]
    async fn verifies_slack_v0_and_linear_signatures_and_enforces_300s_window() {
        let (_dir, store) = store_with_webhook_bot("shared-secret").await;
        let now_ms = 1_796_900_000_000i64;
        let now_sec = now_ms / 1_000;

        // Valid Slack v0 signature within 300s window.
        let slack_body = b"token=xy&text=deploy";
        let ts_str = (now_sec - 120).to_string();
        let slack_sig = format!(
            "v0={}",
            sign_hmac_hex(
                "shared-secret",
                &[b"v0:", ts_str.as_bytes(), b":", slack_body]
            )
        );
        let mut slack_headers = HeaderMap::new();
        slack_headers.insert(
            "x-slack-signature",
            HeaderValue::from_str(&slack_sig).unwrap(),
        );
        slack_headers.insert(
            "x-slack-request-timestamp",
            HeaderValue::from_str(&ts_str).unwrap(),
        );
        let verified_slack =
            verify_webhook_delivery(&store, "bot-wh", &slack_headers, slack_body, now_ms)
                .await
                .unwrap();
        assert_eq!(verified_slack.provider, "slack");

        // Expired Slack timestamp (> 300s old) must be rejected even with a valid HMAC!
        let stale_ts = (now_sec - 301).to_string();
        let stale_sig = format!(
            "v0={}",
            sign_hmac_hex(
                "shared-secret",
                &[b"v0:", stale_ts.as_bytes(), b":", slack_body]
            )
        );
        slack_headers.insert(
            "x-slack-signature",
            HeaderValue::from_str(&stale_sig).unwrap(),
        );
        slack_headers.insert(
            "x-slack-request-timestamp",
            HeaderValue::from_str(&stale_ts).unwrap(),
        );
        let expired =
            verify_webhook_delivery(&store, "bot-wh", &slack_headers, slack_body, now_ms).await;
        assert!(matches!(expired, Err(DaemonError::Unauthenticated(_))));

        // Valid Linear webhook + JSON webhookTimestamp check.
        let linear_body = format!(r#"{{"action":"create","webhookTimestamp":{now_ms}}}"#);
        let linear_sig = sign_hmac_hex("shared-secret", &[linear_body.as_bytes()]);
        let mut linear_headers = HeaderMap::new();
        linear_headers.insert(
            "linear-signature",
            HeaderValue::from_str(&linear_sig).unwrap(),
        );
        linear_headers.insert("linear-delivery", HeaderValue::from_static("lin-deliv-1"));
        let verified_linear = verify_webhook_delivery(
            &store,
            "bot-wh",
            &linear_headers,
            linear_body.as_bytes(),
            now_ms,
        )
        .await
        .unwrap();
        assert_eq!(verified_linear.provider, "linear");
    }

    #[test]
    fn parses_github_gitlab_and_linear_issue_payloads() {
        let gh = parse_github_issues_json(
            br#"[{"number":412,"title":"Fix race","body":"Details","url":"https://github.com/o/r/issues/412","state":"OPEN","labels":[{"name":"bug"}],"assignees":[{"login":"keiko233"}],"updatedAt":"2026-12-10T12:00:00Z"}]"#,
        );
        assert_eq!(gh.len(), 1);
        assert_eq!(gh[0].external_id, "412");
        assert_eq!(gh[0].labels, vec!["bug"]);
        assert_eq!(gh[0].assignee, "keiko233");

        let glab = parse_gitlab_issues_json(
            br#"[{"iid":88,"title":"GitLab MR hook","description":"Body","web_url":"https://gitlab.com/o/r/-/issues/88","state":"opened","labels":["automation"],"assignees":[{"username":"keiko"}],"updated_at":"2026-12-10T12:00:00Z"}]"#,
        );
        assert_eq!(glab.len(), 1);
        assert_eq!(glab[0].external_id, "88");
        assert_eq!(glab[0].source, "gitlab");

        let lin = parse_linear_issues_json(
            br#"{"data":{"issues":{"nodes":[{"identifier":"SORA-19","title":"TaskSpec DAG","description":"Spec","url":"https://linear.app/sora/issue/SORA-19","updatedAt":"2026-12-10T12:00:00Z","state":{"name":"In Progress"},"assignee":{"name":"Keiko"},"labels":{"nodes":[{"name":"orchestration"}]}}]}}}"#,
        );
        assert_eq!(lin.len(), 1);
        assert_eq!(lin[0].external_id, "SORA-19");
        assert_eq!(lin[0].source, "linear");
    }
}
