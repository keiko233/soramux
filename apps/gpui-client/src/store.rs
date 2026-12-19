//! Shared GPUI `WorkbenchStore` entity and dedicated background Tokio runtime
//! bridging zero-port `soramux-sdk` UDS / Named Pipe RPCs, 16 ms frame-coalesced
//! `WatchEvents`, and `/ws/pty` binary streams onto GPUI's main UI thread.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, Global, SharedString, Task,
    component::diff::{DiffInlineUnit, DiffMode, DiffSide},
};
use soramux_proto::v1::{
    __buffa::oneof::daemon_event::Payload as EventPayload,
    __buffa::oneof::ws_server_frame::Payload as PtyPayload, AgentProvider, CancelPromptRequest,
    CreateSessionRequest, DiscardGitChangesRequest, EnqueuePromptRequest, GetGitDiffRequest,
    GetGitStatusRequest, GetTranscriptRequest, GitCommitRequest, GitDiffScope,
    ListDirectoryRequest, ListSessionsRequest, PromptDispatchMode, ReadFileRequest,
    ResolveAskRequest, SendPromptRequest, StageGitChangesRequest, UnstageGitChangesRequest,
    WriteFileRequest,
};
use soramux_sdk::{
    EventStreamConfig, EventStreamSignal, PtyConnection, SoramuxClient, TranscriptState,
    spawn_event_stream,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    demo,
    model::{
        ConnectionMode, DiffPrefs, EditorBuffer, GitChangedFile, InlineReviewComment,
        PendingAskItem, SessionSummary, TimelineRow, TimelineRowKind, extract_hunk_patch,
        language_for_path, project_transcript_rows, sha256_hex,
    },
};

/// Events emitted by `WorkbenchStore` whenever projected domain state changes.
#[derive(Clone, Debug)]
pub enum StoreEvent {
    SessionsChanged,
    ActiveSessionChanged(String),
    TranscriptChanged,
    StreamChunk { row_id: u64, chunk: String },
    GitChanged,
    EditorBufferLoaded,
    PtyBytes(Vec<u8>),
    AskAttentionRequested { session_id: String },
}

#[derive(Debug)]
enum PtyCommand {
    Input(Vec<u8>),
    Resize(u16, u16),
}

enum BridgeMsg {
    Connected {
        client: Box<SoramuxClient>,
        cluster_id: String,
        version: String,
        endpoint: String,
    },
    ConnectFailed(String),
    Hydrated {
        asks: Vec<PendingAskItem>,
        sessions: Vec<SessionSummary>,
    },
    SessionTranscriptLoaded {
        session_id: String,
        state: Box<TranscriptState>,
    },
    SessionCreated(SessionSummary),
    GitAndFilesRefreshed {
        branch: Option<String>,
        files: Vec<GitChangedFile>,
        patch: String,
        workspace_files: Vec<String>,
    },
    FileReadLoaded(EditorBuffer),
    FileSaved {
        relative_path: String,
        sha256: String,
    },
    EventBatch {
        signals: Vec<EventStreamSignal>,
    },
    PtyStdout(Vec<u8>),
    Toast(String),
}

struct GlobalWorkbenchStore(Entity<WorkbenchStore>);
impl Global for GlobalWorkbenchStore {}

/// Central application store shared by `"main"` and every popped-out sub-workspace window.
pub struct WorkbenchStore {
    tokio_rt: Arc<tokio::runtime::Runtime>,
    bridge_tx: smol::channel::Sender<BridgeMsg>,
    client: Option<SoramuxClient>,
    stream_cancel: Option<CancellationToken>,
    pty_tx: Option<mpsc::UnboundedSender<PtyCommand>>,
    transcripts: BTreeMap<String, TranscriptState>,
    demo_rows_by_session: BTreeMap<String, Vec<TimelineRow>>,
    demo_files: BTreeMap<String, String>,

    connection: ConnectionMode,
    sessions: Vec<SessionSummary>,
    active_session_id: String,
    timeline_rows: Vec<TimelineRow>,
    expanded_keys: BTreeSet<String>,
    pending_asks: Vec<PendingAskItem>,
    git_branch: String,
    git_files: Vec<GitChangedFile>,
    git_patch: String,
    diff_prefs: DiffPrefs,
    review_comments: Vec<InlineReviewComment>,
    workspace_files: Vec<String>,
    editor_buffer: EditorBuffer,
    status_toast: String,
    demo_streaming: bool,
    next_comment_seq: u64,
    next_demo_session_seq: u32,

    _pump_task: Task<()>,
    _demo_stream_task: Task<()>,
}

impl EventEmitter<StoreEvent> for WorkbenchStore {}

impl WorkbenchStore {
    /// Initializes and registers the singleton `Entity<WorkbenchStore>` in `cx`.
    pub fn init_global(force_demo: bool, cx: &mut App) -> Entity<Self> {
        let _ = env_logger::try_init();
        if let Some(existing) = cx.try_global::<GlobalWorkbenchStore>() {
            return existing.0.clone();
        }
        let entity = cx.new(|cx| Self::new(force_demo, cx));
        cx.set_global(GlobalWorkbenchStore(entity.clone()));
        entity
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalWorkbenchStore>().0.clone()
    }

    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalWorkbenchStore>().map(|g| g.0.clone())
    }

    pub fn new(force_demo: bool, cx: &mut Context<Self>) -> Self {
        let tokio_rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("soramux-gpui-ipc")
                .build()
                .expect("tokio IPC runtime initializes"),
        );

        let (bridge_tx, bridge_rx) = smol::channel::unbounded::<BridgeMsg>();
        let pump_task = cx.spawn(async move |weak, cx| {
            while let Ok(msg) = bridge_rx.recv().await {
                if weak
                    .update(cx, |this, cx| this.apply_bridge_msg(msg, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let demo_sessions = demo::demo_sessions();
        let active_sid = demo_sessions[0].session_id.clone();
        let mut demo_rows_by_session = BTreeMap::new();
        for s in &demo_sessions {
            demo_rows_by_session.insert(
                s.session_id.clone(),
                demo::demo_timeline_rows(&s.session_id),
            );
        }
        let initial_rows = demo_rows_by_session
            .get(&active_sid)
            .cloned()
            .unwrap_or_default();

        let demo_files: BTreeMap<String, String> =
            demo::demo_workspace_files().into_iter().collect();
        let workspace_files: Vec<String> = demo_files.keys().cloned().collect();
        let first_path = workspace_files
            .first()
            .cloned()
            .unwrap_or_else(|| "soramux.toml".to_owned());
        let first_content = demo_files.get(&first_path).cloned().unwrap_or_default();

        let initial_editor = EditorBuffer {
            language: language_for_path(&first_path),
            saved_sha256: sha256_hex(first_content.as_bytes()),
            relative_path: first_path,
            content: first_content,
            dirty: false,
            status_note: "Loaded".to_owned(),
            revision: 1,
        };

        let mut this = Self {
            tokio_rt,
            bridge_tx,
            client: None,
            stream_cancel: None,
            pty_tx: None,
            transcripts: BTreeMap::new(),
            demo_rows_by_session,
            demo_files,
            connection: if force_demo {
                ConnectionMode::Demo {
                    reason: "Showcase Mode (--demo)".to_owned(),
                }
            } else {
                ConnectionMode::Connecting
            },
            sessions: demo_sessions,
            active_session_id: active_sid,
            timeline_rows: initial_rows,
            expanded_keys: BTreeSet::new(),
            pending_asks: demo::demo_pending_asks(),
            git_branch: "fix/auto-containment-guard".to_owned(),
            git_files: demo::demo_git_files(),
            git_patch: demo::demo_git_patch(),
            diff_prefs: DiffPrefs::default(),
            review_comments: Vec::new(),
            workspace_files,
            editor_buffer: initial_editor,
            status_toast: "GPUI Kit 1.0 workbench ready · Zero-port UDS transport".to_owned(),
            demo_streaming: false,
            next_comment_seq: 1,
            next_demo_session_seq: 4,
            _pump_task: pump_task,
            _demo_stream_task: Task::ready(()),
        };

        if !force_demo {
            this.reconnect_daemon(cx);
        }
        this
    }

    // --- Readers -------------------------------------------------------------

    pub fn connection_mode(&self) -> &ConnectionMode {
        &self.connection
    }

    pub fn is_live(&self) -> bool {
        self.client.is_some()
    }

    pub fn sessions(&self) -> &[SessionSummary] {
        &self.sessions
    }

    pub fn session_by_id(&self, session_id: &str) -> Option<&SessionSummary> {
        self.sessions.iter().find(|s| s.session_id == session_id)
    }

    pub fn active_session_id(&self) -> &str {
        &self.active_session_id
    }

    pub fn timeline_rows(&self) -> &[TimelineRow] {
        &self.timeline_rows
    }

    pub fn timeline_rows_for_session(&self, session_id: &str) -> Vec<TimelineRow> {
        if session_id == self.active_session_id {
            return self.timeline_rows.clone();
        }
        if let Some(st) = self.transcripts.get(session_id) {
            let active = self
                .session_by_id(session_id)
                .is_some_and(|s| s.is_active_turn);
            return project_transcript_rows(session_id, st, &self.expanded_keys, active);
        }
        self.demo_rows_by_session
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn pending_asks(&self) -> &[PendingAskItem] {
        &self.pending_asks
    }

    pub fn git_branch(&self) -> &str {
        &self.git_branch
    }

    pub fn git_files(&self) -> &[GitChangedFile] {
        &self.git_files
    }

    pub fn git_patch(&self) -> &str {
        &self.git_patch
    }

    pub fn diff_prefs(&self) -> &DiffPrefs {
        &self.diff_prefs
    }

    pub fn review_comments(&self) -> &[InlineReviewComment] {
        &self.review_comments
    }

    pub fn workspace_files(&self) -> &[String] {
        &self.workspace_files
    }

    pub fn editor_buffer(&self) -> &EditorBuffer {
        &self.editor_buffer
    }

    pub fn status_toast(&self) -> &str {
        &self.status_toast
    }

    pub fn is_demo_streaming(&self) -> bool {
        self.demo_streaming
    }

    pub fn set_status_toast(&mut self, toast: impl Into<String>, cx: &mut Context<Self>) {
        self.status_toast = toast.into();
        cx.notify();
    }

    // --- Commands & Live RPC Dispatch ----------------------------------------

    pub fn shutdown_background_streams(&mut self) {
        if let Some(cancel) = self.stream_cancel.take() {
            cancel.cancel();
        }
        self.pty_tx = None;
    }

    pub fn reconnect_daemon(&mut self, cx: &mut Context<Self>) {
        let Ok(client) = SoramuxClient::from_env() else {
            self.connection = ConnectionMode::Demo {
                reason: "Invalid SORAMUX_SOCKET env; running interactive showcase".to_owned(),
            };
            cx.notify();
            return;
        };

        self.connection = ConnectionMode::Connecting;
        cx.notify();

        let tx = self.bridge_tx.clone();
        self.tokio_rt.spawn(async move {
            match client.get_cluster_info().await {
                Ok(info) => {
                    let endpoint = format!("{:?}", client.config().endpoint());
                    let cluster_id = if info.self_.cluster_id.is_empty() {
                        "local".to_owned()
                    } else {
                        info.self_.cluster_id.clone()
                    };
                    let _ = tx
                        .send(BridgeMsg::Connected {
                            client: Box::new(client),
                            cluster_id,
                            version: info.daemon_version,
                            endpoint,
                        })
                        .await;
                }
                Err(err) => {
                    let _ = tx
                        .send(BridgeMsg::ConnectFailed(format!(
                            "soramuxd offline ({err}) · Showcase active"
                        )))
                        .await;
                }
            }
        });
    }

    pub fn select_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        self.active_session_id.clone_from(&session_id);
        if let Some(summary) = self
            .sessions
            .iter()
            .find(|s| s.session_id == session_id)
            .cloned()
        {
            self.git_branch = summary.branch;
        }

        if let Some(client) = self.client.clone() {
            if let Some(st) = self.transcripts.get(&session_id) {
                let active = self
                    .session_by_id(&session_id)
                    .is_some_and(|s| s.is_active_turn);
                self.timeline_rows =
                    project_transcript_rows(&session_id, st, &self.expanded_keys, active);
            }
            let scope = self.diff_prefs.scope;
            let tx = self.bridge_tx.clone();
            let sid = session_id.clone();
            let client_pty = client.clone();
            self.tokio_rt.spawn(async move {
                hydrate_session_transcript(&client, &sid, &tx).await;
                fetch_live_git_and_files(&client, &sid, scope, &tx).await;
            });
            self.attach_live_pty(&client_pty, &session_id);
        } else {
            self.timeline_rows = self
                .demo_rows_by_session
                .entry(session_id.clone())
                .or_insert_with(|| demo::demo_timeline_rows(&session_id))
                .clone();
            self.status_toast = format!("Selected showcase session `{session_id}`");
        }

        cx.emit(StoreEvent::ActiveSessionChanged(session_id));
        cx.notify();
    }

    pub fn create_quick_session(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            let num = self.next_demo_session_seq;
            self.next_demo_session_seq += 1;
            let sid = format!("sess-demo-{num}");
            let summary = SessionSummary {
                session_id: sid.clone(),
                title: format!("Interactive GPUI Session #{num}"),
                provider_id: "claude_code".to_owned(),
                model_id: "claude-opus-4-6".to_owned(),
                branch: format!("feat/gpui-session-{num}"),
                working_dir: format!("/workspace/soramux/.worktrees/gpui-{num}"),
                status_label: "IDLE".to_owned(),
                is_active_turn: false,
            };
            self.demo_rows_by_session
                .insert(sid.clone(), demo::demo_timeline_rows(&sid));
            self.sessions.insert(0, summary);
            cx.emit(StoreEvent::SessionsChanged);
            self.select_session(sid, cx);
            return;
        };

        let tx = self.bridge_tx.clone();
        self.tokio_rt.spawn(async move {
            match client
                .create_session(CreateSessionRequest {
                    title: "GPUI Desktop Session".to_owned(),
                    provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                    ..Default::default()
                })
                .await
            {
                Ok(sess) => {
                    let _ = tx
                        .send(BridgeMsg::SessionCreated(SessionSummary::from_proto(&sess)))
                        .await;
                }
                Err(err) => {
                    let _ = tx
                        .send(BridgeMsg::Toast(format!("CreateSession failed: {err}")))
                        .await;
                }
            }
        });
    }

    pub fn submit_prompt_for_session(
        &mut self,
        session_id: String,
        raw_text: String,
        mode: PromptDispatchMode,
        cx: &mut Context<Self>,
    ) {
        let text = raw_text.trim().to_owned();
        if text.is_empty() {
            return;
        }

        let Some(client) = self.client.clone() else {
            let rows = self
                .demo_rows_by_session
                .entry(session_id.clone())
                .or_default();
            let next_id = rows.last().map_or(1, |r| r.id + 1);
            let mode_tag = match mode {
                PromptDispatchMode::PROMPT_DISPATCH_MODE_QUEUE => " [Queued]",
                PromptDispatchMode::PROMPT_DISPATCH_MODE_STEER => " [Steered]",
                _ => "",
            };
            rows.push(TimelineRow {
                id: next_id,
                session_id: session_id.clone(),
                kind: TimelineRowKind::User {
                    text: format!("{text}{mode_tag}"),
                },
            });
            rows.push(TimelineRow {
                id: next_id + 1,
                session_id: session_id.clone(),
                kind: TimelineRowKind::Assistant {
                    markdown: format!(
                        "Acknowledged on `{session_id}`{mode_tag}: `{text}`\n\nExecuted over zero-port GPUI Kit 1.0 workbench."
                    ),
                    streaming: false,
                },
            });
            if session_id == self.active_session_id {
                self.timeline_rows = rows.clone();
            }
            self.status_toast = format!("Dispatched prompt to `{session_id}`");
            cx.emit(StoreEvent::TranscriptChanged);
            cx.notify();
            return;
        };

        let tx = self.bridge_tx.clone();
        self.tokio_rt.spawn(async move {
            let res = match mode {
                PromptDispatchMode::PROMPT_DISPATCH_MODE_QUEUE
                | PromptDispatchMode::PROMPT_DISPATCH_MODE_STEER => client
                    .enqueue_prompt(EnqueuePromptRequest {
                        session_id: session_id.clone(),
                        text,
                        mode: mode.into(),
                        ..Default::default()
                    })
                    .await
                    .map(|_| ()),
                _ => client
                    .send_prompt(SendPromptRequest {
                        session_id: session_id.clone(),
                        text,
                        ..Default::default()
                    })
                    .await
                    .map(|_| ()),
            };
            if let Err(err) = res {
                let _ = tx
                    .send(BridgeMsg::Toast(format!("Prompt dispatch failed: {err}")))
                    .await;
            }
        });
    }

    pub fn cancel_active_turn(&mut self, cx: &mut Context<Self>) {
        self.cancel_turn_for_session(self.active_session_id.clone(), cx);
    }

    pub fn cancel_turn_for_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        self.demo_streaming = false;
        self._demo_stream_task = Task::ready(());

        let Some(client) = self.client.clone() else {
            if let Some(s) = self
                .sessions
                .iter_mut()
                .find(|s| s.session_id == session_id)
            {
                s.is_active_turn = false;
                s.status_label = "IDLE".to_owned();
            }
            self.status_toast = format!("Cancelled active turn on `{session_id}`");
            cx.emit(StoreEvent::SessionsChanged);
            cx.notify();
            return;
        };

        let tx = self.bridge_tx.clone();
        self.tokio_rt.spawn(async move {
            if let Err(err) = client
                .cancel_prompt(CancelPromptRequest {
                    session_id,
                    ..Default::default()
                })
                .await
            {
                let _ = tx
                    .send(BridgeMsg::Toast(format!("CancelPrompt failed: {err}")))
                    .await;
            }
        });
    }

    /// Triggers a 120Hz (8 ms interval) incremental Markdown streaming burst into
    /// `TranscriptPanel`'s retained `TextViewState::push_str` engine.
    pub fn start_demo_stream(&mut self, cx: &mut Context<Self>) {
        if self.demo_streaming {
            return;
        }
        self.demo_streaming = true;
        let sid = self.active_session_id.clone();
        let rows = self.demo_rows_by_session.entry(sid.clone()).or_default();
        let row_id = rows.last().map_or(1, |r| r.id + 1);
        rows.push(TimelineRow {
            id: row_id,
            session_id: sid.clone(),
            kind: TimelineRowKind::Assistant {
                markdown: String::new(),
                streaming: true,
            },
        });
        self.timeline_rows = rows.clone();
        cx.emit(StoreEvent::TranscriptChanged);
        cx.notify();

        let chunks: Vec<String> = demo::DEMO_120HZ_CHUNKS
            .iter()
            .flat_map(|section| {
                section
                    .as_bytes()
                    .chunks(14)
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .collect::<Vec<_>>()
            })
            .collect();

        self._demo_stream_task = cx.spawn(async move |weak, cx| {
            for chunk in chunks {
                cx.background_executor()
                    .timer(Duration::from_millis(8))
                    .await;
                let keep_going = weak
                    .update(cx, |this, cx| {
                        if !this.demo_streaming {
                            return false;
                        }
                        if let Some(rows) = this.demo_rows_by_session.get_mut(&sid)
                            && let Some(row) = rows.iter_mut().find(|r| r.id == row_id)
                            && let TimelineRowKind::Assistant { markdown, .. } = &mut row.kind
                        {
                            markdown.push_str(&chunk);
                        }
                        if this.active_session_id == sid
                            && let Some(row) =
                                this.timeline_rows.iter_mut().find(|r| r.id == row_id)
                            && let TimelineRowKind::Assistant { markdown, .. } = &mut row.kind
                        {
                            markdown.push_str(&chunk);
                        }
                        cx.emit(StoreEvent::StreamChunk { row_id, chunk });
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
            }

            let _ = weak.update(cx, |this, cx| {
                this.demo_streaming = false;
                if let Some(rows) = this.demo_rows_by_session.get_mut(&sid)
                    && let Some(row) = rows.iter_mut().find(|r| r.id == row_id)
                    && let TimelineRowKind::Assistant { streaming, .. } = &mut row.kind
                {
                    *streaming = false;
                }
                if this.active_session_id == sid
                    && let Some(row) = this.timeline_rows.iter_mut().find(|r| r.id == row_id)
                    && let TimelineRowKind::Assistant { streaming, .. } = &mut row.kind
                {
                    *streaming = false;
                }
                this.status_toast = "Completed 120Hz incremental TextView stream".to_owned();
                cx.emit(StoreEvent::TranscriptChanged);
                cx.notify();
            });
        });
    }

    pub fn toggle_row_expanded(&mut self, toggle_key: &str, cx: &mut Context<Self>) {
        if !self.expanded_keys.remove(toggle_key) {
            self.expanded_keys.insert(toggle_key.to_owned());
        }

        if let Some(st) = self.transcripts.get(&self.active_session_id) {
            let active = self
                .session_by_id(&self.active_session_id)
                .is_some_and(|s| s.is_active_turn);
            self.timeline_rows =
                project_transcript_rows(&self.active_session_id, st, &self.expanded_keys, active);
        } else {
            for rows in self.demo_rows_by_session.values_mut() {
                for row in rows.iter_mut() {
                    match &mut row.kind {
                        TimelineRowKind::Reasoning {
                            toggle_key: k,
                            expanded,
                            ..
                        }
                        | TimelineRowKind::ToolGroup {
                            toggle_key: k,
                            expanded,
                            ..
                        } if k == toggle_key => {
                            *expanded = !*expanded;
                        }
                        _ => {}
                    }
                }
            }
            if let Some(rows) = self.demo_rows_by_session.get(&self.active_session_id) {
                self.timeline_rows = rows.clone();
            }
        }
        cx.emit(StoreEvent::TranscriptChanged);
        cx.notify();
    }

    pub fn resolve_pending_ask(&mut self, ask_id: String, approve: bool, cx: &mut Context<Self>) {
        let Some(pos) = self.pending_asks.iter().position(|a| a.ask_id == ask_id) else {
            return;
        };
        let item = self.pending_asks.remove(pos);
        let chosen_opt = if approve {
            item.allow_option_id
        } else {
            item.reject_option_id
        };

        let Some(client) = self.client.clone() else {
            if let Some(sess) = self
                .sessions
                .iter_mut()
                .find(|s| s.session_id == item.session_id)
            {
                sess.status_label = if approve {
                    "RUNNING".to_owned()
                } else {
                    "IDLE".to_owned()
                };
            }
            self.status_toast = format!(
                "{} `{ask_id}` (`{chosen_opt}`)",
                if approve { "Approved" } else { "Rejected" }
            );
            cx.emit(StoreEvent::SessionsChanged);
            cx.notify();
            return;
        };

        let tx = self.bridge_tx.clone();
        self.tokio_rt.spawn(async move {
            if let Err(err) = client
                .resolve_ask(ResolveAskRequest {
                    ask_id,
                    selected_option_id: chosen_opt,
                    resolved_by_client: "soramux-gpui-client".to_owned(),
                    ..Default::default()
                })
                .await
            {
                let _ = tx
                    .send(BridgeMsg::Toast(format!("ResolveAsk failed: {err}")))
                    .await;
            }
        });
        cx.notify();
    }

    // --- Source Control, Per-Hunk Staging & Inline Review --------------------

    pub fn set_diff_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        self.diff_prefs.mode = mode;
        cx.emit(StoreEvent::GitChanged);
        cx.notify();
    }

    pub fn toggle_diff_soft_wrap(&mut self, cx: &mut Context<Self>) {
        self.diff_prefs.soft_wrap = !self.diff_prefs.soft_wrap;
        cx.emit(StoreEvent::GitChanged);
        cx.notify();
    }

    pub fn toggle_diff_word_unit(&mut self, cx: &mut Context<Self>) -> Option<DiffInlineUnit> {
        self.diff_prefs.word_diff = !self.diff_prefs.word_diff;
        cx.emit(StoreEvent::GitChanged);
        cx.notify();
        self.diff_prefs.word_diff.then_some(DiffInlineUnit::Word)
    }

    pub fn set_diff_filter_path(&mut self, filter: Option<String>, cx: &mut Context<Self>) {
        self.diff_prefs.filter_path = filter;
        cx.emit(StoreEvent::GitChanged);
        cx.notify();
    }

    pub fn stage_file(&mut self, path: String, stage: bool, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            if let Some(f) = self.git_files.iter_mut().find(|f| f.path == path) {
                f.staged = stage;
            }
            self.status_toast = format!("{} `{path}`", if stage { "Staged" } else { "Unstaged" });
            cx.emit(StoreEvent::GitChanged);
            cx.notify();
            return;
        };

        let sid = self.active_session_id.clone();
        let scope = self.diff_prefs.scope;
        let tx = self.bridge_tx.clone();
        self.tokio_rt.spawn(async move {
            let res = if stage {
                client
                    .stage_git_changes(StageGitChangesRequest {
                        session_id: sid.clone(),
                        paths: vec![path],
                        ..Default::default()
                    })
                    .await
            } else {
                client
                    .unstage_git_changes(UnstageGitChangesRequest {
                        session_id: sid.clone(),
                        paths: vec![path],
                        ..Default::default()
                    })
                    .await
            };
            match res {
                Ok(_) => fetch_live_git_and_files(&client, &sid, scope, &tx).await,
                Err(err) => {
                    let _ = tx
                        .send(BridgeMsg::Toast(format!("Git stage update failed: {err}")))
                        .await;
                }
            }
        });
    }

    pub fn stage_or_discard_hunk(
        &mut self,
        path: String,
        hunk_index: usize,
        discard: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(hunk_patch) = extract_hunk_patch(&self.git_patch, &path, hunk_index) else {
            self.status_toast = format!("Hunk #{hunk_index} not found in `{path}`");
            cx.notify();
            return;
        };

        let Some(client) = self.client.clone() else {
            self.status_toast = format!(
                "{} hunk #{} of `{path}` ({} bytes)",
                if discard { "Discarded" } else { "Staged" },
                hunk_index + 1,
                hunk_patch.len()
            );
            if !discard && let Some(f) = self.git_files.iter_mut().find(|f| f.path == path) {
                f.staged = true;
            }
            cx.emit(StoreEvent::GitChanged);
            cx.notify();
            return;
        };

        let sid = self.active_session_id.clone();
        let scope = self.diff_prefs.scope;
        let tx = self.bridge_tx.clone();
        self.tokio_rt.spawn(async move {
            let res = if discard {
                client
                    .discard_git_changes(DiscardGitChangesRequest {
                        session_id: sid.clone(),
                        unified_patch: hunk_patch,
                        ..Default::default()
                    })
                    .await
            } else {
                client
                    .stage_git_changes(StageGitChangesRequest {
                        session_id: sid.clone(),
                        unified_patch: hunk_patch,
                        ..Default::default()
                    })
                    .await
            };
            match res {
                Ok(_) => fetch_live_git_and_files(&client, &sid, scope, &tx).await,
                Err(err) => {
                    let _ = tx
                        .send(BridgeMsg::Toast(format!("Hunk operation failed: {err}")))
                        .await;
                }
            }
        });
    }

    pub fn add_inline_review_comment(
        &mut self,
        path: SharedString,
        side: DiffSide,
        line: usize,
        body: String,
        cx: &mut Context<Self>,
    ) {
        let text = body.trim().to_owned();
        if text.is_empty() {
            return;
        }
        let id = SharedString::from(format!("review-note-{}", self.next_comment_seq));
        self.next_comment_seq += 1;
        self.review_comments.push(InlineReviewComment {
            id,
            path: path.clone(),
            side,
            line,
            body: text,
        });
        self.status_toast = format!("Added review annotation at `{path}:{line}`");
        cx.emit(StoreEvent::GitChanged);
        cx.notify();
    }

    pub fn dispatch_review_comments_to_agent(&mut self, cx: &mut Context<Self>) {
        if self.review_comments.is_empty() {
            return;
        }
        let mut batch_msg =
            String::from("Please address these inline diff review annotations:\n\n");
        for item in &self.review_comments {
            batch_msg.push_str(&format!(
                "- `{}:{}` ({:?}): {}\n",
                item.path, item.line, item.side, item.body
            ));
        }
        self.review_comments.clear();
        cx.emit(StoreEvent::GitChanged);
        let sid = self.active_session_id.clone();
        self.submit_prompt_for_session(
            sid,
            batch_msg,
            PromptDispatchMode::PROMPT_DISPATCH_MODE_UNSPECIFIED,
            cx,
        );
    }

    pub fn commit_changes(&mut self, raw_message: String, cx: &mut Context<Self>) {
        let msg = raw_message.trim().to_owned();
        let Some(client) = self.client.clone() else {
            let effective = if msg.is_empty() {
                "fix(daemon): harden RUNTIME_MODE_AUTO path containment".to_owned()
            } else {
                msg
            };
            self.git_files.clear();
            self.status_toast = format!("Committed `{effective}` on {}", self.git_branch);
            cx.emit(StoreEvent::GitChanged);
            cx.notify();
            return;
        };

        let sid = self.active_session_id.clone();
        let scope = self.diff_prefs.scope;
        let tx = self.bridge_tx.clone();
        self.tokio_rt.spawn(async move {
            let generate = msg.is_empty();
            match client
                .git_commit(GitCommitRequest {
                    session_id: sid.clone(),
                    message: msg,
                    stage_all_if_nothing_staged: true,
                    generate_message: generate,
                    ..Default::default()
                })
                .await
            {
                Ok(resp) => {
                    let _ = tx
                        .send(BridgeMsg::Toast(format!(
                            "Committed {} on {}",
                            resp.commit_sha, resp.branch
                        )))
                        .await;
                    fetch_live_git_and_files(&client, &sid, scope, &tx).await;
                }
                Err(err) => {
                    let _ = tx
                        .send(BridgeMsg::Toast(format!("GitCommit failed: {err}")))
                        .await;
                }
            }
        });
    }

    // --- Worktree File Browser & SHA-256 CAS Editor --------------------------

    pub fn open_workspace_file(&mut self, relative_path: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            if let Some(content) = self.demo_files.get(&relative_path).cloned() {
                let next_rev = self.editor_buffer.revision.wrapping_add(1);
                self.editor_buffer = EditorBuffer {
                    language: language_for_path(&relative_path),
                    saved_sha256: sha256_hex(content.as_bytes()),
                    relative_path,
                    content,
                    dirty: false,
                    status_note: "Loaded".to_owned(),
                    revision: next_rev,
                };
                cx.emit(StoreEvent::EditorBufferLoaded);
                cx.notify();
            }
            return;
        };

        let sid = self.active_session_id.clone();
        let next_rev = self.editor_buffer.revision.wrapping_add(1);
        let tx = self.bridge_tx.clone();
        self.tokio_rt.spawn(async move {
            match client
                .read_file(ReadFileRequest {
                    session_id: sid,
                    relative_path: relative_path.clone(),
                    max_bytes: 1_048_576,
                    ..Default::default()
                })
                .await
            {
                Ok(resp) => {
                    let content = String::from_utf8_lossy(&resp.content).into_owned();
                    let sha = if resp.sha256.is_empty() {
                        sha256_hex(&resp.content)
                    } else {
                        resp.sha256
                    };
                    let _ = tx
                        .send(BridgeMsg::FileReadLoaded(EditorBuffer {
                            language: language_for_path(&relative_path),
                            saved_sha256: sha,
                            relative_path,
                            content,
                            dirty: false,
                            status_note: "Loaded via UDS".to_owned(),
                            revision: next_rev,
                        }))
                        .await;
                }
                Err(err) => {
                    let _ = tx
                        .send(BridgeMsg::Toast(format!("ReadFile failed: {err}")))
                        .await;
                }
            }
        });
    }

    pub fn mark_editor_text_edited(&mut self, next_text: String, cx: &mut Context<Self>) {
        if self.editor_buffer.content != next_text {
            self.editor_buffer.content = next_text;
            self.editor_buffer.dirty = true;
            self.editor_buffer.status_note = "Unsaved edits".to_owned();
            cx.notify();
        }
    }

    pub fn save_editor_buffer(&mut self, current_text: String, cx: &mut Context<Self>) {
        self.editor_buffer.content = current_text;
        let buf = self.editor_buffer.clone();
        let Some(client) = self.client.clone() else {
            let new_sha = sha256_hex(buf.content.as_bytes());
            self.demo_files
                .insert(buf.relative_path.clone(), buf.content);
            self.editor_buffer.saved_sha256.clone_from(&new_sha);
            self.editor_buffer.dirty = false;
            self.editor_buffer.status_note = format!("Saved (sha256 {}…)", &new_sha[..8]);
            self.status_toast = format!("Saved `{}`", buf.relative_path);
            cx.notify();
            return;
        };

        let sid = self.active_session_id.clone();
        let scope = self.diff_prefs.scope;
        let tx = self.bridge_tx.clone();
        self.tokio_rt.spawn(async move {
            match client
                .write_file(WriteFileRequest {
                    session_id: sid.clone(),
                    relative_path: buf.relative_path.clone(),
                    content: buf.content.into_bytes(),
                    expected_sha256: buf.saved_sha256,
                    create_only: false,
                    ..Default::default()
                })
                .await
            {
                Ok(resp) => {
                    let _ = tx
                        .send(BridgeMsg::FileSaved {
                            relative_path: buf.relative_path,
                            sha256: resp.sha256,
                        })
                        .await;
                    fetch_live_git_and_files(&client, &sid, scope, &tx).await;
                }
                Err(err) => {
                    let _ = tx
                        .send(BridgeMsg::Toast(format!("WriteFile CAS rejected: {err}")))
                        .await;
                }
            }
        });
    }

    // --- PTY Input & Resize --------------------------------------------------

    pub fn send_live_pty_input(&self, bytes: Vec<u8>) -> bool {
        if let Some(tx) = &self.pty_tx {
            tx.send(PtyCommand::Input(bytes)).is_ok()
        } else {
            false
        }
    }

    pub fn send_live_pty_resize(&self, cols: u16, rows: u16) {
        if let Some(tx) = &self.pty_tx {
            let _ = tx.send(PtyCommand::Resize(cols, rows));
        }
    }

    // --- Internal Tokio <-> GPUI Bridge Application --------------------------

    fn apply_bridge_msg(&mut self, msg: BridgeMsg, cx: &mut Context<Self>) {
        match msg {
            BridgeMsg::Connected {
                client,
                cluster_id,
                version,
                endpoint,
            } => {
                let client = *client;
                self.shutdown_background_streams();
                self.connection = ConnectionMode::Live {
                    cluster_id: cluster_id.clone(),
                    version: version.clone(),
                    endpoint,
                };
                self.status_toast = format!("Connected to soramuxd v{version} ({cluster_id})");
                self.client = Some(client.clone());
                self.start_live_hydration_and_watch(client);
                cx.notify();
            }
            BridgeMsg::ConnectFailed(reason) => {
                self.client = None;
                self.connection = ConnectionMode::Demo {
                    reason: reason.clone(),
                };
                self.status_toast = reason;
                cx.notify();
            }
            BridgeMsg::Hydrated { asks, sessions } => {
                self.pending_asks = asks;
                if !sessions.is_empty() {
                    let first_sid = sessions[0].session_id.clone();
                    self.sessions = sessions;
                    cx.emit(StoreEvent::SessionsChanged);
                    self.select_session(first_sid, cx);
                }
                cx.notify();
            }
            BridgeMsg::SessionTranscriptLoaded { session_id, state } => {
                let state = *state;
                let active = self
                    .session_by_id(&session_id)
                    .is_some_and(|s| s.is_active_turn);
                if session_id == self.active_session_id {
                    self.timeline_rows =
                        project_transcript_rows(&session_id, &state, &self.expanded_keys, active);
                }
                self.transcripts.insert(session_id, state);
                cx.emit(StoreEvent::TranscriptChanged);
                cx.notify();
            }
            BridgeMsg::SessionCreated(summary) => {
                let sid = summary.session_id.clone();
                self.sessions.retain(|s| s.session_id != sid);
                self.sessions.insert(0, summary);
                cx.emit(StoreEvent::SessionsChanged);
                self.select_session(sid, cx);
            }
            BridgeMsg::GitAndFilesRefreshed {
                branch,
                files,
                patch,
                workspace_files,
            } => {
                if let Some(b) = branch.filter(|b| !b.is_empty()) {
                    self.git_branch = b;
                }
                self.git_files = files;
                self.git_patch = patch;
                if !workspace_files.is_empty() {
                    self.workspace_files = workspace_files;
                }
                cx.emit(StoreEvent::GitChanged);
                cx.notify();
            }
            BridgeMsg::FileReadLoaded(buf) => {
                self.editor_buffer = buf;
                cx.emit(StoreEvent::EditorBufferLoaded);
                cx.notify();
            }
            BridgeMsg::FileSaved {
                relative_path,
                sha256,
            } => {
                self.editor_buffer.saved_sha256.clone_from(&sha256);
                self.editor_buffer.dirty = false;
                let short = &sha256[..sha256.len().min(8)];
                self.editor_buffer.status_note = format!("Saved ({short}…)");
                self.status_toast = format!("Saved `{relative_path}` via CAS WriteFile");
                cx.notify();
            }
            BridgeMsg::EventBatch { signals } => {
                self.apply_event_batch(signals, cx);
            }
            BridgeMsg::PtyStdout(bytes) => {
                cx.emit(StoreEvent::PtyBytes(bytes));
            }
            BridgeMsg::Toast(note) => {
                self.status_toast = note;
                cx.notify();
            }
        }
    }

    fn apply_event_batch(&mut self, signals: Vec<EventStreamSignal>, cx: &mut Context<Self>) {
        let mut sessions_dirty = false;
        let mut transcript_dirty = false;

        for sig in signals {
            if let EventStreamSignal::Event(ev) = sig
                && let Some(payload) = ev.payload
            {
                match payload {
                    EventPayload::SessionUpserted(sess) => {
                        let summary = SessionSummary::from_proto(&sess);
                        if let Some(existing) = self
                            .sessions
                            .iter_mut()
                            .find(|s| s.session_id == summary.session_id)
                        {
                            *existing = summary;
                        } else {
                            self.sessions.insert(0, summary);
                        }
                        sessions_dirty = true;
                    }
                    EventPayload::SessionRemovedId(sid) => {
                        self.sessions.retain(|s| s.session_id != sid);
                        sessions_dirty = true;
                    }
                    EventPayload::AskCreated(ask) => {
                        let item = PendingAskItem::from_proto(&ask);
                        let sid = item.session_id.clone();
                        self.pending_asks.retain(|a| a.ask_id != item.ask_id);
                        self.pending_asks.push(item);
                        cx.emit(StoreEvent::AskAttentionRequested { session_id: sid });
                        sessions_dirty = true;
                    }
                    EventPayload::AskResolved(res) => {
                        self.pending_asks.retain(|a| a.ask_id != res.ask_id);
                        sessions_dirty = true;
                    }
                    EventPayload::AcpUpdate(upd) => {
                        let sid = upd.session_id.clone();
                        let st = self.transcripts.entry(sid.clone()).or_default();
                        st.apply_update(&upd);
                        if sid == self.active_session_id {
                            transcript_dirty = true;
                        }
                    }
                    EventPayload::TurnEnded(done) => {
                        let sid = done.session_id.clone();
                        if let Some(st) = self.transcripts.get_mut(&sid) {
                            st.turn_ended = Some(*done);
                        }
                        if sid == self.active_session_id {
                            transcript_dirty = true;
                        }
                    }
                    _ => {}
                }
            }
        }

        if transcript_dirty && let Some(st) = self.transcripts.get(&self.active_session_id) {
            let active = self
                .session_by_id(&self.active_session_id)
                .is_some_and(|s| s.is_active_turn);
            self.timeline_rows =
                project_transcript_rows(&self.active_session_id, st, &self.expanded_keys, active);
            cx.emit(StoreEvent::TranscriptChanged);
        }
        if sessions_dirty {
            cx.emit(StoreEvent::SessionsChanged);
        }
        cx.notify();
    }

    fn start_live_hydration_and_watch(&mut self, client: SoramuxClient) {
        let cancel = CancellationToken::new();
        self.stream_cancel = Some(cancel.clone());

        let tx_hydrate = self.bridge_tx.clone();
        let client_hydrate = client.clone();
        self.tokio_rt.spawn(async move {
            let sessions = client_hydrate
                .list_sessions(ListSessionsRequest::default())
                .await
                .map(|r| r.sessions.iter().map(SessionSummary::from_proto).collect())
                .unwrap_or_default();
            let asks = client_hydrate
                .list_pending_asks()
                .await
                .map(|r| r.asks.iter().map(PendingAskItem::from_proto).collect())
                .unwrap_or_default();
            let _ = tx_hydrate
                .send(BridgeMsg::Hydrated { asks, sessions })
                .await;
        });

        // 16 ms frame-coalesced WatchEvents stream
        let tx_events = self.bridge_tx.clone();
        self.tokio_rt.spawn(async move {
            let mut rx = spawn_event_stream(
                client,
                EventStreamConfig {
                    cancellation: cancel.clone(),
                    ..Default::default()
                },
            );
            while let Some(first) = rx.recv().await {
                let mut batch = vec![first];
                tokio::time::sleep(Duration::from_millis(16)).await;
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                    if batch.len() >= 128 {
                        break;
                    }
                }
                if tx_events
                    .send(BridgeMsg::EventBatch { signals: batch })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
    }

    fn attach_live_pty(&mut self, client: &SoramuxClient, session_id: &str) {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<PtyCommand>();
        self.pty_tx = Some(cmd_tx);
        let client = client.clone();
        let sid = session_id.to_owned();
        let tx = self.bridge_tx.clone();

        self.tokio_rt.spawn(async move {
            let Ok(mut conn) = PtyConnection::connect(&client, &sid, true).await else {
                return;
            };
            loop {
                tokio::select! {
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(PtyCommand::Input(bytes)) => {
                                let _ = conn.send_input(&bytes).await;
                            }
                            Some(PtyCommand::Resize(cols, rows)) => {
                                let _ = conn.resize(cols, rows).await;
                            }
                            None => break,
                        }
                    }
                    frame = conn.recv() => {
                        match frame {
                            Some(Ok(f)) => {
                                if let Some(PtyPayload::StdoutData(data)) = f.payload {
                                    let _ = tx.send(BridgeMsg::PtyStdout(data)).await;
                                }
                            }
                            Some(Err(_)) | None => break,
                        }
                    }
                }
            }
        });
    }
}

async fn hydrate_session_transcript(
    client: &SoramuxClient,
    session_id: &str,
    tx: &smol::channel::Sender<BridgeMsg>,
) {
    if let Ok(resp) = client
        .get_transcript(GetTranscriptRequest {
            session_id: session_id.to_owned(),
            ..Default::default()
        })
        .await
    {
        let mut st = TranscriptState::default();
        for upd in &resp.updates {
            st.apply_update(upd);
        }
        let _ = tx
            .send(BridgeMsg::SessionTranscriptLoaded {
                session_id: session_id.to_owned(),
                state: Box::new(st),
            })
            .await;
    }
}

async fn fetch_live_git_and_files(
    client: &SoramuxClient,
    session_id: &str,
    scope: GitDiffScope,
    tx: &smol::channel::Sender<BridgeMsg>,
) {
    let status_res = client
        .get_git_status(GetGitStatusRequest {
            session_id: session_id.to_owned(),
            ..Default::default()
        })
        .await;
    let diff_res = client
        .get_git_diff(GetGitDiffRequest {
            session_id: session_id.to_owned(),
            scope: scope.into(),
            include_untracked: true,
            ..Default::default()
        })
        .await;
    let dir_res = client
        .list_directory(ListDirectoryRequest {
            session_id: session_id.to_owned(),
            relative_path: String::new(),
            ..Default::default()
        })
        .await;

    let (branch, files) = match status_res {
        Ok(st) => (
            Some(st.branch),
            st.files.iter().map(GitChangedFile::from_proto).collect(),
        ),
        Err(_) => (None, Vec::new()),
    };
    let patch = diff_res.map(|d| d.unified_diff).unwrap_or_default();
    let workspace_files = dir_res
        .map(|d| {
            d.entries
                .into_iter()
                .filter(|e| !e.is_dir)
                .map(|e| e.name)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let _ = tx
        .send(BridgeMsg::GitAndFilesRefreshed {
            branch,
            files,
            patch,
            workspace_files,
        })
        .await;
}
