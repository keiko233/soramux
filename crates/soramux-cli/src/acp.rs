//! Northbound ACP agent bridge (`soramux acp`).
//!
//! This exposes a soramuxd-managed session as an ACP agent, so any ACP editor can create and
//! drive sessions through the local socket. The bridge uses the official
//! `agent-client-protocol` SDK (stable protocol v1) and relays ACP `session/update` payloads
//! verbatim from the daemon's transcript (ADR 0006: never re-model ACP).
//!
//! Mapping (docs/protocols/acp-integration.md §2):
//!
//! - `initialize` → `ClusterService.GetClusterInfo` (connectivity check)
//! - `session/new` → registered-project lookup (or registration) + `SessionService.CreateSession`
//! - `session/load` → `GetSession` + paged `GetTranscript` replay
//! - `session/prompt` → `SendPrompt` + `WatchEvents` until `turn_ended`
//! - `session/cancel` → `CancelPrompt`
//! - `session/set_mode` → `SetSessionMode`
//! - `ask_created{PERMISSION}` → `session/request_permission` → `ResolveAsk`

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AgentCapabilities, CancelNotification, ContentBlock, Implementation, InitializeRequest,
    InitializeResponse, LoadSessionRequest, LoadSessionResponse, NewSessionRequest,
    NewSessionResponse, PermissionOption, PermissionOptionKind as AcpPermissionOptionKind,
    PromptRequest, PromptResponse, RequestPermissionOutcome, RequestPermissionRequest,
    SessionConfigOption, SessionModeState, SetSessionModeRequest, SetSessionModeResponse,
    StopReason, ToolCallUpdate, ToolCallUpdateFields,
};
use agent_client_protocol::v1::{ConnectionTo, Responder};
use agent_client_protocol::{Agent, ByteStreams, Client, ErrorCode, JsonRpcNotification};
use anyhow::{anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::compat::{TokioAsyncReadCompatExt as _, TokioAsyncWriteCompatExt as _};
use tokio_util::sync::CancellationToken;

use soramux_sdk::SoramuxClient;
use soramux_sdk::v1::__buffa::oneof::daemon_event::Payload;
use soramux_sdk::v1::{
    AgentProvider, AgentTransport, AskKind, AskOption, AskRequest, CancelPromptRequest,
    CreateSessionRequest, DaemonEvent, Empty, GetSessionRequest, GetTranscriptRequest,
    PermissionOptionKind as ProtoPermissionOptionKind, Project, PromptStopReason,
    RegisterProjectRequest, ResolveAskRequest, RuntimeKind, SendPromptRequest, Session,
    SetSessionModeRequest as ProtoSetSessionModeRequest, WatchEventsRequest,
};

/// ACP transcript page size; the daemon caps `GetTranscript` at 1000.
const TRANSCRIPT_PAGE_SIZE: u32 = 1_000;

/// `session/update` decoded only as far as its envelope: the update itself stays raw JSON so
/// stored transcript entries are relayed byte-for-byte (ADR 0006).
#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcNotification)]
#[notification(method = "session/update")]
struct RawSessionUpdate {
    #[serde(rename = "sessionId")]
    session_id: String,
    update: serde_json::Value,
    #[serde(flatten)]
    rest: serde_json::Map<String, serde_json::Value>,
}

impl RawSessionUpdate {
    fn new(session_id: impl Into<String>, update: serde_json::Value) -> Self {
        Self {
            session_id: session_id.into(),
            update,
            rest: serde_json::Map::new(),
        }
    }
}

/// Shared state for one ACP connection.
#[derive(Debug, Clone)]
struct AcpBridge {
    client: SoramuxClient,
    /// ACP session id → soramux session id. The bridge returns the soramux session id as the
    /// ACP session id, so this also lets `session/load` work after a bridge restart.
    sessions: std::sync::Arc<Mutex<HashMap<String, String>>>,
    /// soramux session id → cancellation token for the in-flight prompt.
    prompts: std::sync::Arc<Mutex<HashMap<String, CancellationToken>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn rpc_internal(message: impl Into<String>) -> agent_client_protocol::Error {
    agent_client_protocol::Error::new(ErrorCode::INTERNAL_ERROR, message.into())
}

fn rpc_invalid_params(message: impl Into<String>) -> agent_client_protocol::Error {
    agent_client_protocol::Error::new(ErrorCode::INVALID_PARAMS, message.into())
}

impl AcpBridge {
    fn new(client: SoramuxClient) -> Self {
        Self {
            client,
            sessions: std::sync::Arc::new(Mutex::new(HashMap::new())),
            prompts: std::sync::Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Resolves an ACP session id to its soramux session id. Unknown ids pass through: the
    /// bridge always advertises soramux ids, so a loaded session survives a bridge restart.
    fn soramux_session_id(&self, acp_session_id: &str) -> String {
        lock(&self.sessions)
            .get(acp_session_id)
            .cloned()
            .unwrap_or_else(|| acp_session_id.to_owned())
    }

    async fn on_initialize(
        &self,
        _request: InitializeRequest,
        responder: Responder<InitializeResponse>,
    ) -> Result<(), agent_client_protocol::Error> {
        self.client
            .get_cluster_info()
            .await
            .map_err(|error| rpc_internal(format!("cannot reach soramuxd: {error}")))?;
        responder.respond(
            InitializeResponse::new(ProtocolVersion::V1)
                .agent_capabilities(AgentCapabilities::new().load_session(true))
                .agent_info(Implementation::new("soramux", env!("CARGO_PKG_VERSION"))),
        )
    }

    async fn on_new_session(
        &self,
        request: NewSessionRequest,
        responder: Responder<NewSessionResponse>,
    ) -> Result<(), agent_client_protocol::Error> {
        match self.create_session(&request).await {
            Ok(response) => responder.respond(response),
            Err(error) => responder.respond_with_error(error),
        }
    }

    async fn create_session(
        &self,
        request: &NewSessionRequest,
    ) -> Result<NewSessionResponse, agent_client_protocol::Error> {
        let cwd = canonical_cwd(&request.cwd).map_err(rpc_invalid_params)?;
        let project_id = self
            .project_id_for_cwd(&cwd)
            .await
            .map_err(|error| rpc_internal(format!("project lookup failed: {error}")))?;
        let (provider_id, provider) = self.default_agent().await.map_err(|error| {
            rpc_internal(format!("cannot determine an agent provider: {error}"))
        })?;
        let session = self
            .client
            .session()
            .create_session(CreateSessionRequest {
                title: project_name(&cwd),
                provider: provider.into(),
                provider_id,
                project_id,
                create_worktree: false,
                transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                ..Default::default()
            })
            .await
            .map_err(|error| rpc_internal(format!("create session failed: {error}")))?
            .into_owned();
        lock(&self.sessions).insert(session.session_id.clone(), session.session_id.clone());
        let response = NewSessionResponse::new(session.session_id.clone())
            .modes(session_modes(&session))
            .config_options(session_config_options(&session));
        Ok(response)
    }

    async fn project_id_for_cwd(&self, cwd: &Path) -> Result<String, String> {
        let projects = self
            .client
            .workspace()
            .list_projects(Empty::default())
            .await
            .map_err(|error| error.to_string())?
            .into_owned()
            .projects;
        if let Some(project) = match_project(cwd, &projects) {
            return Ok(project.project_id.clone());
        }
        let project = self
            .client
            .workspace()
            .register_project(RegisterProjectRequest {
                name: project_name(cwd),
                repo_root: cwd.to_string_lossy().into_owned(),
                default_runtime: RuntimeKind::RUNTIME_KIND_HOST.into(),
                ..Default::default()
            })
            .await
            .map_err(|error| error.to_string())?
            .into_owned();
        Ok(project.project_id)
    }

    async fn default_agent(&self) -> Result<(String, AgentProvider), String> {
        let capabilities = self
            .client
            .list_agent_capabilities()
            .await
            .map_err(|error| error.to_string())?;
        default_agent_from_capabilities(&capabilities.agents).ok_or_else(|| {
            "no ACP-capable agent in the catalog; install an adapter or set `agents.toml`"
                .to_owned()
        })
    }

    async fn on_load_session(
        &self,
        request: LoadSessionRequest,
        responder: Responder<LoadSessionResponse>,
        cx: &ConnectionTo<Client>,
    ) -> Result<(), agent_client_protocol::Error> {
        match self.load_session(&request, cx).await {
            Ok(response) => responder.respond(response),
            Err(error) => responder.respond_with_error(error),
        }
    }

    async fn load_session(
        &self,
        request: &LoadSessionRequest,
        cx: &ConnectionTo<Client>,
    ) -> Result<LoadSessionResponse, agent_client_protocol::Error> {
        let acp_session_id = request.session_id.0.to_string();
        let soramux_session_id = self.soramux_session_id(&acp_session_id);
        let session = self
            .client
            .session()
            .get_session(GetSessionRequest {
                session_id: soramux_session_id,
                ..Default::default()
            })
            .await
            .map_err(|error| rpc_internal(format!("get session failed: {error}")))?
            .into_owned();
        lock(&self.sessions).insert(acp_session_id.clone(), session.session_id.clone());

        let mut after_index = 0;
        loop {
            let page = self
                .client
                .session()
                .get_transcript(GetTranscriptRequest {
                    session_id: session.session_id.clone(),
                    after_index,
                    limit: TRANSCRIPT_PAGE_SIZE,
                    ..Default::default()
                })
                .await
                .map_err(|error| rpc_internal(format!("get transcript failed: {error}")))?
                .into_owned();
            for update in &page.updates {
                send_raw_update(cx, &acp_session_id, &update.update_json)?;
            }
            if !page.has_more {
                break;
            }
            if page.next_index <= after_index {
                return Err(rpc_internal(
                    "transcript pagination did not advance; refusing to loop",
                ));
            }
            after_index = page.next_index;
        }
        Ok(LoadSessionResponse::new()
            .modes(session_modes(&session))
            .config_options(session_config_options(&session)))
    }

    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "the request handler spawns the streaming task and must stay async for trait parity"
    )]
    async fn on_prompt(
        &self,
        request: PromptRequest,
        responder: Responder<PromptResponse>,
        cx: ConnectionTo<Client>,
    ) -> Result<(), agent_client_protocol::Error> {
        let acp_session_id = request.session_id.0.to_string();
        let soramux_session_id = self.soramux_session_id(&acp_session_id);
        let prompt = prompt_to_send_request(&soramux_session_id, &request.prompt)
            .map_err(rpc_invalid_params)?;
        let cancel = CancellationToken::new();
        lock(&self.prompts).insert(soramux_session_id.clone(), cancel.clone());

        let bridge = self.clone();
        let client = self.client.clone();
        let task_cx = cx.clone();
        let task_soramux_session_id = soramux_session_id.clone();
        let task = async move {
            let result = run_prompt(
                &client,
                &task_cx,
                &task_soramux_session_id,
                &acp_session_id,
                prompt,
                cancel,
            )
            .await;
            bridge.finish_prompt(&task_soramux_session_id);
            match result {
                Ok(response) => responder.respond(response),
                Err(error) => {
                    eprintln!(
                        "soramux acp: prompt failed for session {task_soramux_session_id}: {error}"
                    );
                    responder.respond_with_error(rpc_internal(error.to_string()))
                }
            }
        };
        if let Err(error) = cx.spawn(task) {
            self.finish_prompt(&soramux_session_id);
            return Err(rpc_internal(format!("cannot spawn prompt task: {error}")));
        }
        Ok(())
    }

    fn finish_prompt(&self, soramux_session_id: &str) {
        lock(&self.prompts).remove(soramux_session_id);
    }

    async fn on_cancel(
        &self,
        notification: CancelNotification,
    ) -> Result<(), agent_client_protocol::Error> {
        let acp_session_id = notification.session_id.0.to_string();
        let soramux_session_id = self.soramux_session_id(&acp_session_id);
        if let Some(token) = lock(&self.prompts).get(&soramux_session_id).cloned() {
            token.cancel();
        }
        if let Err(error) = self
            .client
            .session()
            .cancel_prompt(CancelPromptRequest {
                session_id: soramux_session_id,
                ..Default::default()
            })
            .await
        {
            eprintln!("soramux acp: session/cancel failed: {error}");
        }
        Ok(())
    }

    async fn on_set_mode(
        &self,
        request: SetSessionModeRequest,
        responder: Responder<SetSessionModeResponse>,
    ) -> Result<(), agent_client_protocol::Error> {
        let acp_session_id = request.session_id.0.to_string();
        let soramux_session_id = self.soramux_session_id(&acp_session_id);
        match self
            .client
            .session()
            .set_session_mode(ProtoSetSessionModeRequest {
                session_id: soramux_session_id,
                mode_id: request.mode_id.0.to_string(),
                ..Default::default()
            })
            .await
        {
            Ok(session) => {
                let session = session.into_owned();
                lock(&self.sessions)
                    .entry(acp_session_id)
                    .or_insert(session.session_id);
                responder.respond(SetSessionModeResponse::new())
            }
            Err(error) => responder
                .respond_with_error(rpc_internal(format!("set session mode failed: {error}"))),
        }
    }
}

async fn run_prompt(
    client: &SoramuxClient,
    cx: &ConnectionTo<Client>,
    soramux_session_id: &str,
    acp_session_id: &str,
    prompt: SendPromptRequest,
    cancel: CancellationToken,
) -> anyhow::Result<PromptResponse> {
    let mut stream = client
        .session()
        .watch_events(WatchEventsRequest {
            after_seq: 0,
            session_ids: vec![soramux_session_id.to_owned()],
            ..Default::default()
        })
        .await
        .map_err(|error| anyhow!("watch events failed: {error}"))?;
    client
        .session()
        .send_prompt(prompt)
        .await
        .map_err(|error| anyhow!("send prompt failed: {error}"))?;

    loop {
        let event = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Ok(PromptResponse::new(StopReason::Cancelled));
            }
            message = stream.message::<DaemonEvent>() => {
                let message = message
                    .map_err(|error| anyhow!("watch events stream failed: {error}"))?
                    .ok_or_else(|| anyhow!("watch events stream ended before turn_ended"))?;
                message.to_owned_message()
            }
        };
        match event.payload {
            Some(Payload::AcpUpdate(update)) if update.session_id == soramux_session_id => {
                send_raw_update(cx, acp_session_id, &update.update_json)
                    .map_err(|error| anyhow!("relay session/update failed: {error}"))?;
            }
            Some(Payload::AskCreated(ask))
                if ask.session_id == soramux_session_id
                    && ask.kind.as_known() == Some(AskKind::ASK_KIND_PERMISSION) =>
            {
                resolve_permission(client, cx, acp_session_id, &ask, &cancel).await?;
            }
            Some(Payload::TurnEnded(turn)) if turn.session_id == soramux_session_id => {
                let reason = turn.stop_reason.as_known().unwrap_or_default();
                if reason == PromptStopReason::PROMPT_STOP_REASON_ERROR {
                    let message = if turn.error_message.is_empty() {
                        "agent turn failed".to_owned()
                    } else {
                        turn.error_message
                    };
                    bail!("{message}");
                }
                return Ok(PromptResponse::new(map_stop_reason(reason)));
            }
            _ => {}
        }
    }
}

async fn resolve_permission(
    client: &SoramuxClient,
    cx: &ConnectionTo<Client>,
    acp_session_id: &str,
    ask: &AskRequest,
    cancel: &CancellationToken,
) -> anyhow::Result<()> {
    let request = RequestPermissionRequest::new(
        acp_session_id.to_owned(),
        parse_tool_call_update(ask),
        map_permission_options(&ask.options),
    );
    let response = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            resolve_ask(client, &ask.ask_id, None, true).await?;
            return Ok(());
        }
        response = cx.send_request(request).block_task() => {
            response.map_err(|error| anyhow!("session/request_permission failed: {error}"))?
        }
    };
    match response.outcome {
        RequestPermissionOutcome::Selected(selected) => {
            resolve_ask(
                client,
                &ask.ask_id,
                Some(selected.option_id.0.to_string()),
                false,
            )
            .await
        }
        _ => resolve_ask(client, &ask.ask_id, None, true).await,
    }
}

async fn resolve_ask(
    client: &SoramuxClient,
    ask_id: &str,
    selected_option_id: Option<String>,
    cancelled: bool,
) -> anyhow::Result<()> {
    client
        .coordination()
        .resolve_ask(ResolveAskRequest {
            ask_id: ask_id.to_owned(),
            selected_option_id: selected_option_id.unwrap_or_default(),
            cancelled,
            ..Default::default()
        })
        .await
        .map_err(|error| anyhow!("resolve ask failed: {error}"))?;
    Ok(())
}

fn send_raw_update(
    cx: &ConnectionTo<Client>,
    acp_session_id: &str,
    update_json: &str,
) -> Result<(), agent_client_protocol::Error> {
    let update = serde_json::from_str(update_json)
        .map_err(|error| rpc_internal(format!("invalid ACP update JSON: {error}")))?;
    cx.send_notification(RawSessionUpdate::new(acp_session_id, update))
        .map_err(|error| rpc_internal(format!("cannot send session/update: {error}")))
}

fn parse_tool_call_update(ask: &AskRequest) -> ToolCallUpdate {
    serde_json::from_str(&ask.acp_tool_call_json).unwrap_or_else(|_| {
        ToolCallUpdate::new(
            ask.ask_id.clone(),
            ToolCallUpdateFields::new().title(ask.question.clone()),
        )
    })
}

fn map_permission_options(options: &[AskOption]) -> Vec<PermissionOption> {
    options
        .iter()
        .map(|option| {
            PermissionOption::new(
                option.option_id.clone(),
                option.label.clone(),
                map_permission_kind(option.permission_kind.as_known().unwrap_or_default()),
            )
        })
        .collect()
}

fn map_permission_kind(kind: ProtoPermissionOptionKind) -> AcpPermissionOptionKind {
    match kind {
        ProtoPermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ONCE
        | ProtoPermissionOptionKind::PERMISSION_OPTION_KIND_UNSPECIFIED => {
            AcpPermissionOptionKind::AllowOnce
        }
        ProtoPermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ALWAYS => {
            AcpPermissionOptionKind::AllowAlways
        }
        ProtoPermissionOptionKind::PERMISSION_OPTION_KIND_REJECT_ONCE => {
            AcpPermissionOptionKind::RejectOnce
        }
        ProtoPermissionOptionKind::PERMISSION_OPTION_KIND_REJECT_ALWAYS => {
            AcpPermissionOptionKind::RejectAlways
        }
    }
}

fn map_stop_reason(reason: PromptStopReason) -> StopReason {
    match reason {
        PromptStopReason::PROMPT_STOP_REASON_MAX_TOKENS => StopReason::MaxTokens,
        PromptStopReason::PROMPT_STOP_REASON_MAX_TURN_REQUESTS => StopReason::MaxTurnRequests,
        PromptStopReason::PROMPT_STOP_REASON_REFUSAL => StopReason::Refusal,
        PromptStopReason::PROMPT_STOP_REASON_CANCELLED => StopReason::Cancelled,
        _ => StopReason::EndTurn,
    }
}

fn prompt_to_send_request(
    session_id: &str,
    prompt: &[ContentBlock],
) -> Result<SendPromptRequest, String> {
    if prompt.is_empty() {
        return Err("prompt is empty".to_owned());
    }
    let mut text = String::new();
    let mut resource_paths = Vec::new();
    let mut verbatim = false;
    for block in prompt {
        match block {
            ContentBlock::Text(content) => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&content.text);
            }
            ContentBlock::ResourceLink(link) => {
                if let Some(path) = file_uri_to_path(&link.uri) {
                    resource_paths.push(path.to_string_lossy().into_owned());
                } else {
                    verbatim = true;
                    break;
                }
            }
            _ => {
                verbatim = true;
                break;
            }
        }
    }
    if verbatim {
        let content_json = serde_json::to_string(prompt)
            .map_err(|error| format!("cannot serialise prompt content: {error}"))?;
        return Ok(SendPromptRequest {
            session_id: session_id.to_owned(),
            content_json,
            ..Default::default()
        });
    }
    if text.is_empty() && resource_paths.is_empty() {
        return Err("prompt has no content".to_owned());
    }
    Ok(SendPromptRequest {
        session_id: session_id.to_owned(),
        text,
        resource_paths,
        ..Default::default()
    })
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let raw = uri.strip_prefix("file://")?;
    let mut decoded = Vec::with_capacity(raw.len());
    let mut bytes = raw.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = hex_digit(bytes.next()?)?;
            let low = hex_digit(bytes.next()?)?;
            decoded.push((high << 4) | low);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok().map(PathBuf::from)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn canonical_cwd(path: &Path) -> Result<PathBuf, String> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|error| format!("cwd `{}` is not accessible: {error}", path.display()))?;
    if !canonical.is_dir() {
        return Err(format!("cwd `{}` is not a directory", canonical.display()));
    }
    Ok(canonical)
}

fn project_name(cwd: &Path) -> String {
    cwd.file_name().map_or_else(
        || "soramux project".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn match_project<'a>(cwd: &Path, projects: &'a [Project]) -> Option<&'a Project> {
    let cwd = canonical_or(cwd);
    projects
        .iter()
        .filter_map(|project| {
            let root = canonical_or(Path::new(&project.repo_root));
            cwd.strip_prefix(&root)
                .ok()
                .map(|_| (root.components().count(), project))
        })
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, project)| project)
}

fn canonical_or(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Selects the first ACP-capable catalog row by canonical `provider_id` (ADR 0010 §6).
///
/// Falls back to a built-in row's `provider_id` when no row reports `acp_available`, so the
/// daemon's resolution chain still gets a chance to fail with structured remediation.
fn default_agent_from_capabilities(
    agents: &[soramux_sdk::v1::AgentCapability],
) -> Option<(String, AgentProvider)> {
    let resolved = agents.iter().find(|agent| agent.acp_available)?;
    if !resolved.provider_id.is_empty() {
        return Some((
            resolved.provider_id.clone(),
            resolved
                .provider
                .as_known()
                .unwrap_or(AgentProvider::AGENT_PROVIDER_CUSTOM),
        ));
    }
    let provider = resolved.provider.as_known()?;
    let provider_id = soramux_core::agent::builtin_provider_id(provider)?;
    Some((provider_id.to_owned(), provider))
}

fn session_modes(session: &Session) -> Option<SessionModeState> {
    let init: serde_json::Value = serde_json::from_str(&session.acp_init_json).ok()?;
    let modes = init.get("modes")?;
    if modes.is_null() {
        return None;
    }
    serde_json::from_value(modes.clone()).ok()
}

fn session_config_options(session: &Session) -> Option<Vec<SessionConfigOption>> {
    let init: serde_json::Value = serde_json::from_str(&session.acp_init_json).ok()?;
    let options = init.get("configOptions")?;
    if options.is_null() {
        return None;
    }
    serde_json::from_value(options.clone()).ok()
}

/// Runs the stdio ACP agent bridge used by `soramux acp`.
///
/// # Errors
/// Returns an error when the ACP connection fails or the daemon cannot be reached.
pub async fn serve_stdio(client: SoramuxClient) -> anyhow::Result<()> {
    Box::pin(serve_streams(
        client,
        tokio::io::stdin(),
        tokio::io::stdout(),
    ))
    .await
}

/// Runs the ACP agent bridge over arbitrary byte streams.
///
/// `reader` carries editor → bridge bytes and `writer` carries bridge → editor bytes.
///
/// # Errors
/// Returns an error when the ACP connection fails or the daemon cannot be reached.
pub async fn serve_streams<W, R>(client: SoramuxClient, reader: R, writer: W) -> anyhow::Result<()>
where
    W: AsyncWrite + Send + Unpin + 'static,
    R: AsyncRead + Send + Unpin + 'static,
{
    let bridge = AcpBridge::new(client);
    let transport = ByteStreams::new(writer.compat_write(), reader.compat());
    Agent
        .v1()
        .name("soramux")
        .on_receive_request(
            {
                let bridge = bridge.clone();
                async move |request: InitializeRequest, responder, _cx| {
                    bridge.on_initialize(request, responder).await
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = bridge.clone();
                async move |request: NewSessionRequest, responder, _cx| {
                    bridge.on_new_session(request, responder).await
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = bridge.clone();
                async move |request: LoadSessionRequest, responder, cx| {
                    bridge.on_load_session(request, responder, &cx).await
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = bridge.clone();
                async move |request: PromptRequest, responder, cx| {
                    bridge.on_prompt(request, responder, cx).await
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            {
                let bridge = bridge.clone();
                async move |request: SetSessionModeRequest, responder, _cx| {
                    bridge.on_set_mode(request, responder).await
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            {
                let bridge = bridge.clone();
                async move |notification: CancelNotification, _cx| {
                    bridge.on_cancel(notification).await
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(transport, async |cx: ConnectionTo<Client>| {
            cx.incoming_closed().await;
            Ok(())
        })
        .await
        .map_err(|error| anyhow!("ACP connection failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{ResourceLink, TextContent};
    use soramux_sdk::v1::{AskOption, PermissionOptionKind as ProtoPermissionOptionKind};

    fn text(value: &str) -> ContentBlock {
        ContentBlock::Text(TextContent::new(value))
    }

    #[test]
    fn prompt_maps_text_and_file_resource_links() {
        let prompt = vec![
            text("please review"),
            ContentBlock::ResourceLink(ResourceLink::new("lib.rs", "file:///repo/src/lib.rs")),
        ];
        let request = prompt_to_send_request("session-1", &prompt).expect("mapped prompt");
        assert_eq!(request.session_id, "session-1");
        assert_eq!(request.text, "please review");
        assert_eq!(request.resource_paths, vec!["/repo/src/lib.rs".to_owned()]);
        assert_eq!(request.content_json, "");
    }

    #[test]
    fn prompt_falls_back_to_verbatim_content_json() {
        let prompt = vec![
            text("look"),
            ContentBlock::ResourceLink(ResourceLink::new("remote", "https://example.com/x")),
        ];
        let request = prompt_to_send_request("session-1", &prompt).expect("mapped prompt");
        assert_eq!(request.text, "");
        assert!(request.resource_paths.is_empty(), "no local resource paths");
        let parsed: Vec<ContentBlock> =
            serde_json::from_str(&request.content_json).expect("content json");
        assert_eq!(parsed, prompt);
    }

    #[test]
    fn prompt_rejects_empty_content() {
        let error = prompt_to_send_request("session-1", &[]).expect_err("empty prompt");
        assert!(error.contains("empty"));
    }

    #[test]
    fn stop_reasons_map_to_acp() {
        assert_eq!(
            map_stop_reason(PromptStopReason::PROMPT_STOP_REASON_END_TURN),
            StopReason::EndTurn
        );
        assert_eq!(
            map_stop_reason(PromptStopReason::PROMPT_STOP_REASON_MAX_TOKENS),
            StopReason::MaxTokens
        );
        assert_eq!(
            map_stop_reason(PromptStopReason::PROMPT_STOP_REASON_MAX_TURN_REQUESTS),
            StopReason::MaxTurnRequests
        );
        assert_eq!(
            map_stop_reason(PromptStopReason::PROMPT_STOP_REASON_REFUSAL),
            StopReason::Refusal
        );
        assert_eq!(
            map_stop_reason(PromptStopReason::PROMPT_STOP_REASON_CANCELLED),
            StopReason::Cancelled
        );
        assert_eq!(
            map_stop_reason(PromptStopReason::PROMPT_STOP_REASON_UNSPECIFIED),
            StopReason::EndTurn
        );
    }

    #[test]
    fn permission_options_map_all_kinds() {
        let options = vec![
            AskOption {
                option_id: "allow-once".to_owned(),
                label: "Allow once".to_owned(),
                permission_kind: ProtoPermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ONCE
                    .into(),
                ..Default::default()
            },
            AskOption {
                option_id: "allow-always".to_owned(),
                label: "Allow always".to_owned(),
                permission_kind: ProtoPermissionOptionKind::PERMISSION_OPTION_KIND_ALLOW_ALWAYS
                    .into(),
                ..Default::default()
            },
            AskOption {
                option_id: "reject-once".to_owned(),
                label: "Reject".to_owned(),
                permission_kind: ProtoPermissionOptionKind::PERMISSION_OPTION_KIND_REJECT_ONCE
                    .into(),
                ..Default::default()
            },
            AskOption {
                option_id: "reject-always".to_owned(),
                label: "Never".to_owned(),
                permission_kind: ProtoPermissionOptionKind::PERMISSION_OPTION_KIND_REJECT_ALWAYS
                    .into(),
                ..Default::default()
            },
        ];
        let mapped = map_permission_options(&options);
        assert_eq!(mapped.len(), 4);
        assert_eq!(mapped[0].option_id.0.as_ref(), "allow-once");
        assert_eq!(mapped[0].kind, AcpPermissionOptionKind::AllowOnce);
        assert_eq!(mapped[1].kind, AcpPermissionOptionKind::AllowAlways);
        assert_eq!(mapped[2].kind, AcpPermissionOptionKind::RejectOnce);
        assert_eq!(mapped[3].kind, AcpPermissionOptionKind::RejectAlways);
    }

    fn project(id: &str, root: &Path) -> Project {
        Project {
            project_id: id.to_owned(),
            repo_root: root.to_string_lossy().into_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn cwd_matches_exact_and_nested_projects() {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        let nested = repo.join("packages/web");
        std::fs::create_dir_all(&nested).expect("nested dir");
        let projects = vec![project("repo", &repo), project("nested", &nested)];

        assert_eq!(
            match_project(&repo, &projects).map(|p| p.project_id.as_str()),
            Some("repo")
        );
        assert_eq!(
            match_project(&nested, &projects).map(|p| p.project_id.as_str()),
            Some("nested")
        );
        assert_eq!(
            match_project(&repo.join("src"), &projects).map(|p| p.project_id.as_str()),
            Some("repo")
        );
        let sibling = temp.path().join("repo-other");
        std::fs::create_dir_all(&sibling).expect("sibling dir");
        assert!(match_project(&sibling, &projects).is_none());
    }

    #[test]
    fn acp_agent_selection_prefers_the_catalog_provider_id() {
        let agents = vec![
            soramux_sdk::v1::AgentCapability {
                provider: AgentProvider::AGENT_PROVIDER_OPENCODE.into(),
                provider_id: "opencode".to_owned(),
                acp_available: false,
                ..Default::default()
            },
            soramux_sdk::v1::AgentCapability {
                provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
                provider_id: "codex".to_owned(),
                acp_available: true,
                ..Default::default()
            },
        ];
        assert_eq!(
            default_agent_from_capabilities(&agents),
            Some(("codex".to_owned(), AgentProvider::AGENT_PROVIDER_CODEX))
        );

        let registry = vec![soramux_sdk::v1::AgentCapability {
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
            provider_id: "registry:goose".to_owned(),
            acp_available: true,
            ..Default::default()
        }];
        assert_eq!(
            default_agent_from_capabilities(&registry),
            Some((
                "registry:goose".to_owned(),
                AgentProvider::AGENT_PROVIDER_CUSTOM
            ))
        );
        assert_eq!(default_agent_from_capabilities(&[]), None);
    }
}
