//! `SessionService` (operator only; agent tokens are rejected by the middleware).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use connectrpc::{
    ConnectError, RequestContext, Response, ServiceRequest, ServiceResult, ServiceStream,
};
use futures::StreamExt as _;
use ractor::ActorRef;
use soramux_core::attachment::{
    MAX_ATTACHMENT_BYTES, is_image_mime_type, is_valid_attachment_id, new_attachment_id,
};
use soramux_core::proto::{
    AgentTransport, ArchiveSessionRequest, Attachment, CancelPromptRequest, CreateSessionRequest,
    DaemonEvent, DeleteSessionRequest, Empty, GetAttachmentRequest, GetAttachmentResponse,
    GetSessionRequest, GetTranscriptRequest, GetTranscriptResponse, ListSessionsRequest,
    ListSessionsResponse, RenameSessionRequest, SendPromptRequest, Session, SetSessionModeRequest,
    SetSessionModelRequest, StopSessionRequest, SwitchSessionAccountRequest,
    UploadAttachmentRequest, WatchEventsRequest,
};
use soramux_core::storage::{
    AccountStore as _, AttachmentStore as _, SessionStore as _, TranscriptStore as _,
};
use soramux_proto::connect::soramux::v1::SessionService;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::actors::event_bus::EventBusMsg;
use crate::actors::session::SessionMsg;
use crate::actors::session_supervisor::SessionSupervisorMsg;
use crate::attachment_store::{
    attachments_root, read_payload, sha256_hex, validate_storage_rel_path, write_upload,
};
use crate::context::{SharedCtx, call, call_infallible};
use crate::error::{DaemonError, DaemonResult};
use crate::rpc::rpc;

/// Live `WatchEvents` buffer per subscriber before it is considered lagging.
const EVENT_SINK_CAPACITY: usize = 4_096;
/// Default / maximum `GetTranscript` page size.
const TRANSCRIPT_DEFAULT_LIMIT: u32 = 200;
const TRANSCRIPT_MAX_LIMIT: u32 = 1_000;
/// Longest accepted session title, in characters.
const SESSION_TITLE_MAX_CHARS: usize = 200;

/// Trims and validates a user-supplied session title.
fn validate_title(title: &str) -> DaemonResult<String> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(DaemonError::invalid("title is required"));
    }
    if trimmed.chars().count() > SESSION_TITLE_MAX_CHARS {
        return Err(DaemonError::invalid(format!(
            "title exceeds {SESSION_TITLE_MAX_CHARS} characters"
        )));
    }
    Ok(trimmed.to_owned())
}

/// `SessionService` implementation.
#[derive(Debug)]
pub struct SessionRpc {
    pub(crate) ctx: SharedCtx,
}

/// Resolves the live actor of `session_id`, distinguishing "stopped" from "unknown".
pub(crate) async fn live_session(
    ctx: &SharedCtx,
    session_id: &str,
) -> DaemonResult<ActorRef<SessionMsg>> {
    if session_id.is_empty() {
        return Err(DaemonError::invalid("session_id is required"));
    }
    let supervisor = ctx.sessions()?;
    let found = call_infallible(
        &supervisor,
        |r| SessionSupervisorMsg::Lookup {
            session_id: session_id.to_owned(),
            reply: r,
        },
        None,
    )
    .await?;
    if let Some(actor) = found {
        return Ok(actor);
    }
    match ctx.sqlite.get_session(session_id).await? {
        Some(_) => Err(DaemonError::precondition(format!(
            "session `{session_id}` is not running"
        ))),
        None => Err(DaemonError::not_found(format!(
            "session `{session_id}` not found"
        ))),
    }
}

/// The live tail of a `WatchEvents` stream. It always ends with an `unavailable` error so
/// clients know to resume from their last `seq` (never a silent clean end).
fn live_tail(
    rx: mpsc::Receiver<DaemonEvent>,
    lagged: Arc<AtomicBool>,
    shutdown: CancellationToken,
) -> impl futures::Stream<Item = Result<DaemonEvent, ConnectError>> + Send {
    futures::stream::unfold(Some((rx, lagged, shutdown)), |state| async move {
        let (mut rx, lagged, shutdown) = state?;
        tokio::select! {
            biased;
            () = shutdown.cancelled() => Some((
                Err(ConnectError::unavailable("daemon is shutting down; resume with after_seq")),
                None,
            )),
            event = rx.recv() => if let Some(event) = event {
                Some((Ok(event), Some((rx, lagged, shutdown))))
            } else {
                let msg = if lagged.load(Ordering::Acquire) {
                    "event stream fell behind; resume with after_seq"
                } else {
                    "event stream closed; resume with after_seq"
                };
                Some((Err(ConnectError::unavailable(msg)), None))
            },
        }
    })
}

impl SessionRpc {
    pub(crate) fn new(ctx: &SharedCtx) -> Self {
        Self { ctx: ctx.clone() }
    }

    async fn create(&self, request: CreateSessionRequest) -> DaemonResult<Session> {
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

    /// Whether a live actor is registered for `session_id`.
    async fn is_live(&self, session_id: &str) -> DaemonResult<bool> {
        let supervisor = self.ctx.sessions()?;
        let found = call_infallible(
            &supervisor,
            |r| SessionSupervisorMsg::Lookup {
                session_id: session_id.to_owned(),
                reply: r,
            },
            None,
        )
        .await?;
        Ok(found.is_some())
    }

    async fn stored_session(&self, session_id: &str) -> DaemonResult<Session> {
        self.ctx
            .sqlite
            .get_session(session_id)
            .await?
            .ok_or_else(|| DaemonError::not_found(format!("session `{session_id}` not found")))
    }

    async fn rename(&self, request: RenameSessionRequest) -> DaemonResult<Session> {
        if request.session_id.is_empty() {
            return Err(DaemonError::invalid("session_id is required"));
        }
        let title = validate_title(&request.title)?;
        if self.is_live(&request.session_id).await? {
            let session = live_session(&self.ctx, &request.session_id).await?;
            return call(&session, |r| SessionMsg::Rename { title, reply: r }, None).await;
        }
        self.ctx
            .sqlite
            .rename_session(&request.session_id, &title)
            .await?;
        self.stored_session(&request.session_id).await
    }

    async fn archive(&self, request: ArchiveSessionRequest) -> DaemonResult<Session> {
        if request.session_id.is_empty() {
            return Err(DaemonError::invalid("session_id is required"));
        }
        if self.is_live(&request.session_id).await? {
            return Err(DaemonError::precondition(format!(
                "session `{}` is running; stop it before archiving",
                request.session_id
            )));
        }
        self.ctx
            .sqlite
            .set_session_archived(&request.session_id, request.archived)
            .await?;
        self.stored_session(&request.session_id).await
    }

    async fn delete(&self, request: DeleteSessionRequest) -> DaemonResult<()> {
        if request.session_id.is_empty() {
            return Err(DaemonError::invalid("session_id is required"));
        }
        if self.is_live(&request.session_id).await? {
            let supervisor = self.ctx.sessions()?;
            let timeout = self.ctx.tunables.shutdown_grace + Duration::from_secs(30);
            let session_id = request.session_id.clone();
            call(
                &supervisor,
                |r| SessionSupervisorMsg::Stop {
                    session_id,
                    force_kill: true,
                    cleanup_worktree: false,
                    reply: r,
                },
                Some(timeout),
            )
            .await?;
        }
        self.ctx.sqlite.delete_session(&request.session_id).await?;
        Ok(())
    }

    async fn transcript(
        &self,
        request: GetTranscriptRequest,
    ) -> DaemonResult<GetTranscriptResponse> {
        if self
            .ctx
            .sqlite
            .get_session(&request.session_id)
            .await?
            .is_none()
        {
            return Err(DaemonError::not_found(format!(
                "session `{}` not found",
                request.session_id
            )));
        }
        let limit = match request.limit {
            0 => TRANSCRIPT_DEFAULT_LIMIT,
            n => n.min(TRANSCRIPT_MAX_LIMIT),
        };
        let page = self
            .ctx
            .sqlite
            .list_transcript_after(&request.session_id, request.after_index, limit)
            .await?;
        Ok(GetTranscriptResponse {
            updates: page.updates,
            next_index: page.next_index,
            has_more: page.has_more,
            ..Default::default()
        })
    }

    async fn subscribe(
        &self,
        request: WatchEventsRequest,
    ) -> DaemonResult<impl futures::Stream<Item = Result<DaemonEvent, ConnectError>> + Send + use<>>
    {
        let (sink, rx) = mpsc::channel(EVENT_SINK_CAPACITY);
        let lagged = Arc::new(AtomicBool::new(false));
        let bus = self.ctx.event_bus()?;
        let replay = call(
            &bus,
            |r| EventBusMsg::Subscribe {
                after_seq: request.after_seq,
                session_ids: request.session_ids,
                sink,
                lagged: Arc::clone(&lagged),
                reply: r,
            },
            None,
        )
        .await?;
        let replay = futures::stream::iter(replay.into_iter().map(Ok));
        Ok(replay.chain(live_tail(rx, lagged, self.ctx.shutdown.clone())))
    }

    async fn upload_attachment(
        &self,
        request: UploadAttachmentRequest,
    ) -> DaemonResult<Attachment> {
        if request.data.is_empty() {
            return Err(DaemonError::invalid("attachment data is empty"));
        }
        if request.data.len() > MAX_ATTACHMENT_BYTES {
            return Err(DaemonError::invalid(format!(
                "attachment exceeds the {} MiB limit",
                MAX_ATTACHMENT_BYTES / (1024 * 1024)
            )));
        }
        let attachment_id = new_attachment_id();
        let root = attachments_root(&self.ctx.data_dir);
        let (name, mime_type, storage_rel_path) = write_upload(
            &root,
            &request.name,
            &request.mime_type,
            &attachment_id,
            &request.data,
        )
        .await?;
        validate_storage_rel_path(&storage_rel_path)?;
        let record = soramux_core::attachment::AttachmentRecord {
            attachment_id: attachment_id.clone(),
            name,
            size_bytes: u64::try_from(request.data.len()).map_err(|_| {
                DaemonError::invalid("attachment is too large to represent in metadata")
            })?,
            sha256: sha256_hex(&request.data),
            storage_rel_path,
            is_image: is_image_mime_type(&mime_type),
            mime_type,
            created_unix_ms: crate::context::now_ms(),
        };
        self.ctx.sqlite.insert_attachment(&record).await?;
        Ok(record.to_proto())
    }

    async fn get_attachment(
        &self,
        request: GetAttachmentRequest,
    ) -> DaemonResult<GetAttachmentResponse> {
        if !is_valid_attachment_id(&request.attachment_id) {
            return Err(DaemonError::invalid("invalid attachment_id"));
        }
        let record = self
            .ctx
            .sqlite
            .get_attachment(&request.attachment_id)
            .await?
            .ok_or_else(|| {
                DaemonError::not_found(format!("attachment `{}` not found", request.attachment_id))
            })?;
        let data = read_payload(
            &attachments_root(&self.ctx.data_dir),
            &record.storage_rel_path,
        )
        .await?;
        Ok(GetAttachmentResponse {
            attachment: Some(record.to_proto()).into(),
            data,
            ..Default::default()
        })
    }
}

#[allow(
    refining_impl_trait,
    reason = "handlers return owned response messages, which implement Encodable"
)]
impl SessionService for SessionRpc {
    async fn list_checkpoints(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::ListCheckpointsRequest>,
    ) -> ServiceResult<soramux_core::proto::ListCheckpointsResponse> {
        self.handle_list_checkpoints(&ctx, request).await
    }

    async fn rewind_session(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::RewindSessionRequest>,
    ) -> ServiceResult<Session> {
        self.handle_rewind_session(&ctx, request).await
    }

    async fn enqueue_prompt(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::EnqueuePromptRequest>,
    ) -> ServiceResult<soramux_core::proto::PromptQueueState> {
        self.handle_enqueue_prompt(&ctx, request).await
    }

    async fn update_queued_prompt(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::UpdateQueuedPromptRequest>,
    ) -> ServiceResult<soramux_core::proto::PromptQueueState> {
        self.handle_update_queued_prompt(&ctx, request).await
    }

    async fn delete_queued_prompt(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::DeleteQueuedPromptRequest>,
    ) -> ServiceResult<soramux_core::proto::PromptQueueState> {
        self.handle_delete_queued_prompt(&ctx, request).await
    }

    async fn get_prompt_queue(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::GetPromptQueueRequest>,
    ) -> ServiceResult<soramux_core::proto::PromptQueueState> {
        self.handle_get_prompt_queue(&ctx, request).await
    }

    async fn set_session_goal(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::SetSessionGoalRequest>,
    ) -> ServiceResult<Session> {
        self.handle_set_session_goal(&ctx, request).await
    }

    async fn fork_session(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::ForkSessionRequest>,
    ) -> ServiceResult<Session> {
        self.handle_fork_session(&ctx, request).await
    }

    async fn generate_session_text(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::GenerateSessionTextRequest>,
    ) -> ServiceResult<soramux_core::proto::GenerateSessionTextResponse> {
        self.handle_generate_session_text(&ctx, request).await
    }

    async fn handoff_to_worktree(
        &self,
        ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::HandoffToWorktreeRequest>,
    ) -> ServiceResult<Session> {
        self.handle_handoff_to_worktree(&ctx, request).await
    }

    async fn create_session(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CreateSessionRequest>,
    ) -> ServiceResult<Session> {
        rpc(self.create(request.to_owned_message()).await)
    }

    async fn list_sessions(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ListSessionsRequest>,
    ) -> ServiceResult<ListSessionsResponse> {
        let request = request.to_owned_message();
        let result = self
            .ctx
            .sqlite
            .list_sessions(request.include_stopped, request.include_archived)
            .await
            .map(|sessions| ListSessionsResponse {
                sessions,
                ..Default::default()
            })
            .map_err(DaemonError::from);
        rpc(result)
    }

    async fn get_session(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetSessionRequest>,
    ) -> ServiceResult<Session> {
        let session_id = request.to_owned_message().session_id;
        let result = async {
            self.ctx
                .sqlite
                .get_session(&session_id)
                .await?
                .ok_or_else(|| DaemonError::not_found(format!("session `{session_id}` not found")))
        }
        .await;
        rpc(result)
    }

    async fn stop_session(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, StopSessionRequest>,
    ) -> ServiceResult<Empty> {
        let request = request.to_owned_message();
        let result = async {
            if request.session_id.is_empty() {
                return Err(DaemonError::invalid("session_id is required"));
            }
            let supervisor = self.ctx.sessions()?;
            let timeout = self.ctx.tunables.shutdown_grace + Duration::from_secs(30);
            call(
                &supervisor,
                |r| SessionSupervisorMsg::Stop {
                    session_id: request.session_id,
                    force_kill: request.force_kill,
                    cleanup_worktree: request.cleanup_worktree,
                    reply: r,
                },
                Some(timeout),
            )
            .await
            .map(|()| Empty::default())
        }
        .await;
        rpc(result)
    }

    async fn rename_session(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, RenameSessionRequest>,
    ) -> ServiceResult<Session> {
        rpc(self.rename(request.to_owned_message()).await)
    }

    async fn archive_session(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ArchiveSessionRequest>,
    ) -> ServiceResult<Session> {
        rpc(self.archive(request.to_owned_message()).await)
    }

    async fn delete_session(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, DeleteSessionRequest>,
    ) -> ServiceResult<Empty> {
        rpc(self
            .delete(request.to_owned_message())
            .await
            .map(|()| Empty::default()))
    }

    async fn send_prompt(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SendPromptRequest>,
    ) -> ServiceResult<Empty> {
        let request = request.to_owned_message();
        let result = async {
            let session = live_session(&self.ctx, &request.session_id).await?;
            call(
                &session,
                |r| SessionMsg::SendPrompt { request, reply: r },
                None,
            )
            .await
            .map(|()| Empty::default())
        }
        .await;
        rpc(result)
    }

    async fn switch_session_account(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SwitchSessionAccountRequest>,
    ) -> ServiceResult<Session> {
        let request = request.to_owned_message();
        let result = async {
            let session = live_session(&self.ctx, &request.session_id).await?;
            let snapshot =
                call_infallible(&session, |r| SessionMsg::Snapshot { reply: r }, None).await?;
            if snapshot.transport == AgentTransport::AGENT_TRANSPORT_TERMINAL {
                return Err(DaemonError::precondition(
                    "SwitchSessionAccount is not supported for Terminal sessions",
                ));
            }
            let profile = self
                .ctx
                .sqlite
                .get_profile(&request.new_profile_id)
                .await?
                .ok_or_else(|| {
                    DaemonError::not_found(format!(
                        "profile `{}` not found",
                        request.new_profile_id
                    ))
                })?;
            if profile.provider != snapshot.provider {
                return Err(DaemonError::invalid(
                    "the new profile belongs to a different provider",
                ));
            }
            let timeout = self.ctx.tunables.agent_start_timeout + Duration::from_secs(30);
            call(
                &session,
                |r| SessionMsg::SwitchAccount {
                    profile: Box::new(profile),
                    auto_resume: request.auto_resume,
                    reply: r,
                },
                Some(timeout),
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn cancel_prompt(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, CancelPromptRequest>,
    ) -> ServiceResult<Empty> {
        let session_id = request.to_owned_message().session_id;
        let result = async {
            let session = live_session(&self.ctx, &session_id).await?;
            call(&session, |r| SessionMsg::CancelPrompt { reply: r }, None)
                .await
                .map(|()| Empty::default())
        }
        .await;
        rpc(result)
    }

    async fn set_session_mode(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SetSessionModeRequest>,
    ) -> ServiceResult<Session> {
        let request = request.to_owned_message();
        let result = async {
            let session = live_session(&self.ctx, &request.session_id).await?;
            call(
                &session,
                |r| SessionMsg::SetMode {
                    mode_id: request.mode_id,
                    reply: r,
                },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn set_session_model(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, SetSessionModelRequest>,
    ) -> ServiceResult<Session> {
        let request = request.to_owned_message();
        let result = async {
            let session = live_session(&self.ctx, &request.session_id).await?;
            call(
                &session,
                |r| SessionMsg::SetModel {
                    model_id: request.model_id,
                    reasoning_effort: request.reasoning_effort,
                    reply: r,
                },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }

    async fn get_transcript(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetTranscriptRequest>,
    ) -> ServiceResult<GetTranscriptResponse> {
        rpc(self.transcript(request.to_owned_message()).await)
    }

    async fn upload_attachment(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, UploadAttachmentRequest>,
    ) -> ServiceResult<Attachment> {
        rpc(self.upload_attachment(request.to_owned_message()).await)
    }

    async fn get_attachment(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetAttachmentRequest>,
    ) -> ServiceResult<GetAttachmentResponse> {
        rpc(self.get_attachment(request.to_owned_message()).await)
    }

    async fn watch_events(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, WatchEventsRequest>,
    ) -> ServiceResult<ServiceStream<DaemonEvent>> {
        match self.subscribe(request.to_owned_message()).await {
            Ok(stream) => Ok(Response::stream(stream)),
            Err(error) => Err(error.into()),
        }
    }

    async fn set_session_runtime_mode(
        &self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, soramux_core::proto::SetSessionRuntimeModeRequest>,
    ) -> ServiceResult<Session> {
        let request = request.to_owned_message();
        let result = async {
            let requested = request
                .runtime_mode
                .as_known()
                .unwrap_or(soramux_core::proto::RuntimeMode::RUNTIME_MODE_UNSPECIFIED);
            let runtime_mode = soramux_core::orchestration::resolve_runtime_mode(
                requested,
                soramux_core::orchestration::DEFAULT_HOST_RUNTIME_MODE,
            );
            if let Some(session) = self.ctx.sqlite.get_session(&request.session_id).await?
                && crate::actors::is_terminal_status(crate::actors::status_of(&session))
            {
                return Err(DaemonError::precondition(
                    "cannot change the runtime mode of a terminal session",
                ));
            }
            let live = live_session(&self.ctx, &request.session_id).await?;
            call(
                &live,
                |r| SessionMsg::SetRuntimeMode {
                    runtime_mode,
                    reply: r,
                },
                None,
            )
            .await
        }
        .await;
        rpc(result)
    }
}
