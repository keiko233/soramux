//! Container runtime E2E (docs/architecture/runtime-isolation.md):
//!
//! - **Always runs:** the per-session restricted UDS proxy (`<data_dir>/run/<session>.sock`)
//!   serves only agent procedures to the proxy's own session token and is removed on teardown.
//! - **Live rootless Podman:** a real container session (spawn → exec → teardown) and a
//!   daemon-managed `RUNTIME_KIND_PODMAN` session. Skips with a message when no Podman socket
//!   is reachable or the test image is missing. Override with `SORAMUX_TEST_PODMAN_SOCKET`
//!   and `SORAMUX_TEST_OCI_IMAGE` (default `docker.io/library/alpine:latest`; it must already
//!   be pulled — tests never pull).
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "tests panic on unexpected failures"
)]

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use connectrpc::ErrorCode;
use connectrpc::client::ClientConfig;
use soramux_core::proto::RuntimeKind;
use soramux_core::runtime::{RuntimeDriver as _, SpawnSpec};
use soramux_daemon::LocalEndpoint;
use soramux_proto::connect::soramux::v1::{
    AccountServiceClient, ClusterServiceClient, CoordinationServiceClient, SessionServiceClient,
};
use soramux_proto::v1::{
    AgentProvider, AgentTransport, AskHumanRequest, CreateSessionRequest, Empty,
    ListAccountsRequest, ListMessagesRequest, Session, SessionStatus, StopSessionRequest,
};
use soramux_runtime::oci::{
    CONTAINER_AGENT_SOCKET, LABEL_SESSION_ID, OciCacheMounts, OciContainerSpec, OciDriver,
    OciEngine, OciEngineKind, OciMountSpec, OciProcess, OciSocketResolution, OciSocketSource,
    build_container_mounts,
};
use soramux_transport::LocalConnector;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use common::{TestDaemon, assert_code};

fn client_config(token: Option<&str>) -> ClientConfig {
    let config = ClientConfig::new(http::Uri::from_static(
        soramux_transport::LOCAL_HTTP_AUTHORITY,
    ));
    match token {
        Some(token) => config.with_default_header("authorization", format!("Bearer {token}")),
        None => config,
    }
}

fn proxy_connector(path: &Path) -> LocalConnector {
    LocalConnector::new(LocalEndpoint::Unix(path.to_path_buf()))
}

async fn pty_session(daemon: &TestDaemon) -> Session {
    daemon
        .session(None)
        .create_session(CreateSessionRequest {
            title: "pty cat".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
            custom_command: "cat".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
            ..Default::default()
        })
        .await
        .expect("CreateSession (PTY)")
        .into_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn per_session_proxy_serves_only_its_session_token() {
    use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};

    let daemon = TestDaemon::start().await;
    let session = pty_session(&daemon).await;
    let other = pty_session(&daemon).await;
    let sid = session.session_id.clone();

    let proxy = daemon.handle().open_agent_proxy(&sid).await.unwrap();
    let path = proxy.path().to_path_buf();
    assert_eq!(
        path,
        daemon.data_dir().join("run").join(format!("{sid}.sock"))
    );
    let meta = std::fs::symlink_metadata(&path).unwrap();
    assert!(meta.file_type().is_socket());
    assert_eq!(
        meta.permissions().mode() & 0o777,
        0o600,
        "proxy socket is 0600"
    );
    assert_ne!(
        path,
        Path::new(&daemon.endpoint_path()),
        "never the admin socket"
    );

    // A second proxy for the same session cannot steal the socket.
    assert!(daemon.handle().open_agent_proxy(&sid).await.is_err());

    let token = daemon.handle().mint_session_token(&sid, None);
    let foreign = daemon.handle().mint_session_token(&other.session_id, None);
    let coordination =
        |t: Option<&str>| CoordinationServiceClient::new(proxy_connector(&path), client_config(t));

    // Allowed: CoordinationService with the proxy's own session token.
    let ask = coordination(Some(&token))
        .ask_human(AskHumanRequest {
            question: "may I run the migration?".to_owned(),
            ..Default::default()
        })
        .await
        .expect("AskHuman through the proxy")
        .into_owned();
    assert_eq!(ask.session_id, sid, "session is pinned from the token");
    coordination(Some(&token))
        .list_messages(ListMessagesRequest::default())
        .await
        .expect("ListMessages through the proxy");

    // No token: there is no operator mode on the proxy socket.
    assert_code(
        coordination(None)
            .list_messages(ListMessagesRequest::default())
            .await,
        ErrorCode::Unauthenticated,
    );
    assert_code(
        ClusterServiceClient::new(proxy_connector(&path), client_config(None))
            .get_cluster_info(Empty::default())
            .await,
        ErrorCode::Unauthenticated,
    );
    // Forged token.
    assert_code(
        coordination(Some("not-a-token"))
            .list_messages(ListMessagesRequest::default())
            .await,
        ErrorCode::Unauthenticated,
    );
    // Admin RPCs with a valid token.
    assert_code(
        ClusterServiceClient::new(proxy_connector(&path), client_config(Some(&token)))
            .get_cluster_info(Empty::default())
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        AccountServiceClient::new(proxy_connector(&path), client_config(Some(&token)))
            .list_accounts(ListAccountsRequest::default())
            .await,
        ErrorCode::PermissionDenied,
    );
    assert_code(
        SessionServiceClient::new(proxy_connector(&path), client_config(Some(&token)))
            .stop_session(StopSessionRequest {
                session_id: sid.clone(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );
    // Another session's (valid) token, even for an allowed procedure.
    assert_code(
        coordination(Some(&foreign))
            .ask_human(AskHumanRequest {
                question: "hijack?".to_owned(),
                ..Default::default()
            })
            .await,
        ErrorCode::PermissionDenied,
    );

    // Teardown unlinks the socket.
    proxy.shutdown().await;
    assert!(!path.exists(), "proxy socket removed on teardown");
    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// Live rootless Podman
// ---------------------------------------------------------------------------

fn test_image() -> String {
    std::env::var("SORAMUX_TEST_OCI_IMAGE")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "docker.io/library/alpine:latest".to_owned())
}

/// A reachable rootless Podman engine plus a present test image, or a skip reason.
async fn podman_or_skip() -> Result<(OciEngine, String), String> {
    let engine = if let Some(socket) = std::env::var("SORAMUX_TEST_PODMAN_SOCKET")
        .ok()
        .filter(|v| !v.is_empty())
    {
        OciDriver::connect_socket(&socket, OciEngineKind::Podman)
            .await
            .map_err(|e| format!("SORAMUX_TEST_PODMAN_SOCKET `{socket}` unreachable: {e}"))?
    } else {
        OciDriver::detect_podman().await.ok_or_else(|| {
            "no rootless Podman socket is reachable ($XDG_RUNTIME_DIR/podman/podman.sock); \
             start one with `systemctl --user start podman.socket`"
                .to_owned()
        })?
    };
    if engine.kind() != OciEngineKind::Podman {
        return Err(format!("`{}` is not a Podman engine", engine.address()));
    }
    let image = test_image();
    if !engine.has_image(&image).await.map_err(|e| e.to_string())? {
        return Err(format!(
            "image `{image}` is not present; run `podman pull {image}` (tests never pull)"
        ));
    }
    Ok((engine, image))
}

fn sh(script: &str, cwd: &Path) -> SpawnSpec {
    SpawnSpec {
        argv: vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()],
        cwd: cwd.to_path_buf(),
        env: BTreeMap::from([("SORAMUX_PROBE".to_owned(), "1".to_owned())]),
        transport: AgentTransport::AGENT_TRANSPORT_ACP,
        pty_size: (80, 24),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[expect(
    clippy::too_many_lines,
    reason = "one linear spawn → exec → teardown scenario"
)]
async fn live_rootless_podman_container_lifecycle() {
    let (engine, image) = match podman_or_skip().await {
        Ok(found) => found,
        Err(reason) => {
            eprintln!("SKIP live_rootless_podman_container_lifecycle: {reason}");
            return;
        }
    };

    // A real per-session proxy to mount at /run/soramux/agent.sock.
    let daemon = TestDaemon::start().await;
    let session_id = "0190c0de-0000-7000-8000-00000000c0de";
    let proxy = daemon.handle().open_agent_proxy(session_id).await.unwrap();

    let root = daemon.dir.path().canonicalize().unwrap();
    let worktree = root.join("repo/.worktree/live");
    let profile = root.join("data/profiles/live");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(worktree.join("hello.txt"), "from the host\n").unwrap();
    std::fs::write(profile.join(".credentials.json"), "{}").unwrap();

    let mounts = build_container_mounts(&OciMountSpec {
        provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
        worktree_path: worktree.clone(),
        common_git_dir: None,
        profile_dir: Some(profile.clone()),
        proxy_socket: proxy.path().to_path_buf(),
        caches: OciCacheMounts::default(),
        admin_socket: Some(daemon.endpoint_path().into()),
        host_home: std::env::var_os("HOME").map(Into::into),
    })
    .unwrap();
    let mut spec = OciContainerSpec::new(
        image,
        format!("soramux-test-{}", std::process::id()),
        mounts,
    );
    spec.labels
        .insert(LABEL_SESSION_ID.to_owned(), session_id.to_owned());
    spec.stop_timeout = Duration::from_secs(1);
    let driver = OciDriver::new(engine.clone(), spec);

    // ACP-style attached stdio: a `cat` agent echoes stdin.
    let mut agent = match driver.spawn_agent(sh("cat", &worktree)).await.unwrap() {
        OciProcess::Acp(p) => p,
        other => panic!("expected an ACP process, got {other:?}"),
    };
    let container = agent.container.clone();
    let mut stdin = agent.stdin.take().unwrap();
    let mut stdout = agent.stdout.take().unwrap();
    stdin.write_all(b"ping over attach\n").await.unwrap();
    stdin.flush().await.unwrap();
    let mut buf = vec![0u8; 64];
    let n = tokio::time::timeout(Duration::from_secs(20), stdout.read(&mut buf))
        .await
        .expect("echo timed out")
        .unwrap();
    assert_eq!(&buf[..n], b"ping over attach\n");

    // Helpers run in the same container, cwd mapped to /workspace.
    let out = driver
        .run_helper_bounded(
            sh(
                "pwd; cat hello.txt; test -S /run/soramux/agent.sock && echo proxy-ok; \
                 test -f /home/agent/.claude/.credentials.json && echo profile-ok; \
                 test -e /run/user/1000/soramux.sock || echo no-admin; echo $SORAMUX_PROBE",
                &worktree,
            ),
            Duration::from_secs(30),
            4096,
        )
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.exit_code,
        0,
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        text.lines().collect::<Vec<_>>(),
        vec![
            "/workspace",
            "from the host",
            "proxy-ok",
            "profile-ok",
            "no-admin",
            "1"
        ],
    );
    assert!(CONTAINER_AGENT_SOCKET.starts_with("/run/soramux/"));

    // Writes from the container land in the host worktree.
    let out = driver
        .run_helper_bounded(
            sh("echo made-in-container > out.txt", &worktree),
            Duration::from_secs(30),
            1024,
        )
        .await
        .unwrap();
    assert_eq!(out.exit_code, 0);
    assert_eq!(
        std::fs::read_to_string(worktree.join("out.txt")).unwrap(),
        "made-in-container\n"
    );

    // Teardown removes the container and is idempotent.
    driver.teardown(OciProcess::Acp(agent)).await.unwrap();
    assert!(
        engine
            .client()
            .inspect_container(container.id(), None)
            .await
            .is_err(),
        "container removed"
    );
    container.remove().await.unwrap();

    proxy.shutdown().await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_rootless_podman_daemon_session() {
    let (engine, image) = match podman_or_skip().await {
        Ok(found) => found,
        Err(reason) => {
            eprintln!("SKIP live_rootless_podman_daemon_session: {reason}");
            return;
        }
    };
    let socket = engine.address().to_owned();
    let daemon = TestDaemon::start_with(|config| {
        config.oci.engine.socket = Some(OciSocketResolution {
            engine: OciEngineKind::Podman,
            address: socket,
            source: OciSocketSource::Explicit,
        });
        config.oci.default_image = Some(image);
    })
    .await;

    let info = daemon
        .cluster(None)
        .get_cluster_info(Empty::default())
        .await
        .unwrap()
        .into_owned();
    assert!(
        info.available_runtimes
            .iter()
            .any(|r| *r == RuntimeKind::RUNTIME_KIND_PODMAN),
        "{:?}",
        info.available_runtimes
    );

    let session = daemon
        .session(None)
        .create_session(CreateSessionRequest {
            title: "podman sh".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM.into(),
            custom_command: "sh".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_PTY.into(),
            runtime_kind: RuntimeKind::RUNTIME_KIND_PODMAN.into(),
            ..Default::default()
        })
        .await
        .expect("CreateSession (PODMAN)")
        .into_owned();
    assert_eq!(session.status, SessionStatus::SESSION_STATUS_RUNNING);
    assert_eq!(session.runtime_kind, RuntimeKind::RUNTIME_KIND_PODMAN);
    let sid = session.session_id.clone();
    let proxy_path = daemon.data_dir().join("run").join(format!("{sid}.sock"));
    assert!(proxy_path.exists(), "per-session proxy is up");

    // Exactly one labelled container, with no admin-socket or home mounts.
    let containers = find_session_containers(&engine, &sid).await;
    assert_eq!(containers.len(), 1, "{containers:?}");
    let inspect = engine
        .client()
        .inspect_container(&containers[0], None)
        .await
        .unwrap();
    let mounts = inspect.mounts.unwrap_or_default();
    let targets: Vec<String> = mounts
        .iter()
        .filter_map(|m| m.destination.clone())
        .collect();
    assert!(targets.iter().any(|t| t == "/workspace"), "{targets:?}");
    assert!(
        targets.iter().any(|t| t == CONTAINER_AGENT_SOCKET),
        "{targets:?}"
    );
    let admin = daemon.endpoint_path();
    let home = std::env::var("HOME").unwrap_or_default();
    for m in &mounts {
        let source = m.source.clone().unwrap_or_default();
        assert_ne!(source, admin, "admin socket mounted");
        assert_ne!(source, home, "home mounted");
    }

    // Stop tears down both the container and the proxy socket.
    daemon
        .session(None)
        .stop_session(StopSessionRequest {
            session_id: sid.clone(),
            force_kill: true,
            ..Default::default()
        })
        .await
        .expect("StopSession");
    let left = find_session_containers(&engine, &sid).await;
    assert!(left.is_empty(), "containers left behind: {left:?}");
    assert!(!proxy_path.exists(), "proxy socket removed on stop");
    daemon.stop().await;
}

async fn find_session_containers(engine: &OciEngine, session_id: &str) -> Vec<String> {
    engine
        .containers_with_label(LABEL_SESSION_ID, session_id)
        .await
        .unwrap()
}
