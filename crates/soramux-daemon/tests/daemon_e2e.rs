//! Phase 1 daemon E2E (docs/SPEC.md §8): a real `soramuxd` in a temp dir, driven only through
//! generated ConnectRPC clients over the zero-port UDS (and `/ws/pty` over the same socket).
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests panic on unexpected failures"
)]
#![allow(
    clippy::too_many_lines,
    clippy::assert_is_empty,
    reason = "each test is one end-to-end scenario asserted step by step"
)]

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use buffa::Message as _;
use common::{TestDaemon, assert_code, git_repo, git_status, next_event, wait_for};
use connectrpc::ErrorCode;
use futures::{SinkExt as _, StreamExt as _};
use soramux_proto::v1::__buffa::oneof::daemon_event::Payload;
use soramux_proto::v1::__buffa::oneof::ws_client_frame::Payload as ClientPayload;
use soramux_proto::v1::__buffa::oneof::ws_server_frame::Payload as ServerPayload;
use soramux_proto::v1::{
    AgentProvider, AgentTransport, AnalyzeWorktreesRequest, AskHumanRequest, AuthAck,
    AuthHandshake, BrowseHostDirectoryRequest, CancelPromptRequest, CapabilitySource,
    CheckAccountStatusRequest, CheckAllAccountStatusesRequest, CreateAccountProfileRequest,
    CreateSessionRequest, DeleteAccountProfileRequest, DeleteWorkspaceLayoutRequest, Empty,
    GetAttachmentRequest, GetGitStatusRequest, GetPrStatusRequest, GetProfileCapabilitiesRequest,
    GetQuotaSnapshotsRequest, GetSessionRequest, ImportLocalProvidersRequest,
    InstallAgentAdapterRequest, ListAccountsRequest, ListAcpRegistryRequest, ListMessagesRequest,
    ListSessionsRequest, ListWorkspaceLayoutsRequest, PingRequest, PtyAttachRole, PtyKind,
    PtyResize, RefreshAgentCapabilitiesRequest, RefreshQuotaRequest, RegisterPeerRequest,
    RegisterProjectRequest, RemoveCustomAgentRequest, ReportTaskStatusRequest, ResolveAskRequest,
    RuntimeKind, SaveWorkspaceLayoutRequest, SearchWorkspaceFilesRequest, SendMessageRequest,
    SendPromptRequest, Session, SessionStatus, SetSessionModeRequest, SetSessionModelRequest,
    StopSessionRequest, SwitchSessionAccountRequest, UpdateAccountProfileRequest,
    UploadAttachmentRequest, UpsertCustomAgentRequest, WatchEventsRequest, WorkspaceLayoutPreset,
    WsClientFrame, WsServerFrame,
};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

/// Creates a PTY session running `cat` (no ACP), optionally inside a project.
async fn pty_session(daemon: &TestDaemon, project_id: &str, create_worktree: bool) -> Session {
    daemon
        .session(None)
        .create_session(CreateSessionRequest {
            title: "pty cat".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
            custom_command: "cat".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
            project_id: project_id.to_owned(),
            create_worktree,
            ..Default::default()
        })
        .await
        .expect("CreateSession (PTY)")
        .into_owned()
}

/// Socket inodes owned by this process that are listening TCP sockets (Linux).
#[cfg(target_os = "linux")]
fn listening_tcp_sockets_of_this_process() -> Vec<String> {
    let mut ours = std::collections::HashSet::new();
    for entry in std::fs::read_dir("/proc/self/fd").unwrap().flatten() {
        if let Ok(target) = std::fs::read_link(entry.path()) {
            let target = target.to_string_lossy().into_owned();
            if let Some(inode) = target
                .strip_prefix("socket:[")
                .and_then(|s| s.strip_suffix(']'))
            {
                ours.insert(inode.to_owned());
            }
        }
    }
    let mut listening = Vec::new();
    for table in ["/proc/self/net/tcp", "/proc/self/net/tcp6"] {
        let Ok(text) = std::fs::read_to_string(table) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            // cols[3] = state (0A = LISTEN), cols[9] = inode.
            if cols.len() > 9 && cols[3] == "0A" && ours.contains(cols[9]) {
                listening.push(line.to_owned());
            }
        }
    }
    listening
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cluster_info_and_ping_over_uds_with_zero_tcp_ports() {
    let daemon = TestDaemon::start().await;

    let info = daemon
        .cluster(None)
        .get_cluster_info(Empty::default())
        .await
        .expect("GetClusterInfo")
        .into_owned();
    assert_eq!(info.self_.as_option().unwrap().cluster_id, "local");
    assert!(!info.daemon_version.is_empty());
    assert_eq!(info.active_sessions, 0);
    assert_eq!(info.latest_event_seq, 0);
    assert!(
        info.available_runtimes
            .iter()
            .any(|r| *r == RuntimeKind::RUNTIME_KIND_HOST)
    );
    if cfg!(not(target_os = "macos")) {
        assert!(
            !info
                .available_runtimes
                .iter()
                .any(|r| *r == RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER),
            "Apple Container must not be advertised off macOS"
        );
    }
    if cfg!(not(target_os = "windows")) {
        assert!(
            !info
                .available_runtimes
                .iter()
                .any(|r| *r == RuntimeKind::RUNTIME_KIND_WSL),
            "WSL must not be advertised off Windows"
        );
    }
    // One detection row per built-in provider, whether or not it is installed.
    assert!(info.detected_agents.len() >= 5);

    let pong = daemon
        .cluster(None)
        .ping(PingRequest {
            client_unix_ms: 1,
            ..Default::default()
        })
        .await
        .expect("Ping")
        .into_owned();
    assert_eq!(pong.cluster_id, "local");
    assert!(pong.server_unix_ms > 1_700_000_000_000);

    // Unknown routing hint: never silently served locally.
    let routed = daemon
        .cluster(None)
        .ping_with_options(
            PingRequest::default(),
            connectrpc::client::CallOptions::default().with_header("x-cluster-id", "mars"),
        )
        .await;
    assert_code(routed, ErrorCode::NotFound);

    #[cfg(target_os = "linux")]
    assert_eq!(
        listening_tcp_sockets_of_this_process(),
        Vec::<String>::new(),
        "default mode must not open TCP ports"
    );

    let socket = match &daemon.endpoint {
        soramux_daemon::LocalEndpoint::Unix(path) => path.clone(),
        soramux_daemon::LocalEndpoint::NamedPipe(_) => unreachable!(),
    };
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "socket must be owner-only");
    }
    daemon.stop().await;
    assert!(!socket.exists(), "socket is removed on shutdown");
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn platform_runtime_on_linux_is_failed_precondition_without_a_session_record() {
    let daemon = TestDaemon::start().await;
    let before = daemon
        .session(None)
        .list_sessions(ListSessionsRequest {
            include_stopped: true,
            ..Default::default()
        })
        .await
        .expect("ListSessions before")
        .into_owned()
        .sessions
        .len();

    for runtime in [
        RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER,
        RuntimeKind::RUNTIME_KIND_WSL,
    ] {
        let result = daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "platform runtime".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                custom_command: "cat".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
                runtime_kind: runtime.into(),
                container_image: "agent:latest".to_owned(),
                ..Default::default()
            })
            .await;
        match result {
            Err(error) => {
                assert_eq!(error.code, ErrorCode::FailedPrecondition);
                assert!(
                    error.message.as_deref().is_some_and(|message| {
                        message.contains("macOS") || message.contains("Windows 11")
                    }),
                    "precondition must name the required platform: {}",
                    error.message.as_deref().unwrap_or_default()
                );
            }
            Ok(value) => panic!("expected failed_precondition, got Ok({value:?})"),
        }
    }

    let after = daemon
        .session(None)
        .list_sessions(ListSessionsRequest {
            include_stopped: true,
            ..Default::default()
        })
        .await
        .expect("ListSessions after")
        .into_owned()
        .sessions
        .len();
    assert_eq!(after, before, "failed runtimes must not create sessions");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn project_account_profile_and_worktree_auto_exclude() {
    let daemon = TestDaemon::start().await;
    let repo = git_repo(daemon.dir.path(), "repo");

    // Register project: installs `/.worktree/` in .git/info/exclude (never .gitignore).
    let project = daemon
        .workspace(None)
        .register_project(RegisterProjectRequest {
            name: "demo".to_owned(),
            repo_root: repo.to_string_lossy().into_owned(),
            share_rust_build_cache: true,
            ..Default::default()
        })
        .await
        .expect("RegisterProject")
        .into_owned();
    assert_eq!(project.repo_root, repo.to_string_lossy());
    assert_eq!(project.default_runtime, RuntimeKind::RUNTIME_KIND_HOST);
    assert!(project.last_used_unix_ms > 0);
    assert!(!project.cluster_display_name.is_empty());
    let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert!(
        exclude.lines().any(|l| l.trim() == "/.worktree/"),
        "{exclude}"
    );
    assert!(!repo.join(".gitignore").exists());
    // Re-registering by repo_root is idempotent and preserves existing project settings.
    let again = daemon
        .workspace(None)
        .register_project(RegisterProjectRequest {
            repo_root: repo.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(again.project_id, project.project_id);
    assert_eq!(again.name, "demo");
    assert!(again.share_rust_build_cache);
    assert!(again.last_used_unix_ms >= project.last_used_unix_ms);
    let listed_projects = daemon
        .workspace(None)
        .list_projects(Empty::default())
        .await
        .unwrap()
        .into_owned();
    assert_eq!(listed_projects.projects.len(), 1);
    assert_eq!(listed_projects.projects[0].project_id, project.project_id);
    assert_eq!(
        listed_projects.projects[0].cluster_display_name,
        project.cluster_display_name
    );
    assert_eq!(
        listed_projects.projects[0].last_used_unix_ms,
        again.last_used_unix_ms
    );
    assert!(project.is_git_repo);
    assert!(listed_projects.projects[0].is_git_repo);

    // Plain (non-git) folders are valid projects: sessions run in the folder itself,
    // but they cannot host worktrees.
    let not_git = daemon.dir.path().join("plain");
    std::fs::create_dir_all(&not_git).unwrap();
    let plain = daemon
        .workspace(None)
        .register_project(RegisterProjectRequest {
            repo_root: not_git.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .await
        .expect("RegisterProject (plain folder)")
        .into_owned();
    assert!(!plain.is_git_repo);
    assert_eq!(plain.name, "plain");
    assert!(
        !not_git.join(".git").exists(),
        "must not git-init a plain folder"
    );
    let listed = daemon
        .workspace(None)
        .list_projects(Empty::default())
        .await
        .expect("ListProjects")
        .into_owned();
    let listed_plain = listed
        .projects
        .iter()
        .find(|p| p.project_id == plain.project_id)
        .expect("plain project listed");
    assert!(!listed_plain.is_git_repo);
    assert_code(
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "needs git".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                custom_command: "cat".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
                project_id: plain.project_id.clone(),
                create_worktree: true,
                ..Default::default()
            })
            .await,
        ErrorCode::FailedPrecondition,
    );
    let in_folder = pty_session(&daemon, &plain.project_id, false).await;
    assert_eq!(
        Path::new(&in_folder.working_dir),
        std::fs::canonicalize(&not_git).unwrap()
    );

    // Account profile with an isolated config dir under <data_dir>/profiles/<id>.
    let profile = daemon
        .account(None)
        .create_account_profile(CreateAccountProfileRequest {
            name: "work".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            extra_env: HashMap::from([("FOO".to_owned(), "bar".to_owned())])
                .into_iter()
                .collect(),
            ..Default::default()
        })
        .await
        .expect("CreateAccountProfile")
        .into_owned();
    let profile_dir = Path::new(&profile.isolated_config_dir);
    assert!(profile_dir.is_dir());
    assert_eq!(
        profile_dir,
        daemon.data_dir().join("profiles").join(&profile.profile_id)
    );
    assert_code(
        daemon
            .account(None)
            .create_account_profile(CreateAccountProfileRequest {
                name: "work".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                ..Default::default()
            })
            .await,
        ErrorCode::AlreadyExists,
    );
    let listed = daemon
        .account(None)
        .list_accounts(ListAccountsRequest {
            provider_filter: AgentProvider::AGENT_PROVIDER_CODEX.into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert!(listed.accounts.is_empty());

    // ADR 0012: profile update, status probing and provider-id/enabled filters.
    let updated = daemon
        .account(None)
        .update_account_profile(UpdateAccountProfileRequest {
            profile_id: profile.profile_id.clone(),
            name: Some("work-2".to_owned()),
            short_badge: Some("w2".to_owned()),
            executable_path: Some("/opt/claude".to_owned()),
            replace_launch_args: true,
            launch_args: vec!["--verbose".to_owned()],
            ..Default::default()
        })
        .await
        .expect("UpdateAccountProfile")
        .into_owned();
    assert_eq!(updated.name, "work-2");
    assert_eq!(updated.short_badge, "W2");
    assert_eq!(updated.executable_path, "/opt/claude");
    assert_eq!(updated.launch_args, vec!["--verbose"]);
    let by_provider_id = daemon
        .account(None)
        .list_accounts(ListAccountsRequest {
            provider_id_filter: "claude_code".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(by_provider_id.accounts.len(), 1);
    assert_eq!(by_provider_id.accounts[0].profile_id, profile.profile_id);
    let disabled = daemon
        .account(None)
        .update_account_profile(UpdateAccountProfileRequest {
            profile_id: profile.profile_id.clone(),
            enabled: Some(false),
            ..Default::default()
        })
        .await
        .expect("disable profile")
        .into_owned();
    assert!(!disabled.enabled);
    assert!(
        daemon
            .account(None)
            .list_accounts(ListAccountsRequest {
                enabled_only: true,
                ..Default::default()
            })
            .await
            .unwrap()
            .into_owned()
            .accounts
            .iter()
            .all(|account| account.profile_id != profile.profile_id)
    );
    assert_code(
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "disabled profile".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
                profile_id: profile.profile_id.clone(),
                custom_command: "cat".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
                ..Default::default()
            })
            .await,
        ErrorCode::FailedPrecondition,
    );
    let restored = daemon
        .account(None)
        .update_account_profile(UpdateAccountProfileRequest {
            profile_id: profile.profile_id.clone(),
            enabled: Some(true),
            name: Some("work".to_owned()),
            replace_launch_args: true,
            ..Default::default()
        })
        .await
        .expect("re-enable profile")
        .into_owned();
    assert!(restored.enabled);
    let status = daemon
        .account(None)
        .check_account_status(CheckAccountStatusRequest {
            profile_id: profile.profile_id.clone(),
            force: true,
            ..Default::default()
        })
        .await
        .expect("CheckAccountStatus")
        .into_owned();
    assert_eq!(status.profile_id, profile.profile_id);
    assert_eq!(
        status.auth_state.as_known(),
        Some(soramux_proto::v1::AccountAuthState::ACCOUNT_AUTH_STATE_UNAUTHENTICATED)
    );
    let all = daemon
        .account(None)
        .check_all_account_statuses(CheckAllAccountStatusesRequest {
            force: true,
            ..Default::default()
        })
        .await
        .expect("CheckAllAccountStatuses")
        .into_owned();
    assert_eq!(all.statuses.len(), 2);
    let after = daemon
        .account(None)
        .list_accounts(ListAccountsRequest::default())
        .await
        .unwrap()
        .into_owned();
    let stored_profile = after
        .accounts
        .iter()
        .find(|account| account.profile_id == profile.profile_id)
        .expect("profile listed");
    assert_eq!(
        stored_profile
            .status
            .as_option()
            .map(|status| status.profile_id.as_str()),
        Some(profile.profile_id.as_str())
    );
    let import = daemon
        .account(None)
        .import_local_providers(ImportLocalProvidersRequest {
            dry_run: true,
            ..Default::default()
        })
        .await
        .expect("ImportLocalProviders")
        .into_owned();
    assert!(import.skipped_provider_ids.is_empty() || !import.imported.is_empty());

    // Quota: first refresh probes, a forced refresh inside 60 s returns the cached snapshot
    // until the hard floor passes (ADR 0011 §3.2), an unforced one is served from the cache.
    let refresh = |force| RefreshQuotaRequest {
        profile_id: profile.profile_id.clone(),
        force,
        ..Default::default()
    };
    let first = daemon
        .account(None)
        .refresh_quota(refresh(false))
        .await
        .expect("RefreshQuota")
        .into_owned();
    assert_eq!(first.profile_id, profile.profile_id);
    let floored = daemon
        .account(None)
        .refresh_quota(refresh(true))
        .await
        .expect("floored RefreshQuota")
        .into_owned();
    assert_eq!(floored.fetched_unix_ms, first.fetched_unix_ms);
    assert!(floored.next_allowed_probe_unix_ms > first.fetched_unix_ms);
    let cached = daemon
        .account(None)
        .refresh_quota(refresh(false))
        .await
        .unwrap()
        .into_owned();
    assert_eq!(cached.fetched_unix_ms, first.fetched_unix_ms);
    let snapshots = daemon
        .account(None)
        .get_quota_snapshots(GetQuotaSnapshotsRequest::default())
        .await
        .unwrap()
        .into_owned();
    assert!(
        snapshots
            .snapshots
            .iter()
            .any(|snapshot| snapshot.profile_id == profile.profile_id)
    );

    // A worktree session: `<repo>/.worktree/<slug>` exists and never dirties the main tree.
    let session = pty_session(&daemon, &project.project_id, true).await;
    assert!(session.is_worktree);
    let worktree = Path::new(&session.working_dir);
    assert_eq!(worktree.parent().unwrap(), repo.join(".worktree"));
    assert!(worktree.join("README.md").is_file());
    assert!(
        session.git_branch.starts_with("soramux/"),
        "{}",
        session.git_branch
    );
    assert_eq!(git_status(&repo), "", "the main checkout stays clean");
    let analysis = daemon
        .workspace(None)
        .analyze_worktrees(AnalyzeWorktreesRequest {
            project_id: project.project_id.clone(),
            ..Default::default()
        })
        .await
        .expect("AnalyzeWorktrees")
        .into_owned();
    assert_eq!(analysis.worktrees.len(), 1);
    assert_eq!(analysis.worktrees[0].bound_session_id, session.session_id);
    assert_eq!(analysis.orphaned_count, 0);
    // Local non-GitHub remotes must be reported as “no PR”, never as an RPC failure.
    let pr = daemon
        .workspace(None)
        .get_pr_status(GetPrStatusRequest {
            session_id: session.session_id.clone(),
            ..Default::default()
        })
        .await
        .expect("GetPrStatus")
        .into_owned();
    assert!(!pr.has_pr);

    // A profile in use cannot be deleted; an unused one can, wiping its dir.
    assert_code(
        daemon
            .account(None)
            .delete_account_profile(DeleteAccountProfileRequest {
                profile_id: session.profile_id.clone(),
                ..Default::default()
            })
            .await,
        ErrorCode::FailedPrecondition,
    );
    daemon
        .account(None)
        .delete_account_profile(DeleteAccountProfileRequest {
            profile_id: profile.profile_id.clone(),
            wipe_config_dir: true,
            ..Default::default()
        })
        .await
        .expect("DeleteAccountProfile");
    assert!(!profile_dir.exists());

    daemon
        .session(None)
        .stop_session(StopSessionRequest {
            session_id: session.session_id.clone(),
            cleanup_worktree: true,
            ..Default::default()
        })
        .await
        .expect("StopSession");
    assert!(!worktree.exists(), "clean worktree removed on cleanup");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_human_blocking_and_non_blocking_with_watch_events() {
    let daemon = TestDaemon::start().await;
    let session = pty_session(&daemon, "", false).await;

    let mut events = daemon
        .session(None)
        .watch_events(WatchEventsRequest::default())
        .await
        .expect("WatchEvents");

    let ask = daemon
        .coordination(None)
        .ask_human(AskHumanRequest {
            session_id: session.session_id.clone(),
            question: "non-blocking?".to_owned(),
            suggested_options: vec!["yes".to_owned(), "no".to_owned()],
            ..Default::default()
        })
        .await
        .expect("AskHuman")
        .into_owned();
    assert!(!ask.resolved);

    let blocking_client = daemon.coordination(None);
    let blocking_session = session.session_id.clone();
    let blocking = tokio::spawn(async move {
        blocking_client
            .ask_human(AskHumanRequest {
                session_id: blocking_session,
                question: "blocking?".to_owned(),
                blocking: true,
                ..Default::default()
            })
            .await
            .map(connectrpc::client::UnaryResponse::into_owned)
    });

    let mut seqs = Vec::new();
    let (created, _) = wait_for(
        &mut events,
        |e| matches!(&e.payload, Some(Payload::AskCreated(a)) if a.question == "non-blocking?"),
    )
    .await;
    seqs.push(created.seq);
    let (created_blocking, _) = wait_for(
        &mut events,
        |e| matches!(&e.payload, Some(Payload::AskCreated(a)) if a.question == "blocking?"),
    )
    .await;
    seqs.push(created_blocking.seq);
    let Some(Payload::AskCreated(blocking_ask)) = created_blocking.payload else {
        unreachable!()
    };

    let pending = daemon
        .coordination(None)
        .list_pending_asks(Empty::default())
        .await
        .unwrap()
        .into_owned();
    assert_eq!(pending.asks.len(), 2);
    assert!(
        !blocking.is_finished(),
        "blocking AskHuman waits for the human"
    );

    let resolution = daemon
        .coordination(None)
        .resolve_ask(ResolveAskRequest {
            ask_id: blocking_ask.ask_id.clone(),
            answer: "ship it".to_owned(),
            resolved_by_client: "e2e".to_owned(),
            ..Default::default()
        })
        .await
        .expect("ResolveAsk")
        .into_owned();
    assert_eq!(resolution.answer, "ship it");
    let answered = tokio::time::timeout(Duration::from_secs(10), blocking)
        .await
        .expect("blocking AskHuman returns after ResolveAsk")
        .unwrap()
        .expect("blocking AskHuman");
    assert!(answered.resolved);
    assert_eq!(answered.resolution.as_option().unwrap().answer, "ship it");

    daemon
        .coordination(None)
        .resolve_ask(ResolveAskRequest {
            ask_id: ask.ask_id.clone(),
            answer: "no".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_code(
        daemon
            .coordination(None)
            .resolve_ask(ResolveAskRequest {
                ask_id: ask.ask_id.clone(),
                answer: "again".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::FailedPrecondition,
    );

    for expected in [&blocking_ask.ask_id, &ask.ask_id] {
        let (resolved, _) = wait_for(
            &mut events,
            |e| matches!(&e.payload, Some(Payload::AskResolved(r)) if &r.ask_id == expected),
        )
        .await;
        seqs.push(resolved.seq);
    }
    assert!(
        seqs.windows(2).all(|w| w[0] < w[1]),
        "seq is strictly monotonic: {seqs:?}"
    );
    assert!(
        daemon
            .coordination(None)
            .list_pending_asks(Empty::default())
            .await
            .unwrap()
            .into_owned()
            .asks
            .is_empty()
    );

    // Messages and task reports are persisted and published.
    daemon
        .coordination(None)
        .send_message(SendMessageRequest {
            to_session_id: session.session_id.clone(),
            body: "hello".to_owned(),
            ..Default::default()
        })
        .await
        .expect("SendMessage");
    let messages = daemon
        .coordination(None)
        .list_messages(ListMessagesRequest {
            session_id: session.session_id.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(messages.messages.len(), 1);
    daemon
        .coordination(None)
        .report_task_status(ReportTaskStatusRequest {
            session_id: session.session_id.clone(),
            state: "done".to_owned(),
            summary: "all good".to_owned(),
            ..Default::default()
        })
        .await
        .expect("ReportTaskStatus");
    wait_for(&mut events, |e| {
        matches!(&e.payload, Some(Payload::TaskReported(_)))
    })
    .await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoped_agent_token_is_confined_to_coordination_and_own_project() {
    let daemon = TestDaemon::start().await;
    let repo = git_repo(daemon.dir.path(), "repo");
    let project = daemon
        .workspace(None)
        .register_project(RegisterProjectRequest {
            repo_root: repo.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    let session = pty_session(&daemon, &project.project_id, false).await;
    let other = pty_session(&daemon, "", false).await;
    let token = daemon
        .handle()
        .mint_session_token(&session.session_id, Some(&project.project_id));
    let agent = Some(token.as_str());

    // Allowed: coordination for its own session and worktree tools for its own project.
    let ask = daemon
        .coordination(agent)
        .ask_human(AskHumanRequest {
            question: "may I?".to_owned(),
            ..Default::default()
        })
        .await
        .expect("agent AskHuman")
        .into_owned();
    assert_eq!(
        ask.session_id, session.session_id,
        "session is taken from the token"
    );
    daemon
        .coordination(agent)
        .report_task_status(ReportTaskStatusRequest {
            state: "progress".to_owned(),
            summary: "working".to_owned(),
            ..Default::default()
        })
        .await
        .expect("agent ReportTaskStatus");
    daemon
        .workspace(agent)
        .analyze_worktrees(AnalyzeWorktreesRequest {
            project_id: project.project_id.clone(),
            ..Default::default()
        })
        .await
        .expect("agent AnalyzeWorktrees");

    // Denied: human inbox, admin and session-control RPCs.
    assert_code(
        daemon
            .coordination(agent)
            .resolve_ask(ResolveAskRequest {
                ask_id: ask.ask_id.clone(),
                answer: "self-approve".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        daemon
            .coordination(agent)
            .list_pending_asks(Empty::default())
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        daemon
            .workspace(agent)
            .register_project(RegisterProjectRequest {
                repo_root: repo.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        daemon
            .cluster(agent)
            .register_peer(RegisterPeerRequest {
                alias: "evil".to_owned(),
                endpoint_url: "https://evil.invalid".to_owned(),
                ed25519_pubkey: "AAAA".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        daemon
            .session(agent)
            .stop_session(StopSessionRequest {
                session_id: other.session_id.clone(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );
    // Allowed RPCs are still pinned to the token's session and project.
    assert_code(
        daemon
            .coordination(agent)
            .ask_human(AskHumanRequest {
                session_id: other.session_id.clone(),
                question: "spoof".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );
    let foreign = daemon.handle().mint_session_token(&other.session_id, None);
    assert_code(
        daemon
            .workspace(Some(&foreign))
            .analyze_worktrees(AnalyzeWorktreesRequest {
                project_id: project.project_id.clone(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );
    // Forged / malformed tokens are unauthenticated.
    let forged = format!("{token}x");
    assert_code(
        daemon
            .coordination(Some(&forged))
            .ask_human(AskHumanRequest {
                question: "forged".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::Unauthenticated,
    );
    assert_code(
        daemon
            .cluster(Some("garbage"))
            .ping(PingRequest::default())
            .await,
        ErrorCode::Unauthenticated,
    );
    // The operator can still do everything, and the agent's session is untouched.
    let still = daemon
        .session(None)
        .get_session(GetSessionRequest {
            session_id: other.session_id.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(still.status, SessionStatus::SESSION_STATUS_RUNNING);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watch_events_replays_cursor_without_gap_and_reports_cursor_loss() {
    let daemon = TestDaemon::start_with(|config| config.event_ring_capacity = 8).await;
    let session = pty_session(&daemon, "", false).await;
    let report = |summary: &str| ReportTaskStatusRequest {
        session_id: session.session_id.clone(),
        state: "progress".to_owned(),
        summary: summary.to_owned(),
        ..Default::default()
    };
    let cursor = daemon.latest_seq().await;
    for i in 0..3 {
        daemon
            .coordination(None)
            .report_task_status(report(&format!("r{i}")))
            .await
            .unwrap();
    }
    // Let the fire-and-forget publications land before replaying.
    tokio::time::timeout(Duration::from_secs(10), async {
        while daemon.latest_seq().await < cursor + 3 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("events persisted");

    let mut replay = daemon
        .session(None)
        .watch_events(WatchEventsRequest {
            after_seq: cursor,
            session_ids: vec![session.session_id.clone()],
            ..Default::default()
        })
        .await
        .expect("WatchEvents replay");
    for i in 0..3 {
        let event = next_event(&mut replay).await;
        assert_eq!(event.seq, cursor + 1 + i);
        assert!(
            matches!(&event.payload, Some(Payload::TaskReported(t)) if t.summary == format!("r{i}"))
        );
    }
    // Seamless live tail: the next event follows with no gap and no duplicate.
    daemon
        .coordination(None)
        .report_task_status(report("live"))
        .await
        .unwrap();
    let live = next_event(&mut replay).await;
    assert_eq!(live.seq, cursor + 4);
    assert!(matches!(&live.payload, Some(Payload::TaskReported(t)) if t.summary == "live"));

    // Push the cursor out of the 8-entry ring: replaying from it is `out_of_range`.
    for i in 0..10 {
        daemon
            .coordination(None)
            .report_task_status(report(&format!("flood{i}")))
            .await
            .unwrap();
    }
    for _ in 0..10 {
        next_event(&mut replay).await;
    }
    let gap = match daemon
        .session(None)
        .watch_events(WatchEventsRequest {
            after_seq: cursor,
            ..Default::default()
        })
        .await
    {
        Err(error) => Err(error),
        Ok(mut stream) => stream
            .message::<soramux_proto::v1::DaemonEvent>()
            .await
            .map(|_| ()),
    };
    assert_code(gap, ErrorCode::OutOfRange);
    let latest = daemon.latest_seq().await;
    let ahead = match daemon
        .session(None)
        .watch_events(WatchEventsRequest {
            after_seq: latest + 100,
            ..Default::default()
        })
        .await
    {
        Err(error) => Err(error),
        Ok(mut stream) => stream
            .message::<soramux_proto::v1::DaemonEvent>()
            .await
            .map(|_| ()),
    };
    assert_code(ahead, ErrorCode::OutOfRange);
    // Resuming from latest_event_seq works.
    daemon
        .session(None)
        .watch_events(WatchEventsRequest {
            after_seq: latest,
            ..Default::default()
        })
        .await
        .expect("resume from latest");
    daemon.stop().await;
}

type Ws = tokio_tungstenite::WebSocketStream<tokio::net::UnixStream>;

async fn ws_connect(daemon: &TestDaemon, session_id: &str) -> Ws {
    let soramux_daemon::LocalEndpoint::Unix(path) = &daemon.endpoint else {
        unreachable!()
    };
    let stream = tokio::net::UnixStream::connect(path).await.unwrap();
    let url = format!("ws://localhost/ws/pty?session_id={session_id}&cluster_id=local");
    let (ws, _) = tokio_tungstenite::client_async(url, stream)
        .await
        .expect("WebSocket upgrade over UDS");
    ws
}

async fn ws_send(ws: &mut Ws, payload: ClientPayload) {
    let frame = WsClientFrame {
        payload: Some(payload),
        ..Default::default()
    };
    ws.send(WsMessage::Binary(frame.encode_to_vec().into()))
        .await
        .unwrap();
}

/// Next server frame; `Err(code)` when the server closed.
async fn ws_next(ws: &mut Ws) -> Result<WsServerFrame, Option<CloseCode>> {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(15), ws.next())
            .await
            .expect("ws frame timed out");
        match message {
            Some(Ok(WsMessage::Binary(bytes))) => {
                return Ok(WsServerFrame::decode_from_slice(&bytes).unwrap());
            }
            Some(Ok(WsMessage::Close(frame))) => return Err(frame.map(|f| f.code)),
            Some(Ok(_)) => {}
            Some(Err(_)) | None => return Err(None),
        }
    }
}

/// Reads frames until the accumulated `stdout_data` contains `needle`.
async fn ws_read_until(ws: &mut Ws, needle: &str) -> String {
    let mut out = String::new();
    while !out.contains(needle) {
        match ws_next(ws).await {
            Ok(WsServerFrame {
                payload: Some(ServerPayload::StdoutData(bytes)),
                ..
            }) => out.push_str(&String::from_utf8_lossy(&bytes)),
            Ok(_) => {}
            Err(code) => panic!("socket closed ({code:?}) before `{needle}`; got {out:?}"),
        }
    }
    out
}

async fn ws_auth(ws: &mut Ws, handshake: AuthHandshake) -> (AuthAck, Vec<WsServerFrame>) {
    ws_send(ws, ClientPayload::Auth(Box::new(handshake))).await;
    let mut frames = Vec::new();
    loop {
        let frame = ws_next(ws).await.expect("auth_ack");
        match frame.payload {
            Some(ServerPayload::AuthAck(ack)) => return (*ack, frames),
            _ => frames.push(frame),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ws_pty_controller_observer_control_plane_and_handoff() {
    let daemon = TestDaemon::start().await;
    let session = pty_session(&daemon, "", false).await;
    let sid = session.session_id.clone();
    let token = daemon.handle().mint_session_token(&sid, None);

    let mut observer = ws_connect(&daemon, &sid).await;
    let (observer_ack, observer_early) = ws_auth(
        &mut observer,
        AuthHandshake {
            bearer_token: token.clone(),
            role: PtyAttachRole::PTY_ATTACH_ROLE_OBSERVER.into(),
            client_id: "observer-window".to_owned(),
            ..Default::default()
        },
    )
    .await;
    assert!(observer_ack.ok, "{}", observer_ack.message);
    assert_eq!(
        observer_ack.granted_role.as_known(),
        Some(PtyAttachRole::PTY_ATTACH_ROLE_OBSERVER)
    );
    // An observer can observe output.
    ws_send(&mut observer, ClientPayload::PingNonce(9)).await;
    loop {
        match ws_next(&mut observer).await.unwrap().payload {
            Some(ServerPayload::PongNonce(n)) => {
                assert_eq!(n, 9);
                break;
            }
            Some(ServerPayload::StdoutData(_) | ServerPayload::ControlChanged(_)) => {}
            other => panic!("unexpected observer frame: {other:?}"),
        }
    }
    assert!(observer_early.is_empty());

    let mut controller = ws_connect(&daemon, &sid).await;
    let (controller_ack, _controller_frames) = ws_auth(
        &mut controller,
        AuthHandshake {
            bearer_token: token.clone(),
            replay_scrollback: false,
            role: PtyAttachRole::PTY_ATTACH_ROLE_CONTROLLER.into(),
            client_id: "controller-window".to_owned(),
            take_control: true,
            ..Default::default()
        },
    )
    .await;
    assert!(controller_ack.ok, "{}", controller_ack.message);
    assert_eq!(
        controller_ack.granted_role.as_known(),
        Some(PtyAttachRole::PTY_ATTACH_ROLE_CONTROLLER)
    );
    assert_eq!(controller_ack.controller_client_id, "controller-window");

    // The controller's resize is applied and fanned out as control_changed.
    ws_send(
        &mut controller,
        ClientPayload::Resize(Box::new(PtyResize {
            cols: 100,
            rows: 30,
            ..Default::default()
        })),
    )
    .await;
    loop {
        match ws_next(&mut controller).await.unwrap().payload {
            Some(ServerPayload::ControlChanged(control))
                if control.controller_client_id == "controller-window"
                    && (control.cols, control.rows) == (100, 30) =>
            {
                break;
            }
            Some(ServerPayload::ControlChanged(_) | ServerPayload::StdoutData(_)) => {}
            other => panic!("expected resized control_changed, got {other:?}"),
        }
    }

    // The observer gets control_changed too, and writing/resizing is rejected non-fatally.
    ws_send(
        &mut observer,
        ClientPayload::StdinData(b"observer-write\n".to_vec()),
    )
    .await;
    loop {
        match ws_next(&mut observer).await.unwrap().payload {
            Some(ServerPayload::Error(reason)) => {
                assert!(reason.contains("observer cannot write"), "{reason}");
                break;
            }
            Some(ServerPayload::ControlChanged(_) | ServerPayload::StdoutData(_)) => {}
            other => panic!("unexpected observer frame: {other:?}"),
        }
    }
    ws_send(
        &mut observer,
        ClientPayload::Resize(Box::new(PtyResize {
            cols: 80,
            rows: 24,
            ..Default::default()
        })),
    )
    .await;
    loop {
        match ws_next(&mut observer).await.unwrap().payload {
            Some(ServerPayload::Error(reason)) => {
                assert!(reason.contains("observer cannot write"), "{reason}");
                break;
            }
            Some(ServerPayload::ControlChanged(_) | ServerPayload::StdoutData(_)) => {}
            other => panic!("unexpected observer frame: {other:?}"),
        }
    }
    // The observer remains attached after rejection.
    ws_send(&mut observer, ClientPayload::PingNonce(10)).await;
    loop {
        match ws_next(&mut observer).await.unwrap().payload {
            Some(ServerPayload::PongNonce(10)) => break,
            Some(ServerPayload::StdoutData(_) | ServerPayload::ControlChanged(_)) => {}
            other => panic!("observer closed or got unexpected frame: {other:?}"),
        }
    }

    // A second controller can claim control without reconnecting.
    let mut second = ws_connect(&daemon, &sid).await;
    let (second_ack, _) = ws_auth(
        &mut second,
        AuthHandshake {
            bearer_token: token.clone(),
            role: PtyAttachRole::PTY_ATTACH_ROLE_CONTROLLER.into(),
            client_id: "second-window".to_owned(),
            take_control: false,
            ..Default::default()
        },
    )
    .await;
    assert!(second_ack.ok);
    assert_eq!(second_ack.controller_client_id, "controller-window");
    ws_send(&mut second, ClientPayload::ClaimControl(true)).await;
    loop {
        match ws_next(&mut second).await.unwrap().payload {
            Some(ServerPayload::ControlChanged(control))
                if control.controller_client_id == "second-window" =>
            {
                break;
            }
            Some(ServerPayload::StdoutData(_)) => {}
            other => panic!("expected claim control_changed, got {other:?}"),
        }
    }
    // The former controller sees the handoff.
    loop {
        match ws_next(&mut controller).await.unwrap().payload {
            Some(ServerPayload::ControlChanged(control))
                if control.controller_client_id == "second-window" =>
            {
                break;
            }
            Some(ServerPayload::StdoutData(_)) => {}
            other => panic!("expected handoff control_changed, got {other:?}"),
        }
    }

    // Resize from the non-controlling controller is ignored without closing it.
    ws_send(
        &mut controller,
        ClientPayload::Resize(Box::new(PtyResize {
            cols: 40,
            rows: 10,
            ..Default::default()
        })),
    )
    .await;
    ws_send(&mut controller, ClientPayload::PingNonce(11)).await;
    loop {
        match ws_next(&mut controller).await.unwrap().payload {
            Some(ServerPayload::PongNonce(11)) => break,
            Some(ServerPayload::StdoutData(_) | ServerPayload::ControlChanged(_)) => {}
            other => panic!("non-controlling controller closed: {other:?}"),
        }
    }

    // Dropping the active controller promotes the remaining controller.
    drop(second);
    loop {
        match ws_next(&mut controller).await.unwrap().payload {
            Some(ServerPayload::ControlChanged(control))
                if control.controller_client_id == "controller-window" =>
            {
                break;
            }
            Some(ServerPayload::StdoutData(_)) => {}
            other => panic!("expected automatic controller handoff, got {other:?}"),
        }
    }

    // Backward-compatible legacy handshake: UNSPECIFIED resolves to a bracketed controller.
    let mut legacy = ws_connect(&daemon, &sid).await;
    let (legacy_ack, _) = ws_auth(
        &mut legacy,
        AuthHandshake {
            bearer_token: token,
            replay_scrollback: false,
            ..Default::default()
        },
    )
    .await;
    assert!(legacy_ack.ok);
    assert_eq!(
        legacy_ack.granted_role.as_known(),
        Some(PtyAttachRole::PTY_ATTACH_ROLE_CONTROLLER)
    );

    daemon
        .session(None)
        .stop_session(StopSessionRequest {
            session_id: sid,
            ..Default::default()
        })
        .await
        .expect("StopSession");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_layout_crud_defaults_events_and_operator_only() {
    let daemon = TestDaemon::start().await;
    let mut events = daemon
        .session(None)
        .watch_events(WatchEventsRequest::default())
        .await
        .expect("WatchEvents");

    let save = |preset_id: &str, name: &str, client_kind: &str, is_default: bool| {
        SaveWorkspaceLayoutRequest {
            preset_id: preset_id.to_owned(),
            name: name.to_owned(),
            scope: "global".to_owned(),
            client_kind: client_kind.to_owned(),
            schema_version: 1,
            layout_json: r#"{"version":1,"grid":{"root":{"type":"branch"}}}"#.to_owned(),
            is_default,
            ..Default::default()
        }
    };

    let first = daemon
        .workspace(None)
        .save_workspace_layout(save("default", "Default", "web", true))
        .await
        .expect("SaveWorkspaceLayout")
        .into_owned();
    assert_eq!(first.preset_id, "default");
    assert!(first.is_default);
    assert!(first.updated_unix_ms > 0);
    let (event, _) = wait_for(&mut events, |event| {
        matches!(event.payload, Some(Payload::WorkspaceLayoutChanged(_)))
    })
    .await;
    let Some(Payload::WorkspaceLayoutChanged(changed)) = event.payload else {
        unreachable!()
    };
    assert_eq!(changed.preset_id, "default");
    assert!(!changed.deleted);
    assert_eq!(
        changed.preset.into_option().map(|p| p.name),
        Some("Default".to_owned())
    );

    // A second default replaces the first within (scope, client_kind).
    let second = daemon
        .workspace(None)
        .save_workspace_layout(save("review", "Review", "web", true))
        .await
        .expect("SaveWorkspaceLayout review")
        .into_owned();
    assert!(second.is_default);
    let listed = daemon
        .workspace(None)
        .list_workspace_layouts(ListWorkspaceLayoutsRequest {
            scope: "global".to_owned(),
            client_kind: "web".to_owned(),
            ..Default::default()
        })
        .await
        .expect("ListWorkspaceLayouts")
        .into_owned();
    assert_eq!(listed.presets.len(), 2);
    assert_eq!(listed.presets[0].preset_id, "review");
    assert!(listed.presets[0].is_default);
    assert!(!listed.presets[1].is_default);

    // Empty preset_id assigns a UUIDv7; empty scope/client_kind use defaults.
    let generated = daemon
        .workspace(None)
        .save_workspace_layout(SaveWorkspaceLayoutRequest {
            name: "Generated".to_owned(),
            layout_json: "{}".to_owned(),
            schema_version: 1,
            ..Default::default()
        })
        .await
        .expect("SaveWorkspaceLayout generated")
        .into_owned();
    assert!(!generated.preset_id.is_empty());
    assert_eq!(generated.scope, "global");
    assert_eq!(generated.client_kind, "web");

    // Validation is typed invalid_argument.
    for request in [
        SaveWorkspaceLayoutRequest {
            name: "bad-id".to_owned(),
            preset_id: "with space".to_owned(),
            scope: "global".to_owned(),
            client_kind: "web".to_owned(),
            schema_version: 1,
            layout_json: "{}".to_owned(),
            ..Default::default()
        },
        SaveWorkspaceLayoutRequest {
            name: "bad-json".to_owned(),
            scope: "global".to_owned(),
            client_kind: "web".to_owned(),
            schema_version: 1,
            layout_json: "not json".to_owned(),
            ..Default::default()
        },
        SaveWorkspaceLayoutRequest {
            name: "bad-scope".to_owned(),
            scope: "workspace:x".to_owned(),
            client_kind: "web".to_owned(),
            schema_version: 1,
            layout_json: "{}".to_owned(),
            ..Default::default()
        },
        SaveWorkspaceLayoutRequest {
            name: "bad-client".to_owned(),
            scope: "global".to_owned(),
            client_kind: "desktop".to_owned(),
            schema_version: 1,
            layout_json: "{}".to_owned(),
            ..Default::default()
        },
        SaveWorkspaceLayoutRequest {
            name: "bad-schema".to_owned(),
            scope: "global".to_owned(),
            client_kind: "web".to_owned(),
            schema_version: 0,
            layout_json: "{}".to_owned(),
            ..Default::default()
        },
    ] {
        assert_code(
            daemon.workspace(None).save_workspace_layout(request).await,
            ErrorCode::InvalidArgument,
        );
    }

    // Delete publishes a tombstone and is idempotent at the RPC surface.
    let (delete_event, _) = {
        daemon
            .workspace(None)
            .delete_workspace_layout(DeleteWorkspaceLayoutRequest {
                preset_id: "review".to_owned(),
                ..Default::default()
            })
            .await
            .expect("DeleteWorkspaceLayout");
        wait_for(&mut events, |event| {
            matches!(
                &event.payload,
                Some(Payload::WorkspaceLayoutChanged(changed))
                    if changed.deleted && changed.preset_id == "review"
            )
        })
        .await
    };
    let Some(Payload::WorkspaceLayoutChanged(delete_event)) = delete_event.payload else {
        unreachable!()
    };
    assert!(delete_event.deleted);
    let remaining = daemon
        .workspace(None)
        .list_workspace_layouts(ListWorkspaceLayoutsRequest {
            client_kind: "web".to_owned(),
            ..Default::default()
        })
        .await
        .expect("ListWorkspaceLayouts after delete")
        .into_owned();
    assert!(
        remaining
            .presets
            .iter()
            .all(|preset| preset.preset_id != "review")
    );
    daemon
        .workspace(None)
        .delete_workspace_layout(DeleteWorkspaceLayoutRequest {
            preset_id: "review".to_owned(),
            ..Default::default()
        })
        .await
        .expect("idempotent delete");
    assert_code(
        daemon
            .workspace(None)
            .delete_workspace_layout(DeleteWorkspaceLayoutRequest::default())
            .await,
        ErrorCode::InvalidArgument,
    );

    // Agent tokens are denied all three layout procedures before validation.
    let agent_token = daemon.handle().mint_session_token("s-agent", None);
    assert_code(
        daemon
            .workspace(Some(&agent_token))
            .list_workspace_layouts(ListWorkspaceLayoutsRequest::default())
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        daemon
            .workspace(Some(&agent_token))
            .save_workspace_layout(save("agent", "Agent", "web", false))
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        daemon
            .workspace(Some(&agent_token))
            .delete_workspace_layout(DeleteWorkspaceLayoutRequest {
                preset_id: "default".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );

    let _: &WorkspaceLayoutPreset = &first;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pty_session_over_ws_pty_binary_frames() {
    let daemon = TestDaemon::start().await;
    let session = pty_session(&daemon, "", false).await;
    assert_eq!(session.transport, AgentTransport::AGENT_TRANSPORT_PTY);
    assert_eq!(session.status, SessionStatus::SESSION_STATUS_RUNNING);
    assert!(
        session.provider_id.is_empty(),
        "legacy custom_command sessions have no canonical provider id"
    );
    // A built-in provider without an explicit `provider_id` persists the canonical id.
    let stored = daemon
        .session(None)
        .get_session(GetSessionRequest {
            session_id: session.session_id.clone(),
            ..Default::default()
        })
        .await
        .expect("GetSession")
        .into_owned();
    assert_eq!(stored.provider_id, session.provider_id);
    let sid = session.session_id.clone();

    // ACP-only controls are rejected for PTY sessions.
    assert_code(
        daemon
            .session(None)
            .cancel_prompt(CancelPromptRequest {
                session_id: sid.clone(),
                ..Default::default()
            })
            .await,
        ErrorCode::FailedPrecondition,
    );
    assert_code(
        daemon
            .session(None)
            .set_session_mode(SetSessionModeRequest {
                session_id: sid.clone(),
                mode_id: "code".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::FailedPrecondition,
    );

    // Text frames are rejected with 1003.
    let mut ws = ws_connect(&daemon, &sid).await;
    ws.send(WsMessage::Text("hi".into())).await.unwrap();
    assert_eq!(
        ws_next(&mut ws).await.unwrap_err(),
        Some(CloseCode::Unsupported)
    );

    // A wrong token is refused with auth_ack{ok=false} and 1008.
    let mut ws = ws_connect(&daemon, &sid).await;
    ws_send(
        &mut ws,
        ClientPayload::Auth(Box::new(AuthHandshake {
            bearer_token: "bogus".to_owned(),
            ..Default::default()
        })),
    )
    .await;
    match ws_next(&mut ws).await.unwrap().payload {
        Some(ServerPayload::AuthAck(ack)) => assert!(!ack.ok),
        other => panic!("expected auth_ack, got {other:?}"),
    }
    assert_eq!(ws_next(&mut ws).await.unwrap_err(), Some(CloseCode::Policy));

    // Authenticated with the session's own scoped token.
    let token = daemon.handle().mint_session_token(&sid, None);
    let mut ws = ws_connect(&daemon, &sid).await;
    ws_send(
        &mut ws,
        ClientPayload::Auth(Box::new(AuthHandshake {
            bearer_token: token,
            ..Default::default()
        })),
    )
    .await;
    match ws_next(&mut ws).await.unwrap().payload {
        Some(ServerPayload::AuthAck(ack)) => assert!(ack.ok, "{}", ack.message),
        other => panic!("expected auth_ack, got {other:?}"),
    }
    ws_send(&mut ws, ClientPayload::StdinData(b"hello-pty\n".to_vec())).await;
    ws_read_until(&mut ws, "hello-pty").await;
    ws_send(&mut ws, ClientPayload::PingNonce(42)).await;
    loop {
        match ws_next(&mut ws).await.unwrap().payload {
            Some(ServerPayload::PongNonce(n)) => {
                assert_eq!(n, 42);
                break;
            }
            Some(ServerPayload::StdoutData(_)) => {}
            other => panic!("expected pong, got {other:?}"),
        }
    }
    ws_send(
        &mut ws,
        ClientPayload::Resize(Box::new(PtyResize {
            cols: 0,
            rows: 10,
            ..Default::default()
        })),
    )
    .await;
    loop {
        match ws_next(&mut ws).await.unwrap().payload {
            Some(ServerPayload::Error(message)) => {
                assert!(message.contains("non-zero"), "{message}");
                break;
            }
            Some(ServerPayload::StdoutData(_)) => {}
            other => panic!("expected error frame, got {other:?}"),
        }
    }
    // SendPrompt on a PTY session writes to stdin.
    daemon
        .session(None)
        .send_prompt(SendPromptRequest {
            session_id: sid.clone(),
            text: "via-rpc\n".to_owned(),
            ..Default::default()
        })
        .await
        .expect("SendPrompt (PTY)");
    ws_read_until(&mut ws, "via-rpc").await;

    // A second socket with replay gets the scrollback first (operator: empty token).
    let mut replay = ws_connect(&daemon, &sid).await;
    ws_send(
        &mut replay,
        ClientPayload::Auth(Box::new(AuthHandshake {
            replay_scrollback: true,
            ..Default::default()
        })),
    )
    .await;
    assert!(matches!(
        ws_next(&mut replay).await.unwrap().payload,
        Some(ServerPayload::AuthAck(_))
    ));
    let history = ws_read_until(&mut replay, "via-rpc").await;
    assert!(history.contains("hello-pty"), "{history:?}");

    // EOF ends `cat`: `exited{0}` then close 1000 on every attached socket.
    ws_send(&mut ws, ClientPayload::StdinData(vec![0x04])).await;
    for socket in [&mut ws, &mut replay] {
        loop {
            match ws_next(socket).await {
                Ok(WsServerFrame {
                    payload: Some(ServerPayload::Exited(exit)),
                    ..
                }) => {
                    assert_eq!(exit.exit_code, 0);
                    break;
                }
                Ok(_) => {}
                Err(code) => panic!("closed ({code:?}) before `exited`"),
            }
        }
        assert_eq!(ws_next(socket).await.unwrap_err(), Some(CloseCode::Normal));
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let s = daemon
                .session(None)
                .get_session(GetSessionRequest {
                    session_id: sid.clone(),
                    ..Default::default()
                })
                .await
                .unwrap()
                .into_owned();
            if s.status == SessionStatus::SESSION_STATUS_STOPPED {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("session becomes STOPPED after the PTY exits");
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ws_pty_requires_auth_within_five_seconds() {
    let daemon = TestDaemon::start().await;
    let session = pty_session(&daemon, "", false).await;
    let mut ws = ws_connect(&daemon, &session.session_id).await;
    let started = std::time::Instant::now();
    assert_eq!(ws_next(&mut ws).await.unwrap_err(), Some(CloseCode::Policy));
    assert!(started.elapsed() >= Duration::from_secs(4));
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_stops_sessions_and_restart_recovers_state() {
    let daemon = TestDaemon::start().await;
    let session = pty_session(&daemon, "", false).await;
    let dir = daemon.stop().await;

    // Same data dir: the session was stopped by the graceful shutdown and stays stopped.
    let daemon = TestDaemon::start_in(dir, |_| {}).await;
    let sessions = daemon
        .session(None)
        .list_sessions(ListSessionsRequest {
            include_stopped: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    let found = sessions
        .sessions
        .iter()
        .find(|s| s.session_id == session.session_id)
        .expect("session persisted");
    assert_eq!(found.status, SessionStatus::SESSION_STATUS_STOPPED);
    assert!(
        daemon
            .session(None)
            .list_sessions(ListSessionsRequest::default())
            .await
            .unwrap()
            .into_owned()
            .sessions
            .is_empty()
    );
    // The event log survived: seq keeps increasing across restarts.
    assert!(daemon.latest_seq().await > 0);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_capabilities_scratch_session_and_pty_model_preconditions() {
    let daemon = TestDaemon::start().await;

    let caps = daemon
        .cluster(None)
        .list_agent_capabilities(Empty::default())
        .await
        .expect("ListAgentCapabilities")
        .into_owned();
    // ADR 0010 §3.6.8: one row per catalog entry (5 built-ins by default; no synthetic custom row).
    assert_eq!(caps.agents.len(), 5);
    let claude = caps
        .agents
        .iter()
        .find(|a| a.provider == AgentProvider::AGENT_PROVIDER_CLAUDE_CODE)
        .expect("Claude capability entry");
    assert_eq!(claude.provider_id, "claude_code");
    assert_eq!(claude.source, "none");
    assert_eq!(claude.source_kind, CapabilitySource::CAPABILITY_SOURCE_NONE);
    assert!(claude.models.is_empty());
    assert!(claude.efforts.is_empty());
    assert_eq!(claude.default_model_id, "");
    assert_eq!(claude.default_reasoning_effort, "");
    assert_eq!(claude.profile_id, "");
    assert!(
        caps.agents
            .iter()
            .all(|a| a.provider != AgentProvider::AGENT_PROVIDER_CUSTOM),
        "no synthetic AGENT_PROVIDER_CUSTOM row should be emitted when no custom/registry agents are configured"
    );

    // Reading capabilities must never auto-create missing default profiles.
    let profiles = daemon
        .account(None)
        .list_accounts(ListAccountsRequest::default())
        .await
        .expect("ListAccounts")
        .into_owned();
    assert!(profiles.accounts.is_empty());

    // GetProfileCapabilities & RefreshAgentCapabilities validation + non-blocking response.
    let single = daemon
        .cluster(None)
        .get_profile_capabilities(GetProfileCapabilitiesRequest {
            provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
            ..Default::default()
        })
        .await
        .expect("GetProfileCapabilities")
        .into_owned();
    assert_eq!(single.agents.len(), 1);
    assert_eq!(
        single.agents[0].provider,
        AgentProvider::AGENT_PROVIDER_CODEX
    );
    assert_eq!(
        single.agents[0].source_kind,
        CapabilitySource::CAPABILITY_SOURCE_NONE
    );

    assert_code(
        daemon
            .cluster(None)
            .get_profile_capabilities(GetProfileCapabilitiesRequest {
                profile_id: "nonexistent-profile".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::NotFound,
    );

    let refreshed = daemon
        .cluster(None)
        .refresh_agent_capabilities(RefreshAgentCapabilitiesRequest {
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            force: true,
            ..Default::default()
        })
        .await
        .expect("RefreshAgentCapabilities")
        .into_owned();
    assert_eq!(refreshed.agents.len(), 1);
    assert_eq!(
        refreshed.agents[0].provider,
        AgentProvider::AGENT_PROVIDER_CLAUDE_CODE
    );

    // Invalid model / effort values (leading '-' flag injection) are rejected up front.
    assert_code(
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "bad model".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                custom_command: "cat".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
                model_id: "--dangerously-skip-permissions".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );

    // No-project ("just chat on machine") session uses <data_dir>/scratch/<session_id>.
    assert_code(
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                title: "no project wt".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
                custom_command: "cat".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
                create_worktree: true,
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );

    let scratch = daemon
        .session(None)
        .create_session(CreateSessionRequest {
            title: "scratch chat".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
            custom_command: "cat".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
            model_id: "opus".to_owned(),
            reasoning_effort: "high".to_owned(),
            ..Default::default()
        })
        .await
        .expect("CreateSession without project")
        .into_owned();
    assert!(scratch.project_id.is_empty());
    assert!(!scratch.is_worktree);
    assert_eq!(
        Path::new(&scratch.working_dir),
        daemon.data_dir().join("scratch").join(&scratch.session_id)
    );
    assert!(Path::new(&scratch.working_dir).is_dir());
    // Custom PTY commands ignore model/effort with a warning and do not falsely echo them.
    assert!(scratch.model_id.is_empty());
    assert!(scratch.reasoning_effort.is_empty());

    // SetSessionModel is ACP-only (FAILED_PRECONDITION for PTY sessions).
    assert_code(
        daemon
            .session(None)
            .set_session_model(SetSessionModelRequest {
                session_id: scratch.session_id.clone(),
                model_id: "opus".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::FailedPrecondition,
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn browse_host_directory_is_confined_operator_only_and_feeds_register_project() {
    let host = tempfile::tempdir().unwrap();
    let root = host.path().join("workspace-root");
    let outside = host.path().join("outside-secret");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let repo = git_repo(&root, "demo-repo");
    std::fs::create_dir_all(root.join("plain-dir")).unwrap();
    std::fs::write(root.join("secret.txt"), "do not list").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("escape-link")).unwrap();

    let canonical_root = std::fs::canonicalize(&root).unwrap();
    let browse_root = canonical_root.clone();
    let daemon = TestDaemon::start_with(move |config| {
        config.browse_roots = vec![browse_root];
    })
    .await;

    // Default path lists the configured root, omits files and escaping symlinks, and detects git.
    let listing = daemon
        .workspace(None)
        .browse_host_directory(BrowseHostDirectoryRequest::default())
        .await
        .expect("BrowseHostDirectory")
        .into_owned();
    assert_eq!(listing.current_path, canonical_root.to_string_lossy());
    assert!(listing.parent_path.is_empty());
    assert_eq!(
        listing.allowed_roots,
        vec![canonical_root.to_string_lossy()]
    );
    let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["demo-repo", "plain-dir"]);
    let demo = listing
        .entries
        .iter()
        .find(|e| e.name == "demo-repo")
        .unwrap();
    assert!(demo.is_dir);
    assert!(demo.is_git_repo);
    assert_eq!(demo.git_branch, "main");
    assert_eq!(demo.path, repo.to_string_lossy());

    // Escapes (`..`, outside path, symlink escape) fail with PermissionDenied without leaking target.
    for bad in [
        format!("{}/../outside-secret", canonical_root.display()),
        outside.to_string_lossy().into_owned(),
        canonical_root
            .join("escape-link")
            .to_string_lossy()
            .into_owned(),
    ] {
        let err = daemon
            .workspace(None)
            .browse_host_directory(BrowseHostDirectoryRequest {
                path: bad,
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        let msg = err.message.as_deref().unwrap_or("");
        assert!(
            !msg.contains("outside-secret"),
            "error must not echo outside target: {msg}"
        );
    }

    // Scoped agent tokens are denied BrowseHostDirectory.
    let agent_token = daemon.handle().mint_session_token("s-agent", None);
    assert_code(
        daemon
            .workspace(Some(&agent_token))
            .browse_host_directory(BrowseHostDirectoryRequest::default())
            .await,
        ErrorCode::PermissionDenied,
    );

    // Picker "Open folder…" flow: RegisterProject on the discovered repo path is idempotent.
    let project = daemon
        .workspace(None)
        .register_project(RegisterProjectRequest {
            repo_root: demo.path.clone(),
            ..Default::default()
        })
        .await
        .expect("RegisterProject")
        .into_owned();
    assert_eq!(project.name, "demo-repo");
    assert_eq!(project.repo_root, repo.to_string_lossy());
    let again = daemon
        .workspace(None)
        .register_project(RegisterProjectRequest {
            repo_root: demo.path.clone(),
            ..Default::default()
        })
        .await
        .expect("idempotent RegisterProject")
        .into_owned();
    assert_eq!(again.project_id, project.project_id);

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn get_git_status_reports_worktree_changes_and_handles_scratch_sessions() {
    let daemon = TestDaemon::start().await;
    let repos = tempfile::tempdir().unwrap();
    let repo = git_repo(repos.path(), "changes-repo");

    let project = daemon
        .workspace(None)
        .register_project(RegisterProjectRequest {
            repo_root: repo.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .await
        .expect("RegisterProject")
        .into_owned();

    // 1. Worktree session with modified + untracked files and a commit ahead of main.
    let wt_session = pty_session(&daemon, &project.project_id, true).await;
    let wt_dir = Path::new(&wt_session.working_dir);
    std::fs::write(wt_dir.join("committed.txt"), "one\n").unwrap();
    let run_git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(wt_dir)
            .env("GIT_AUTHOR_NAME", "soramux-test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "soramux-test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    };
    run_git(&["add", "committed.txt"]);
    run_git(&["commit", "-q", "-m", "ahead commit"]);
    std::fs::write(wt_dir.join("README.md"), "# test repo\nline 2\nline 3\n").unwrap();
    std::fs::write(wt_dir.join("new-untracked.txt"), "u1\nu2\n").unwrap();

    let status = daemon
        .workspace(None)
        .get_git_status(GetGitStatusRequest {
            session_id: wt_session.session_id.clone(),
            ..Default::default()
        })
        .await
        .expect("GetGitStatus on worktree session")
        .into_owned();
    assert!(status.is_git_repo);
    assert!(status.is_worktree);
    assert_eq!(status.branch, wt_session.git_branch);
    assert_eq!(status.base_branch, "main");
    assert_eq!(status.ahead, 1);
    assert_eq!(status.behind, 0);
    assert_eq!(status.files.len(), 2);
    assert_eq!(status.total_insertions, 4);
    assert_eq!(status.total_deletions, 0);

    // 2. Scratch (non-git) session returns is_git_repo = false instead of erroring.
    let scratch = pty_session(&daemon, "", false).await;
    let scratch_status = daemon
        .workspace(None)
        .get_git_status(GetGitStatusRequest {
            session_id: scratch.session_id.clone(),
            ..Default::default()
        })
        .await
        .expect("GetGitStatus on scratch session")
        .into_owned();
    assert!(!scratch_status.is_git_repo);
    assert!(!scratch_status.is_worktree);
    assert!(scratch_status.files.is_empty());

    // 3. Agent tokens can inspect their own session's git status, but not another session's.
    let wt_token = daemon
        .handle()
        .mint_session_token(&wt_session.session_id, Some(&project.project_id));
    let own = daemon
        .workspace(Some(&wt_token))
        .get_git_status(GetGitStatusRequest {
            session_id: wt_session.session_id.clone(),
            ..Default::default()
        })
        .await
        .expect("agent own GetGitStatus")
        .into_owned();
    assert!(own.is_git_repo);
    assert_code(
        daemon
            .workspace(Some(&wt_token))
            .get_git_status(GetGitStatusRequest {
                session_id: scratch.session_id.clone(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adr0010_milestone2_transport_matrix_and_operator_rpc_auth() {
    let daemon = TestDaemon::start().await;

    // 1. Milestone 2 CreateSession transport matrix (ADR 0010 §5.2):
    // 1a. Built-in without ACP (cursor) + UNSPECIFIED -> FAILED_PRECONDITION + remediation hint.
    let cursor_unspec = daemon
        .session(None)
        .create_session(CreateSessionRequest {
            provider: AgentProvider::AGENT_PROVIDER_CURSOR.into(),
            transport: AgentTransport::AGENT_TRANSPORT_UNSPECIFIED.into(),
            ..Default::default()
        })
        .await
        .expect_err("Cursor UNSPECIFIED must fail closed in Milestone 2");
    assert_eq!(cursor_unspec.code, ErrorCode::FailedPrecondition);
    assert!(
        cursor_unspec.to_string().contains("runner_available="),
        "expected remediation hint: {cursor_unspec}"
    );

    // 1b. Built-in without ACP + explicit ACP -> FAILED_PRECONDITION.
    assert_code(
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                provider_id: "cursor".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                ..Default::default()
            })
            .await,
        ErrorCode::FailedPrecondition,
    );

    // 1c. Ad-hoc custom_command + UNSPECIFIED (without ACP custom entry) -> FAILED_PRECONDITION.
    let custom_unspec = daemon
        .session(None)
        .create_session(CreateSessionRequest {
            title: "custom unspec".to_owned(),
            custom_command: "cat".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_UNSPECIFIED.into(),
            ..Default::default()
        })
        .await
        .expect_err("custom_command + UNSPECIFIED must fail closed in Milestone 2");
    assert_eq!(custom_unspec.code, ErrorCode::FailedPrecondition);
    assert!(
        custom_unspec
            .to_string()
            .contains("specify AGENT_TRANSPORT_ACP or AGENT_TRANSPORT_TERMINAL"),
        "unexpected error message: {custom_unspec}"
    );

    // 1d. TERMINAL rejects built-in provider_id, built-in provider enum, initial_prompt, and
    // inject_orchestrator_prompt with INVALID_ARGUMENT.
    assert_code(
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                provider_id: "claude_code".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_TERMINAL.into(),
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );
    assert_code(
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
                transport: AgentTransport::AGENT_TRANSPORT_TERMINAL.into(),
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );
    assert_code(
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                provider_id: "terminal".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_TERMINAL.into(),
                initial_prompt: "rm -rf /".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );
    assert_code(
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                provider_id: "terminal".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_TERMINAL.into(),
                inject_orchestrator_prompt: true,
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );

    // 1e. Terminal-transport custom:<slug> reports default_transport = TERMINAL and launches on
    // UNSPECIFIED; ACP transport against it is rejected with INVALID_ARGUMENT.
    let term_cap = daemon
        .cluster(None)
        .upsert_custom_agent(UpsertCustomAgentRequest {
            slug: "ops-shell".to_owned(),
            display_name: "Ops Shell".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_TERMINAL.into(),
            command: vec!["/bin/sh".to_owned()],
            ..Default::default()
        })
        .await
        .expect("UpsertCustomAgent (terminal)")
        .into_owned();
    assert_eq!(term_cap.provider_id, "custom:ops-shell");
    assert_eq!(
        term_cap.default_transport,
        AgentTransport::AGENT_TRANSPORT_TERMINAL
    );
    assert_code(
        daemon
            .session(None)
            .create_session(CreateSessionRequest {
                provider_id: "custom:ops-shell".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );
    let custom_term = daemon
        .session(None)
        .create_session(CreateSessionRequest {
            provider_id: "custom:ops-shell".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_UNSPECIFIED.into(),
            ..Default::default()
        })
        .await
        .expect("CreateSession (custom terminal via UNSPECIFIED)")
        .into_owned();
    assert_eq!(
        custom_term.transport,
        AgentTransport::AGENT_TRANSPORT_TERMINAL
    );
    assert_eq!(custom_term.provider_id, "custom:ops-shell");
    assert_eq!(custom_term.profile_id, "");
    daemon
        .session(None)
        .stop_session(StopSessionRequest {
            session_id: custom_term.session_id,
            force_kill: true,
            ..Default::default()
        })
        .await
        .expect("StopSession (custom terminal)");

    // 2. Operator calls to the management RPCs succeed / validate properly.
    let reg = daemon
        .cluster(None)
        .list_acp_registry(ListAcpRegistryRequest::default())
        .await
        .expect("ListAcpRegistry")
        .into_owned();
    assert!(reg.entries.is_empty());
    assert_eq!(reg.synced_unix_ms, 0);

    let reloaded = daemon
        .cluster(None)
        .reload_agent_config(Empty::default())
        .await
        .expect("ReloadAgentConfig")
        .into_owned();
    assert_eq!(reloaded.agents.len(), 6);

    assert_code(
        daemon
            .cluster(None)
            .install_agent_adapter(InstallAgentAdapterRequest::default())
            .await,
        ErrorCode::InvalidArgument,
    );
    assert_code(
        daemon
            .cluster(None)
            .upsert_custom_agent(UpsertCustomAgentRequest::default())
            .await,
        ErrorCode::InvalidArgument,
    );
    assert_code(
        daemon
            .cluster(None)
            .remove_custom_agent(RemoveCustomAgentRequest::default())
            .await,
        ErrorCode::InvalidArgument,
    );

    // 3. Explicit AGENT_TRANSPORT_PTY still works (deprecated opt-in), and scoped agent tokens
    // are refused with PERMISSION_DENIED on all six operator RPCs.
    let session = pty_session(&daemon, "", false).await;
    assert_eq!(session.transport, AgentTransport::AGENT_TRANSPORT_PTY);
    let agent_token = daemon
        .handle()
        .mint_session_token(&session.session_id, None);
    let agent_cluster = daemon.cluster(Some(&agent_token));
    assert_code(
        agent_cluster.sync_acp_registry(Empty::default()).await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        agent_cluster
            .list_acp_registry(ListAcpRegistryRequest::default())
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        agent_cluster
            .install_agent_adapter(InstallAgentAdapterRequest::default())
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        agent_cluster
            .upsert_custom_agent(UpsertCustomAgentRequest::default())
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        agent_cluster
            .remove_custom_agent(RemoveCustomAgentRequest::default())
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        agent_cluster.reload_agent_config(Empty::default()).await,
        ErrorCode::PermissionDenied,
    );

    daemon.stop().await;
}

async fn ws_auth_with_kind(
    ws: &mut Ws,
    bearer_token: &str,
    replay_scrollback: bool,
    kind: PtyKind,
) -> (bool, String) {
    ws_send(
        ws,
        ClientPayload::Auth(Box::new(AuthHandshake {
            bearer_token: bearer_token.to_owned(),
            replay_scrollback,
            kind: kind.into(),
            ..Default::default()
        })),
    )
    .await;
    match ws_next(ws).await {
        Ok(WsServerFrame {
            payload: Some(ServerPayload::AuthAck(ack)),
            ..
        }) => (ack.ok, ack.message),
        other => panic!("expected auth_ack, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adr0010_standalone_terminal_session_profiles_ws_pty_and_exit() {
    let daemon = TestDaemon::start().await;

    let mut events = daemon
        .session(None)
        .watch_events(WatchEventsRequest::default())
        .await
        .expect("WatchEvents");

    // --- 1. Profile-less standalone Terminal session ---
    let term = daemon
        .session(None)
        .create_session(CreateSessionRequest {
            title: "standalone shell".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_TERMINAL.into(),
            custom_command: "/bin/sh".to_owned(),
            ..Default::default()
        })
        .await
        .expect("CreateSession (profile-less Terminal)")
        .into_owned();
    let tid = term.session_id.clone();
    assert_eq!(term.transport, AgentTransport::AGENT_TRANSPORT_TERMINAL);
    assert_eq!(term.provider, AgentProvider::AGENT_PROVIDER_CUSTOM);
    assert_eq!(term.provider_id, "terminal");
    assert_eq!(term.profile_id, "");
    assert_eq!(term.status, SessionStatus::SESSION_STATUS_RUNNING);

    // SendPrompt and SwitchSessionAccount are rejected with FAILED_PRECONDITION.
    assert_code(
        daemon
            .session(None)
            .send_prompt(SendPromptRequest {
                session_id: tid.clone(),
                text: "echo nope\n".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::FailedPrecondition,
    );
    let codex_profile = daemon
        .account(None)
        .create_account_profile(CreateAccountProfileRequest {
            name: "codex-term".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
            ..Default::default()
        })
        .await
        .expect("CreateAccountProfile (codex)")
        .into_owned();
    assert_code(
        daemon
            .session(None)
            .switch_session_account(SwitchSessionAccountRequest {
                session_id: tid.clone(),
                new_profile_id: codex_profile.profile_id.clone(),
                auto_resume: false,
                ..Default::default()
            })
            .await,
        ErrorCode::FailedPrecondition,
    );

    // /ws/pty rejects PTY_KIND_AGENT on a standalone Terminal session.
    let mut bad_ws = ws_connect(&daemon, &tid).await;
    let (ok, _) = ws_auth_with_kind(&mut bad_ws, "", false, PtyKind::PTY_KIND_AGENT).await;
    assert!(!ok, "PTY_KIND_AGENT must be rejected on TERMINAL session");
    assert_eq!(
        ws_next(&mut bad_ws).await.unwrap_err(),
        Some(CloseCode::Policy)
    );

    // /ws/pty with PTY_KIND_TERMINAL attaches directly to the session's own live PTY (no second shell),
    // and mints no SORAMUX_SESSION_TOKEN / SORAMUX_SOCKET.
    let mut ws1 = ws_connect(&daemon, &tid).await;
    let (ok, why) = ws_auth_with_kind(&mut ws1, "", false, PtyKind::PTY_KIND_TERMINAL).await;
    assert!(ok, "PTY_KIND_TERMINAL attach failed: {why}");
    ws_send(
        &mut ws1,
        ClientPayload::StdinData(
            b"SHARED_SHELL_TAG=same-pty-ok; echo \"TOK=${SORAMUX_SESSION_TOKEN:-NONE} SOCK=${SORAMUX_SOCKET:-NONE} TAG=$SHARED_SHELL_TAG\"\n"
                .to_vec(),
        ),
    )
    .await;
    // Wait for the fully expanded output line. The PTY echoes the typed command first, and that
    // echo already contains `TAG=same-pty-ok` (from `SHARED_SHELL_TAG=same-pty-ok`), so matching
    // only the tag returns before the shell has printed anything.
    let out1 = ws_read_until(&mut ws1, "TOK=NONE SOCK=NONE TAG=same-pty-ok").await;
    assert!(out1.contains("TOK=NONE"), "session token leaked: {out1}");
    assert!(out1.contains("SOCK=NONE"), "soramux socket leaked: {out1}");

    // Second attach (even via PTY_KIND_UNSPECIFIED) lands on the SAME shell process, not a second shell.
    let mut ws2 = ws_connect(&daemon, &tid).await;
    let (ok, why) = ws_auth_with_kind(&mut ws2, "", false, PtyKind::PTY_KIND_UNSPECIFIED).await;
    assert!(ok, "second attach via UNSPECIFIED failed: {why}");
    ws_send(
        &mut ws2,
        ClientPayload::StdinData(b"echo \"SECOND=$SHARED_SHELL_TAG\"\n".to_vec()),
    )
    .await;
    ws_read_until(&mut ws2, "SECOND=same-pty-ok").await;
    drop(ws2);

    // Only 1 active session is counted.
    let info = daemon
        .cluster(None)
        .get_cluster_info(Empty::default())
        .await
        .unwrap()
        .into_owned();
    assert_eq!(info.active_sessions, 1);

    // Exiting the shell (even with a non-zero exit code) transitions the Terminal session to
    // SESSION_STATUS_STOPPED (never FAILED).
    ws_send(&mut ws1, ClientPayload::StdinData(b"exit 7\n".to_vec())).await;
    loop {
        match ws_next(&mut ws1).await {
            Ok(WsServerFrame {
                payload: Some(ServerPayload::Exited(exit)),
                ..
            }) => {
                assert_eq!(exit.exit_code, 7);
                break;
            }
            Ok(_) => {}
            Err(code) => panic!("closed ({code:?}) before exited frame"),
        }
    }
    assert_eq!(
        ws_next(&mut ws1).await.unwrap_err(),
        Some(CloseCode::Normal)
    );
    let _ = wait_for(&mut events, |ev| {
        matches!(
            ev.payload.as_ref(),
            Some(Payload::SessionUpserted(s))
                if s.session_id == tid && s.status == SessionStatus::SESSION_STATUS_STOPPED
        )
    })
    .await;

    // Attaching /ws/pty to a stopped standalone Terminal session is rejected (no second shell).
    let mut stopped_ws = ws_connect(&daemon, &tid).await;
    let (ok, msg) = ws_auth_with_kind(&mut stopped_ws, "", false, PtyKind::PTY_KIND_TERMINAL).await;
    assert!(!ok, "stopped standalone terminal must reject /ws/pty");
    assert!(msg.contains("stopped"), "unexpected error message: {msg}");
    assert_eq!(
        ws_next(&mut stopped_ws).await.unwrap_err(),
        Some(CloseCode::Policy)
    );

    // --- 2. Standalone Terminal session with a codex profile sets CODEX_HOME ---
    let codex_term = daemon
        .session(None)
        .create_session(CreateSessionRequest {
            provider_id: "terminal".to_owned(),
            profile_id: codex_profile.profile_id.clone(),
            transport: AgentTransport::AGENT_TRANSPORT_UNSPECIFIED.into(),
            custom_command: "/bin/sh".to_owned(),
            ..Default::default()
        })
        .await
        .expect("CreateSession (Terminal with codex profile)")
        .into_owned();
    assert_eq!(
        codex_term.transport,
        AgentTransport::AGENT_TRANSPORT_TERMINAL
    );
    assert_eq!(codex_term.provider, AgentProvider::AGENT_PROVIDER_CODEX);
    assert_eq!(codex_term.provider_id, "terminal");
    assert_eq!(codex_term.profile_id, codex_profile.profile_id);

    let mut ws_codex = ws_connect(&daemon, &codex_term.session_id).await;
    let (ok, why) = ws_auth_with_kind(&mut ws_codex, "", false, PtyKind::PTY_KIND_TERMINAL).await;
    assert!(ok, "attach to codex-profile terminal failed: {why}");
    ws_send(
        &mut ws_codex,
        ClientPayload::StdinData(
            b"echo \"CH=${CODEX_HOME:-NONE} TOK=${SORAMUX_SESSION_TOKEN:-NONE}\"\n".to_vec(),
        ),
    )
    .await;
    // Match the whole expanded line (not the echoed `${...}` command) so `TOK=` is already read.
    let expected_ch = format!("CH={} TOK=NONE", codex_profile.isolated_config_dir);
    let out_codex = ws_read_until(&mut ws_codex, &expected_ch).await;
    assert!(
        out_codex.contains("TOK=NONE"),
        "session token leaked in profile-bound terminal: {out_codex}"
    );
    drop(ws_codex);

    daemon
        .session(None)
        .stop_session(StopSessionRequest {
            session_id: codex_term.session_id,
            force_kill: true,
            ..Default::default()
        })
        .await
        .expect("StopSession (codex terminal)");

    // --- 3. Terminal-transport custom:<slug> with custom env, no profile ---
    daemon
        .cluster(None)
        .upsert_custom_agent(UpsertCustomAgentRequest {
            slug: "env-shell".to_owned(),
            display_name: "Env Shell".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_TERMINAL.into(),
            command: vec!["/bin/sh".to_owned()],
            env: [("CUSTOM_TERM_FLAG".to_owned(), "custom-term-val".to_owned())]
                .into_iter()
                .collect(),
            ..Default::default()
        })
        .await
        .expect("UpsertCustomAgent (env-shell)");
    let env_term = daemon
        .session(None)
        .create_session(CreateSessionRequest {
            provider_id: "custom:env-shell".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_UNSPECIFIED.into(),
            ..Default::default()
        })
        .await
        .expect("CreateSession (custom:env-shell)")
        .into_owned();
    assert_eq!(env_term.transport, AgentTransport::AGENT_TRANSPORT_TERMINAL);
    assert_eq!(env_term.provider_id, "custom:env-shell");
    assert_eq!(env_term.profile_id, "");

    let mut ws_env = ws_connect(&daemon, &env_term.session_id).await;
    let (ok, why) = ws_auth_with_kind(&mut ws_env, "", false, PtyKind::PTY_KIND_TERMINAL).await;
    assert!(ok, "attach to custom:env-shell failed: {why}");
    ws_send(
        &mut ws_env,
        ClientPayload::StdinData(
            b"echo \"FLAG=${CUSTOM_TERM_FLAG:-NONE} TOK=${SORAMUX_SESSION_TOKEN:-NONE}\"\n"
                .to_vec(),
        ),
    )
    .await;
    let out_env = ws_read_until(&mut ws_env, "FLAG=custom-term-val TOK=NONE").await;
    assert!(
        out_env.contains("TOK=NONE"),
        "session token leaked in custom terminal: {out_env}"
    );
    drop(ws_env);

    // Verify redb pty_scrollback has zero bytes stored for standalone Terminal sessions.
    let saved_dir = daemon.stop().await;
    let hot = soramux_storage::HotStore::open(&saved_dir.path().join("data/hot.redb")).unwrap();
    assert!(
        soramux_core::storage::ScrollbackStore::read_scrollback(&hot, &tid)
            .await
            .unwrap()
            .is_none(),
        "PTY_KIND_TERMINAL must never write to redb scrollback"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adr0010_custom_agents_registry_install_and_tier1_restart_persistence() {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use sha2::{Digest as _, Sha256};
    use soramux_core::capability::CapabilityProbeOutcome;
    use soramux_daemon::error::{DaemonError, DaemonResult};
    use soramux_daemon::registry::RegistryHttpFetcher;
    use soramux_proto::v1::{AdapterInstallState, ModelOption, ResolutionSource};
    use soramux_runtime::capability::{CapabilityProbe, CapabilityProbeRequest, ProbeFuture};

    #[derive(Debug)]
    struct CountingProbe {
        calls: AtomicUsize,
    }

    impl CapabilityProbe for CountingProbe {
        fn probe(&self, request: CapabilityProbeRequest) -> ProbeFuture<'_> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let model_id = format!("model-for-{}", request.provider_id);
            Box::pin(async move {
                Ok(CapabilityProbeOutcome {
                    models: vec![ModelOption {
                        id: model_id.clone(),
                        name: model_id.clone(),
                        ..Default::default()
                    }],
                    default_model_id: model_id,
                    supports_live_model_switch: true,
                    source: CapabilitySource::CAPABILITY_SOURCE_ACP_PROBE,
                    ..Default::default()
                })
            })
        }
    }

    #[derive(Debug)]
    struct LocalFixtureFetcher {
        files: HashMap<String, Vec<u8>>,
    }

    impl RegistryHttpFetcher for LocalFixtureFetcher {
        fn fetch_to_file<'a>(
            &'a self,
            url: &'a str,
            dest: &'a Path,
            max_bytes: u64,
        ) -> Pin<Box<dyn Future<Output = DaemonResult<u64>> + Send + 'a>> {
            let payload = self.files.get(url).cloned();
            let dest = dest.to_path_buf();
            let url = url.to_owned();
            Box::pin(async move {
                let bytes = payload.ok_or_else(|| {
                    DaemonError::unavailable(format!("missing fixture URL {url}"))
                })?;
                let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                if len > max_bytes {
                    return Err(DaemonError::precondition("fixture exceeds max_bytes"));
                }
                tokio::fs::write(&dest, &bytes)
                    .await
                    .map_err(|e| DaemonError::Internal(e.to_string()))?;
                Ok(len)
            })
        }
    }

    // Build a tiny fake .tar.gz binary adapter fixture.
    let mut tar_buf = Vec::new();
    {
        let enc = GzEncoder::new(&mut tar_buf, Compression::default());
        let mut tar = tar::Builder::new(enc);
        let script = b"#!/bin/sh\necho acp\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(u64::try_from(script.len()).unwrap());
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "goose", &script[..]).unwrap();
        let enc = tar.into_inner().unwrap();
        enc.finish().unwrap();
    }
    let sha_hex: String = {
        use std::fmt::Write as _;
        Sha256::digest(&tar_buf)
            .iter()
            .fold(String::with_capacity(64), |mut out, b| {
                let _ = write!(out, "{b:02x}");
                out
            })
    };

    let target = soramux_daemon::agent_config::current_registry_target();
    let registry_url = soramux_core::agent::DEFAULT_ACP_REGISTRY_URL;
    let archive_url = "https://fixtures.example.com/goose-1.2.0.tar.gz";
    let registry_json = format!(
        r#"{{
            "version": "1.0.0",
            "agents": [
                {{
                    "id": "goose",
                    "name": "Goose",
                    "version": "1.2.0",
                    "description": "Fixture ACP binary",
                    "distribution": {{
                        "binary": {{
                            "{target}": {{
                                "archive": "{archive_url}",
                                "cmd": "./goose",
                                "args": ["acp"],
                                "sha256": "{sha_hex}"
                            }}
                        }}
                    }}
                }}
            ]
        }}"#
    );

    let mut files = HashMap::new();
    files.insert(registry_url.to_owned(), registry_json.into_bytes());
    files.insert(archive_url.to_owned(), tar_buf);
    let fetcher: Arc<dyn RegistryHttpFetcher> = Arc::new(LocalFixtureFetcher { files });

    // Prepare a temp dir with a real executable Tier 1 override in agents.toml.
    let dir = tempfile::Builder::new().prefix("smux-d").tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let fake_claude = dir.path().join("fake-claude-acp");
    std::fs::write(&fake_claude, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        data_dir.join("agents.toml"),
        format!(
            r#"[providers.claude_code]
acp_command = ["{}"]

[custom_agents.toml-agent]
display_name = "TOML Agent"
transport = "acp"
command = ["{}"]
"#,
            fake_claude.display(),
            fake_claude.display()
        ),
    )
    .unwrap();

    let probe1 = Arc::new(CountingProbe {
        calls: AtomicUsize::new(0),
    });
    let daemon = TestDaemon::start_in_with_probe_and_fetcher(
        dir,
        Arc::clone(&probe1) as Arc<dyn CapabilityProbe>,
        Arc::clone(&fetcher),
        |_| {},
    )
    .await;

    // 1. UpsertCustomAgent creates a catalog row and returns its AgentCapability (fields 19-25).
    let upserted = daemon
        .cluster(None)
        .upsert_custom_agent(UpsertCustomAgentRequest {
            slug: "rpc-agent".to_owned(),
            display_name: "RPC Agent".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
            command: vec![fake_claude.to_string_lossy().into_owned()],
            ..Default::default()
        })
        .await
        .expect("UpsertCustomAgent")
        .into_owned();
    assert_eq!(upserted.provider_id, "custom:rpc-agent");
    assert_eq!(upserted.display_name, "RPC Agent");
    assert!(upserted.acp_available);
    assert_eq!(
        upserted.resolution_source,
        ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE
    );

    // TOML-owned custom slug cannot be overwritten or removed via RPC.
    assert_code(
        daemon
            .cluster(None)
            .remove_custom_agent(RemoveCustomAgentRequest {
                slug: "toml-agent".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::FailedPrecondition,
    );

    // 2. SyncAcpRegistry -> ListAcpRegistry -> InstallAgentAdapter via WatchEvents.
    let synced = daemon
        .cluster(None)
        .sync_acp_registry(Empty::default())
        .await
        .expect("SyncAcpRegistry")
        .into_owned();
    assert_eq!(synced.entries.len(), 1);
    assert_eq!(synced.entries[0].id, "goose");
    assert!(!synced.entries[0].installed);
    assert!(synced.synced_unix_ms > 0);

    let mut events = daemon
        .session(None)
        .watch_events(WatchEventsRequest {
            after_seq: 0,
            ..Default::default()
        })
        .await
        .expect("WatchEvents");

    let installed_resp = daemon
        .cluster(None)
        .install_agent_adapter(InstallAgentAdapterRequest {
            agent_id: "registry:goose".to_owned(),
            ..Default::default()
        })
        .await
        .expect("InstallAgentAdapter")
        .into_owned();
    assert_eq!(installed_resp.job.as_option().unwrap().agent_id, "goose");

    let (done_ev, _) = wait_for(&mut events, |ev| {
        matches!(
            ev.payload.as_ref(),
            Some(Payload::AdapterInstallUpdated(u))
                if u.agent_id == "goose"
                    && u.state == AdapterInstallState::ADAPTER_INSTALL_STATE_COMPLETED
        )
    })
    .await;
    assert!(done_ev.seq > 0);

    let listed_reg = daemon
        .cluster(None)
        .list_acp_registry(ListAcpRegistryRequest {
            query: "goo".to_owned(),
            ..Default::default()
        })
        .await
        .expect("ListAcpRegistry")
        .into_owned();
    assert_eq!(listed_reg.entries.len(), 1);
    assert!(listed_reg.entries[0].installed);
    assert_eq!(listed_reg.entries[0].installed_version, "1.2.0");

    // 3. Seed a Claude profile, refresh its Tier 1 capabilities, restart daemon, and verify
    //    the persisted cache is NOT invalidated on restart (0 re-probes!).
    let prof = daemon
        .account(None)
        .create_account_profile(CreateAccountProfileRequest {
            name: "default".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            ..Default::default()
        })
        .await
        .expect("CreateAccountProfile")
        .into_owned();

    let _ = daemon
        .cluster(None)
        .refresh_agent_capabilities(RefreshAgentCapabilitiesRequest {
            provider_id: "claude_code".to_owned(),
            profile_id: prof.profile_id.clone(),
            force: true,
            ..Default::default()
        })
        .await
        .expect("RefreshAgentCapabilities");

    let _ = wait_for(&mut events, |ev| {
        matches!(
            ev.payload.as_ref(),
            Some(Payload::CapabilityUpdated(c))
                if c.provider_id == "claude_code" && !c.models.is_empty()
        )
    })
    .await;
    assert_eq!(probe1.calls.load(Ordering::SeqCst), 1);

    // Restart daemon on the same data_dir with a fresh CountingProbe.
    drop(events);
    let saved_dir = daemon.stop().await;
    let probe2 = Arc::new(CountingProbe {
        calls: AtomicUsize::new(0),
    });
    let restarted = TestDaemon::start_in_with_probe_and_fetcher(
        saved_dir,
        Arc::clone(&probe2) as Arc<dyn CapabilityProbe>,
        Arc::clone(&fetcher),
        |_| {},
    )
    .await;

    let after_restart = restarted
        .cluster(None)
        .get_profile_capabilities(GetProfileCapabilitiesRequest {
            provider_id: "claude_code".to_owned(),
            profile_id: prof.profile_id.clone(),
            ..Default::default()
        })
        .await
        .expect("GetProfileCapabilities after restart")
        .into_owned();
    assert_eq!(after_restart.agents.len(), 1);
    assert_eq!(after_restart.agents[0].models.len(), 1);
    assert_eq!(
        after_restart.agents[0].models[0].id,
        "model-for-claude_code"
    );
    assert!(!after_restart.agents[0].in_flight);
    assert_eq!(
        probe2.calls.load(Ordering::SeqCst),
        0,
        "restarting with an unchanged Tier 1 override must not invalidate capabilities_cache_v1"
    );

    // Tier 3 registry:goose also survived the restart in SQLite installed_adapters.
    let goose_cap = restarted
        .cluster(None)
        .get_profile_capabilities(GetProfileCapabilitiesRequest {
            provider_id: "registry:goose".to_owned(),
            ..Default::default()
        })
        .await
        .expect("GetProfileCapabilities registry:goose")
        .into_owned();
    assert_eq!(goose_cap.agents.len(), 1);
    assert_eq!(
        goose_cap.agents[0].resolution_source,
        ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE
    );

    restarted.stop().await;
}

/// Uploads, reads, and searches attachments and workspace files through the public RPCs.
#[tokio::test]
async fn attachments_round_trip_and_workspace_search_is_scoped() {
    let daemon = TestDaemon::start().await;
    let repo = git_repo(daemon.dir.path(), "repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(repo.join("src/search-hit.txt"), "needle\n").unwrap();
    std::fs::create_dir_all(repo.join("node_modules/pkg")).unwrap();
    std::fs::write(repo.join("node_modules/pkg/search-hit.txt"), "ignored\n").unwrap();
    std::fs::create_dir_all(repo.join(".git/objects")).unwrap();
    std::fs::write(repo.join(".git/search-hit.txt"), "ignored\n").unwrap();
    let project = daemon
        .workspace(None)
        .register_project(RegisterProjectRequest {
            repo_root: repo.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();

    // Empty payloads are rejected with INVALID_ARGUMENT.
    assert_code(
        daemon
            .session(None)
            .upload_attachment(UploadAttachmentRequest {
                name: "empty.png".to_owned(),
                mime_type: "image/png".to_owned(),
                data: Vec::new(),
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );
    // Oversized payloads are rejected before touching the attachment store.
    let oversized = vec![0u8; soramux_core::attachment::MAX_ATTACHMENT_BYTES + 1];
    assert_code(
        daemon
            .session(None)
            .upload_attachment(UploadAttachmentRequest {
                name: "big.bin".to_owned(),
                mime_type: "application/octet-stream".to_owned(),
                data: oversized,
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );

    // A real PNG signature is sniffed even when the declared MIME lies.
    let png: &[u8] = b"\x89PNG\r\n\x1a\nfake-body";
    let uploaded = daemon
        .session(None)
        .upload_attachment(UploadAttachmentRequest {
            name: "../../escape/photo.png".to_owned(),
            mime_type: "text/plain".to_owned(),
            data: png.to_vec(),
            ..Default::default()
        })
        .await
        .expect("UploadAttachment")
        .into_owned();
    assert!(uploaded.attachment_id.starts_with("att_"));
    assert_eq!(uploaded.name, "photo.png");
    assert_eq!(uploaded.mime_type, "image/png");
    assert_eq!(uploaded.size_bytes, png.len() as u64);
    assert!(uploaded.is_image);
    assert!(uploaded.created_unix_ms > 0);

    let fetched = daemon
        .session(None)
        .get_attachment(GetAttachmentRequest {
            attachment_id: uploaded.attachment_id.clone(),
            ..Default::default()
        })
        .await
        .expect("GetAttachment")
        .into_owned();
    assert_eq!(fetched.data, png);
    let meta = fetched.attachment.as_option().expect("attachment metadata");
    assert_eq!(meta.attachment_id, uploaded.attachment_id);
    assert_eq!(meta.mime_type, "image/png");

    // The payload lives under <data_dir>/attachments and the sanitized name never escaped.
    let stored = daemon.data_dir().join("attachments");
    let entries: Vec<_> = std::fs::read_dir(&stored)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        entries
            .iter()
            .any(|name| name.starts_with(&uploaded.attachment_id)
                && name.to_lowercase().ends_with(".png")),
        "{entries:?}"
    );
    assert!(!daemon.dir.path().join("escape").exists());

    // Unknown and malformed ids are typed errors.
    assert_code(
        daemon
            .session(None)
            .get_attachment(GetAttachmentRequest {
                attachment_id: "att_00000000-0000-7000-8000-000000000000".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::NotFound,
    );
    assert_code(
        daemon
            .session(None)
            .get_attachment(GetAttachmentRequest {
                attachment_id: "../../etc/passwd".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );

    // Project-scoped search skips VCS/build directories and ranks file names first.
    let by_project = daemon
        .workspace(None)
        .search_workspace_files(SearchWorkspaceFilesRequest {
            project_id: project.project_id.clone(),
            query: "search-hit".to_owned(),
            limit: 10,
            ..Default::default()
        })
        .await
        .expect("SearchWorkspaceFiles(project)")
        .into_owned();
    let paths: Vec<&str> = by_project
        .files
        .iter()
        .map(|file| file.relative_path.as_str())
        .collect();
    assert_eq!(paths, ["src/search-hit.txt"]);
    assert_eq!(by_project.files[0].name, "search-hit.txt");
    assert!(!by_project.truncated);
    assert_code(
        daemon
            .workspace(None)
            .search_workspace_files(SearchWorkspaceFilesRequest {
                project_id: String::new(),
                query: "main".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::InvalidArgument,
    );

    // Session-scoped search runs inside the session worktree, not the project root.
    let session = pty_session(&daemon, &project.project_id, true).await;
    std::fs::write(
        Path::new(&session.working_dir).join("worktree-only.rs"),
        "//\n",
    )
    .unwrap();
    let by_session = daemon
        .workspace(None)
        .search_workspace_files(SearchWorkspaceFilesRequest {
            session_id: session.session_id.clone(),
            query: "worktree-only".to_owned(),
            ..Default::default()
        })
        .await
        .expect("SearchWorkspaceFiles(session)")
        .into_owned();
    assert_eq!(by_session.files.len(), 1);
    assert_eq!(by_session.files[0].relative_path, "worktree-only.rs");
    assert!(by_session.files[0].size_bytes > 0);

    // Agent tokens may search their own session; foreign sessions are denied.
    let token = daemon
        .handle()
        .mint_session_token(&session.session_id, Some(&project.project_id));
    daemon
        .workspace(Some(&token))
        .search_workspace_files(SearchWorkspaceFilesRequest {
            query: "main".to_owned(),
            ..Default::default()
        })
        .await
        .expect("agent session-scoped search");
    let other = pty_session(&daemon, "", false).await;
    assert_code(
        daemon
            .workspace(Some(&token))
            .search_workspace_files(SearchWorkspaceFilesRequest {
                session_id: other.session_id.clone(),
                query: "main".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );
    // An agent naming a foreign project alongside its own session is denied too (the
    // session worktree is searched, but the project reference must still be in scope).
    let repo_other = git_repo(daemon.dir.path(), "other-repo");
    let other_project = daemon
        .workspace(None)
        .register_project(RegisterProjectRequest {
            repo_root: repo_other.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_code(
        daemon
            .workspace(Some(&token))
            .search_workspace_files(SearchWorkspaceFilesRequest {
                session_id: session.session_id.clone(),
                project_id: other_project.project_id,
                query: "main".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );

    daemon.stop().await;
}
