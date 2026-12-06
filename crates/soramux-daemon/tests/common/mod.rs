//! Shared helpers for the daemon E2E tests: a real `DaemonHandle` in a temp dir, generated
//! ConnectRPC clients over the zero-port local connector, and a temp git repository.
#![allow(
    dead_code,
    reason = "each integration test binary uses a different subset of the helpers"
)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers panic on setup failure"
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use connectrpc::client::{ClientConfig, ClientTransport, ServerStream};
use connectrpc::{ConnectError, ErrorCode};
use soramux_daemon::registry::RegistryHttpFetcher;
use soramux_daemon::{DaemonConfig, DaemonHandle, LocalEndpoint};
use soramux_proto::connect::soramux::v1::{
    AccountServiceClient, ClusterServiceClient, CoordinationServiceClient, SessionServiceClient,
    WorkspaceServiceClient,
};
use soramux_proto::v1::__buffa::view::DaemonEventView;
use soramux_proto::v1::{DaemonEvent, Empty};
use soramux_runtime::capability::CapabilityProbe;
use soramux_transport::LocalConnector;
use tempfile::TempDir;

/// Default per-event wait.
pub const EVENT_TIMEOUT: Duration = Duration::from_secs(30);

/// `WatchEvents` client stream over the local connector.
pub type EventStream =
    ServerStream<<LocalConnector as ClientTransport>::ResponseBody, DaemonEventView<'static>>;

/// A daemon running in a temp dir on a temp UDS.
pub struct TestDaemon {
    pub dir: TempDir,
    pub endpoint: LocalEndpoint,
    handle: Option<DaemonHandle>,
}

impl TestDaemon {
    pub async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    pub async fn start_with(tweak: impl FnOnce(&mut DaemonConfig)) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("smux")
            .tempdir()
            .expect("temp dir");
        Self::start_in(dir, tweak).await
    }

    /// Starts a daemon whose host home is a directory inside its own temp dir, so host-scope
    /// integration tests never touch the real `$HOME`.
    pub async fn start_with_test_home(tweak: impl FnOnce(&mut DaemonConfig)) -> (Self, PathBuf) {
        let dir = tempfile::Builder::new()
            .prefix("smux")
            .tempdir()
            .expect("temp dir");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).expect("test home");
        let home_for_config = home.clone();
        let daemon = Self::start_in(dir, |config| {
            config.home_dir = Some(home_for_config);
            tweak(config);
        })
        .await;
        (daemon, home)
    }

    /// Starts a daemon whose data dir lives in `dir` (reused across restarts).
    pub async fn start_in(dir: TempDir, tweak: impl FnOnce(&mut DaemonConfig)) -> Self {
        let endpoint = LocalEndpoint::Unix(dir.path().join("d.sock"));
        let mut config = DaemonConfig::new(dir.path().join("data"), endpoint.clone());
        config.agent_start_timeout = Duration::from_secs(30);
        config.shutdown_grace = Duration::from_secs(5);
        config.auto_import_local_providers = false;
        tweak(&mut config);
        let handle = DaemonHandle::spawn(config).await.expect("daemon starts");
        Self {
            dir,
            endpoint,
            handle: Some(handle),
        }
    }

    /// Starts a daemon in `dir` with an explicit [`CapabilityProbe`] and [`RegistryHttpFetcher`].
    pub async fn start_in_with_probe_and_fetcher(
        dir: TempDir,
        probe: Arc<dyn CapabilityProbe>,
        fetcher: Arc<dyn RegistryHttpFetcher>,
        tweak: impl FnOnce(&mut DaemonConfig),
    ) -> Self {
        let endpoint = LocalEndpoint::Unix(dir.path().join("d.sock"));
        let mut config = DaemonConfig::new(dir.path().join("data"), endpoint.clone());
        config.agent_start_timeout = Duration::from_secs(30);
        config.shutdown_grace = Duration::from_secs(5);
        config.auto_import_local_providers = false;
        tweak(&mut config);
        let handle = DaemonHandle::spawn_with_capability_probe_and_fetcher(config, probe, fetcher)
            .await
            .expect("daemon starts");
        Self {
            dir,
            endpoint,
            handle: Some(handle),
        }
    }

    pub fn handle(&self) -> &DaemonHandle {
        self.handle.as_ref().expect("daemon running")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    /// The admin UDS path as a string.
    pub fn endpoint_path(&self) -> String {
        self.endpoint.display()
    }

    fn config(token: Option<&str>) -> ClientConfig {
        let config = ClientConfig::new(http::Uri::from_static(
            soramux_transport::LOCAL_HTTP_AUTHORITY,
        ));
        match token {
            Some(token) => config.with_default_header("authorization", format!("Bearer {token}")),
            None => config,
        }
    }

    fn connector(&self) -> LocalConnector {
        LocalConnector::new(self.endpoint.clone())
    }

    pub fn cluster(&self, token: Option<&str>) -> ClusterServiceClient<LocalConnector> {
        ClusterServiceClient::new(self.connector(), Self::config(token))
    }

    pub fn account(&self, token: Option<&str>) -> AccountServiceClient<LocalConnector> {
        AccountServiceClient::new(self.connector(), Self::config(token))
    }

    pub fn session(&self, token: Option<&str>) -> SessionServiceClient<LocalConnector> {
        SessionServiceClient::new(self.connector(), Self::config(token))
    }

    pub fn coordination(&self, token: Option<&str>) -> CoordinationServiceClient<LocalConnector> {
        CoordinationServiceClient::new(self.connector(), Self::config(token))
    }

    pub fn workspace(&self, token: Option<&str>) -> WorkspaceServiceClient<LocalConnector> {
        WorkspaceServiceClient::new(self.connector(), Self::config(token))
    }

    pub async fn latest_seq(&self) -> u64 {
        self.cluster(None)
            .get_cluster_info(Empty::default())
            .await
            .expect("GetClusterInfo")
            .into_owned()
            .latest_event_seq
    }

    /// Graceful shutdown; returns the temp dir so a test can restart on the same data.
    pub async fn stop(mut self) -> TempDir {
        if let Some(handle) = self.handle.take() {
            handle.shutdown().await.expect("graceful shutdown");
        }
        self.dir
    }
}

/// Reads the next `WatchEvents` event (panics on timeout, error or end of stream).
pub async fn next_event(stream: &mut EventStream) -> DaemonEvent {
    let message = tokio::time::timeout(EVENT_TIMEOUT, stream.message::<DaemonEvent>())
        .await
        .expect("event timed out")
        .expect("event stream error")
        .expect("event stream ended");
    message.to_owned_message()
}

/// Reads events until `pred` matches; returns `(matched, skipped)`.
pub async fn wait_for(
    stream: &mut EventStream,
    mut pred: impl FnMut(&DaemonEvent) -> bool,
) -> (DaemonEvent, Vec<DaemonEvent>) {
    let mut skipped = Vec::new();
    loop {
        let event = next_event(stream).await;
        if pred(&event) {
            return (event, skipped);
        }
        skipped.push(event);
    }
}

/// Asserts that `result` failed with `code`.
#[track_caller]
pub fn assert_code<T: std::fmt::Debug>(result: Result<T, ConnectError>, code: ErrorCode) {
    match result {
        Ok(value) => panic!("expected {code:?}, got Ok({value:?})"),
        Err(error) => assert_eq!(error.code, code, "unexpected error: {error}"),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "soramux-test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "soramux-test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

/// Creates a git repository with one commit under `parent/<name>`.
pub fn git_repo(parent: &Path, name: &str) -> PathBuf {
    let repo = parent.join(name);
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "# test repo\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    repo.canonicalize().unwrap()
}

/// `git status --porcelain` output of `repo`.
pub fn git_status(repo: &Path) -> String {
    let out = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(repo)
        .output()
        .expect("git status");
    String::from_utf8_lossy(&out.stdout).into_owned()
}
