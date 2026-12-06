//! Shared, immutable daemon context and actor-lookup helpers.
//!
//! Mutable orchestration state lives in actors (docs/architecture/actor-supervision.md); this
//! context only holds handles that are internally synchronized (the SQLite pool, the redb
//! database, the token key) plus configuration. Actors are looked up by a per-daemon
//! namespaced name in ractor's registry, so a child restarted by `RootSupervisor` is found
//! again without anyone holding a stale `ActorRef`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ractor::rpc::CallResult;
use ractor::{ActorRef, Message, RpcReplyPort};
use soramux_core::agent::AgentCatalog;
use soramux_core::auth::SessionTokenClaims;
use soramux_core::proto::__buffa::oneof::daemon_event::Payload;
use soramux_core::proto::ClusterRef;
use soramux_core::proto::RuntimeKind;
use soramux_runtime::apple_container::AppleContainerDriver;
use soramux_runtime::host::HostDriver;
use soramux_runtime::oci::{OciConfig, OciDriver, OciEngine, OciEngineKind};
use soramux_runtime::wsl::WslDriver;
use soramux_storage::{HotStore, SqliteStore};
use soramux_transport::{
    LocalEndpoint, PeerIdentity, PeerPqPolicy, SessionTokenAuthority, WebToken,
};
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::actors::account::AccountQuotaMsg;
use crate::actors::capability::CapabilityRegistryMsg;
use crate::actors::catalog::AgentCatalogMsg;
use crate::actors::coordination::CoordinationMsg;
use crate::actors::event_bus::EventBusMsg;
use crate::actors::peer::PeerRegistryMsg;
use crate::actors::session_supervisor::SessionSupervisorMsg;
use crate::actors::usage::UsageScannerMsg;
use crate::actors::worktree::WorktreeMsg;
use crate::adapter_installer::AdapterInstaller;
use crate::error::{DaemonError, DaemonResult};

/// Default timeout for request/reply calls into actors.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Shared handle to the daemon context.
pub type SharedCtx = Arc<Ctx>;

/// Daemon tunables derived from [`crate::DaemonConfig`].
#[derive(Debug, Clone)]
pub struct Tunables {
    /// Lifetime of scoped agent session tokens.
    pub session_token_ttl: Duration,
    /// Deadline for spawning an agent and completing the ACP handshake.
    pub agent_start_timeout: Duration,
    /// `soramux` binary injected as the `soramux mcp` server into ACP sessions.
    pub mcp_command: Option<PathBuf>,
    /// Grace period for each shutdown phase.
    pub shutdown_grace: Duration,
}

/// Container runtime (`OciDriver`) settings (docs/architecture/runtime-isolation.md).
#[derive(Debug, Clone, Default)]
pub struct OciSettings {
    /// Image for Podman/Docker sessions that do not set `container_image`. The image must
    /// already be present on the engine (soramuxd never pulls).
    pub default_image: Option<String>,
    /// Engine selection (explicit socket, or rootless-Podman-first discovery).
    pub engine: OciConfig,
    /// Shared `sccache` dir, mounted for projects with `share_rust_build_cache`.
    pub sccache_dir: Option<PathBuf>,
    /// Shared pnpm store, mounted into every container session when it exists.
    pub pnpm_store_dir: Option<PathBuf>,
    /// `soramux` command *inside the image* injected as the ACP `soramux mcp` server
    /// (`None`: no MCP server for container sessions).
    pub mcp_command: Option<String>,
    /// Container network mode (`None`: engine default).
    pub network_mode: Option<String>,
}

/// A pairing token accepted on incoming `RegisterPeer` (never logged; `Debug` is redacted).
#[derive(Clone)]
pub struct PairingToken(String);

impl PairingToken {
    /// Wraps the configured token text.
    #[must_use]
    pub fn new(token: String) -> Self {
        Self(token)
    }

    /// Constant-time comparison against a presented token.
    #[must_use]
    pub fn verify(&self, candidate: &str) -> bool {
        use subtle::ConstantTimeEq as _;
        self.0.as_bytes().ct_eq(candidate.as_bytes()).into()
    }
}

impl std::fmt::Debug for PairingToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairingToken(<redacted>)")
    }
}

/// Federation settings (docs/architecture/multi-cluster-mesh.md).
#[derive(Debug, Clone)]
pub struct Federation {
    /// This daemon's persisted Ed25519 identity.
    pub identity: Arc<PeerIdentity>,
    /// Advertised `https://` endpoint of the peer listener (`None`: outbound-only).
    pub advertise_url: Option<String>,
    /// Token a peer must present on incoming `RegisterPeer` (`None`: only already-paired keys
    /// may re-register).
    pub pairing_token: Option<PairingToken>,
    /// Federation mTLS key-exchange policy for outbound peer clients (ADR 0013).
    pub pq_policy: PeerPqPolicy,
    /// Interval of the `ClusterService.Ping` health prober.
    pub probe_interval: Duration,
}

/// Immutable, shared daemon context.
pub struct Ctx {
    /// Registry namespace unique to this daemon instance.
    pub ns: String,
    /// This cluster's identity.
    pub cluster: ClusterRef,
    /// Root data directory (`soramux.db`, `hot.redb`, `profiles/`, `scratch/`).
    pub data_dir: PathBuf,
    /// Canonical host directories accessible to `WorkspaceService.BrowseHostDirectory`.
    /// Empty disables host directory browsing (fail-closed).
    pub browse_roots: Vec<PathBuf>,
    /// Canonical user home directory, if determinable, used to resolve `~` in
    /// `BrowseHostDirectory`.
    pub home_dir: Option<PathBuf>,
    /// The local IPC endpoint the daemon serves.
    pub endpoint: LocalEndpoint,
    /// Relational store.
    pub sqlite: SqliteStore,
    /// Hot store (events ring, scrollback, quota cache).
    pub hot: HotStore,
    /// Scoped agent token authority.
    pub tokens: SessionTokenAuthority,
    /// Loopback bearer token of the `--web` bridge (`None` in zero-port mode). Grants
    /// operator access over the bridge; never logged (`Debug` redacts it).
    pub web_token: Option<WebToken>,
    /// When `true` (`--web-no-auth`, local development only), unauthenticated loopback requests
    /// on the `--web` bridge are treated as operator requests. Host/Origin checks still apply.
    pub web_no_auth: bool,
    /// Phase 1 runtime driver.
    pub driver: HostDriver,
    /// Container runtime settings.
    pub oci: OciSettings,
    /// Cancelled when shutdown begins: ends `WatchEvents` streams, `/ws/pty` sockets and
    /// blocking `AskHuman` waits so the listener can drain.
    pub shutdown: CancellationToken,
    /// Tunables.
    pub tunables: Tunables,
    /// Federation identity and settings.
    pub federation: Federation,
    /// Lock-free receiver for immutable [`AgentCatalog`] snapshots published by
    /// `AgentCatalogActor` (ADR 0010 §3.2).
    pub catalog_rx: watch::Receiver<Arc<AgentCatalog>>,
    /// Async ACP Registry sync & Tier 3 adapter installer (ADR 0010 §4.2).
    pub adapter_installer: Arc<AdapterInstaller>,
    /// Per-`profile_id` serialization of profile filesystem mutations — home sync, managed-skill
    /// materialization and `ApplyProviderIntegration` (ADR 0015 §5.2).
    pub(crate) profile_fs_locks: Mutex<std::collections::HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl std::fmt::Debug for Ctx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ctx")
            .field("ns", &self.ns)
            .field("cluster_id", &self.cluster.cluster_id)
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

/// Root-level actors, addressable by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActorKind {
    /// `RootSupervisor`.
    Root,
    /// `EventBusActor`.
    EventBus,
    /// `PeerRegistryActor`.
    PeerRegistry,
    /// `AccountQuotaActor`.
    AccountQuota,
    /// `AgentCatalogActor`.
    AgentCatalog,
    /// `CapabilityRegistryActor`.
    CapabilityRegistry,
    /// `UsageScannerActor`.
    UsageScanner,
    /// `WorktreeManagerActor`.
    Worktree,
    /// `CoordinationActor`.
    Coordination,
    /// `SessionSupervisor`.
    SessionSupervisor,
}

impl ActorKind {
    /// Every root child, in start-up order (`AgentCatalog` precedes `CapabilityRegistry`,
    /// ADR 0010 §3.2).
    pub const CHILDREN: [Self; 9] = [
        Self::EventBus,
        Self::PeerRegistry,
        Self::AccountQuota,
        Self::AgentCatalog,
        Self::CapabilityRegistry,
        Self::UsageScanner,
        Self::Worktree,
        Self::Coordination,
        Self::SessionSupervisor,
    ];

    /// Stable suffix used in the registry name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::EventBus => "event-bus",
            Self::PeerRegistry => "peer-registry",
            Self::AccountQuota => "account-quota",
            Self::AgentCatalog => "agent-catalog",
            Self::CapabilityRegistry => "capability-registry",
            Self::UsageScanner => "usage-scanner",
            Self::Worktree => "worktree-manager",
            Self::Coordination => "coordination",
            Self::SessionSupervisor => "session-supervisor",
        }
    }
}

impl Ctx {
    /// Returns the per-`profile_id` filesystem lock (ADR 0015 §5.2). Callers hold the guard for
    /// the whole read-modify-write window of a profile directory; the map only grows with the
    /// number of distinct profiles the daemon has touched.
    #[must_use]
    pub fn profile_fs_lock(&self, profile_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self
            .profile_fs_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            locks
                .entry(profile_id.to_owned())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    /// Registry name of `kind` within this daemon instance.
    #[must_use]
    pub fn actor_name(&self, kind: ActorKind) -> String {
        format!("soramuxd/{}/{}", self.ns, kind.as_str())
    }

    /// Resolves a root-level actor, or `unavailable` while it is (re)starting or stopped.
    fn lookup<M: Message>(&self, kind: ActorKind) -> DaemonResult<ActorRef<M>> {
        ActorRef::<M>::where_is(self.actor_name(kind))
            .ok_or_else(|| DaemonError::unavailable(format!("{} is not running", kind.as_str())))
    }

    /// `EventBusActor`.
    pub fn event_bus(&self) -> DaemonResult<ActorRef<EventBusMsg>> {
        self.lookup(ActorKind::EventBus)
    }

    /// `PeerRegistryActor`.
    pub fn peers(&self) -> DaemonResult<ActorRef<PeerRegistryMsg>> {
        self.lookup(ActorKind::PeerRegistry)
    }

    /// `AccountQuotaActor`.
    pub fn accounts(&self) -> DaemonResult<ActorRef<AccountQuotaMsg>> {
        self.lookup(ActorKind::AccountQuota)
    }

    /// `AgentCatalogActor`.
    pub fn agent_catalog(&self) -> DaemonResult<ActorRef<AgentCatalogMsg>> {
        self.lookup(ActorKind::AgentCatalog)
    }

    /// Lock-free snapshot of the current [`AgentCatalog`] (ADR 0010 §3.2).
    #[must_use]
    pub fn catalog(&self) -> Arc<AgentCatalog> {
        self.catalog_rx.borrow().clone()
    }

    /// Returns a cloned watch receiver to observe future [`AgentCatalog`] updates.
    #[must_use]
    pub fn subscribe_catalog(&self) -> watch::Receiver<Arc<AgentCatalog>> {
        self.catalog_rx.clone()
    }

    /// `CapabilityRegistryActor`.
    pub fn capabilities(&self) -> DaemonResult<ActorRef<CapabilityRegistryMsg>> {
        self.lookup(ActorKind::CapabilityRegistry)
    }

    /// `UsageScannerActor`.
    pub fn usage(&self) -> DaemonResult<ActorRef<UsageScannerMsg>> {
        self.lookup(ActorKind::UsageScanner)
    }

    /// `WorktreeManagerActor`.
    pub fn worktrees(&self) -> DaemonResult<ActorRef<WorktreeMsg>> {
        self.lookup(ActorKind::Worktree)
    }

    /// `CoordinationActor`.
    pub fn coordination(&self) -> DaemonResult<ActorRef<CoordinationMsg>> {
        self.lookup(ActorKind::Coordination)
    }

    /// `SessionSupervisor`.
    pub fn sessions(&self) -> DaemonResult<ActorRef<SessionSupervisorMsg>> {
        self.lookup(ActorKind::SessionSupervisor)
    }

    /// Fire-and-forget publication through `EventBusActor`. Messages from one sender keep
    /// their order in the bus mailbox, so per-publisher ordering is preserved.
    pub fn publish(&self, payload: Payload) {
        match self.event_bus() {
            Ok(bus) => {
                if bus
                    .send_message(EventBusMsg::Publish {
                        payload,
                        reply: None,
                    })
                    .is_err()
                {
                    tracing::warn!("event bus mailbox closed; event dropped");
                }
            }
            Err(error) => tracing::warn!(%error, "event dropped"),
        }
    }

    /// Mints a scoped agent token for `session_id` (never logged, never persisted).
    #[must_use]
    pub fn mint_token(&self, session_id: &str, project_id: Option<&str>) -> String {
        let ttl_ms = i64::try_from(self.tunables.session_token_ttl.as_millis()).unwrap_or(i64::MAX);
        self.tokens.mint(&SessionTokenClaims {
            cluster_id: self.cluster.cluster_id.clone(),
            session_id: session_id.to_owned(),
            project_id: project_id.filter(|p| !p.is_empty()).map(str::to_owned),
            expires_unix_ms: now_ms().saturating_add(ttl_ms),
        })
    }

    /// Whether `token` is the `--web` bridge's loopback bearer token (constant time).
    #[must_use]
    pub fn is_web_token(&self, token: &str) -> bool {
        self.web_token.as_ref().is_some_and(|t| t.verify(token))
    }

    /// Connects to the engine serving `kind` (`RUNTIME_KIND_PODMAN` / `_DOCKER`).
    ///
    /// # Errors
    /// `failed_precondition` if `kind` is not an OCI runtime or no such engine is reachable.
    pub async fn oci_engine(&self, kind: RuntimeKind) -> DaemonResult<OciEngine> {
        let Some(engine_kind) = OciEngineKind::from_runtime_kind(kind) else {
            return Err(DaemonError::precondition(format!(
                "{kind:?} is not a container runtime"
            )));
        };
        let engine = if self.oci.engine.socket.is_some() {
            OciDriver::detect(&self.oci.engine).await
        } else {
            match engine_kind {
                OciEngineKind::Podman => OciDriver::detect_podman().await,
                OciEngineKind::Docker => OciDriver::detect_docker().await,
            }
        };
        match engine {
            Some(engine) if engine.kind() == engine_kind => Ok(engine),
            Some(engine) => Err(DaemonError::precondition(format!(
                "the configured OCI socket `{}` is served by {}, not {}",
                engine.address(),
                engine.kind().as_str(),
                engine_kind.as_str()
            ))),
            None => Err(DaemonError::precondition(format!(
                "runtime {kind:?} is not available: no reachable {} socket",
                engine_kind.as_str()
            ))),
        }
    }

    /// Container runtimes whose engine answers right now (bounded probe).
    pub async fn available_oci_runtimes(&self) -> Vec<RuntimeKind> {
        const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
        let probe = |kind| async move {
            tokio::time::timeout(PROBE_TIMEOUT, self.oci_engine(kind))
                .await
                .ok()
                .and_then(Result::ok)
                .map(|_| kind)
        };
        let (podman, docker) = tokio::join!(
            probe(RuntimeKind::RUNTIME_KIND_PODMAN),
            probe(RuntimeKind::RUNTIME_KIND_DOCKER)
        );
        podman.into_iter().chain(docker).collect()
    }

    /// Platform-native runtimes whose CLI/service answers right now.
    pub async fn available_platform_runtimes(&self) -> Vec<RuntimeKind> {
        let (apple, wsl) = tokio::join!(AppleContainerDriver::detect(), WslDriver::detect());
        apple
            .map(|_| RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER)
            .into_iter()
            .chain(wsl.map(|_| RuntimeKind::RUNTIME_KIND_WSL))
            .collect()
    }

    /// Whether `cluster_id` (header / query value) addresses this daemon: empty, `"local"`, its
    /// configured cluster id, or its Ed25519 fingerprint.
    #[must_use]
    pub fn is_local_cluster(&self, cluster_id: &str) -> bool {
        cluster_id.is_empty()
            || cluster_id == soramux_core::ids::ClusterId::LOCAL
            || cluster_id == self.cluster.cluster_id
            || cluster_id == self.federation.identity.fingerprint()
    }

    /// The id this daemon presents to peers (`x-soramux-peer-id`): its cluster id, or its
    /// fingerprint while it is still `"local"`.
    #[must_use]
    pub fn peer_id(&self) -> String {
        if self.cluster.cluster_id == soramux_core::ids::ClusterId::LOCAL {
            self.federation.identity.fingerprint()
        } else {
            self.cluster.cluster_id.clone()
        }
    }
}

/// Current wall-clock time in Unix milliseconds (`jiff`; `SystemTime` is banned).
#[must_use]
pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Request/reply call into an actor whose reply is a [`DaemonResult`]. `None` uses
/// [`CALL_TIMEOUT`].
///
/// # Errors
/// The actor's own error, or `unavailable` if the mailbox is closed, the reply port was
/// dropped, or `timeout` elapsed.
pub async fn call<M, T, F>(
    actor: &ActorRef<M>,
    build: F,
    timeout: Option<Duration>,
) -> DaemonResult<T>
where
    M: Message,
    T: Send + 'static,
    F: FnOnce(RpcReplyPort<DaemonResult<T>>) -> M,
{
    match actor.call(build, timeout.or(Some(CALL_TIMEOUT))).await {
        Ok(CallResult::Success(result)) => result,
        Ok(CallResult::Timeout) => Err(DaemonError::unavailable("actor call timed out")),
        Ok(CallResult::SenderError) => {
            Err(DaemonError::unavailable("actor stopped before replying"))
        }
        Err(_) => Err(DaemonError::unavailable("actor mailbox is closed")),
    }
}

/// Like [`call`] for replies that cannot fail. `None` uses [`CALL_TIMEOUT`].
///
/// # Errors
/// `unavailable` if the actor is gone or `timeout` elapsed.
pub async fn call_infallible<M, T, F>(
    actor: &ActorRef<M>,
    build: F,
    timeout: Option<Duration>,
) -> DaemonResult<T>
where
    M: Message,
    T: Send + 'static,
    F: FnOnce(RpcReplyPort<T>) -> M,
{
    match actor.call(build, timeout.or(Some(CALL_TIMEOUT))).await {
        Ok(CallResult::Success(value)) => Ok(value),
        Ok(CallResult::Timeout) => Err(DaemonError::unavailable("actor call timed out")),
        Ok(CallResult::SenderError) => {
            Err(DaemonError::unavailable("actor stopped before replying"))
        }
        Err(_) => Err(DaemonError::unavailable("actor mailbox is closed")),
    }
}

/// Sends `value` on a reply port, logging (not failing) if the caller went away.
pub fn reply<T>(port: RpcReplyPort<T>, value: T) {
    if port.send(value).is_err() {
        tracing::debug!("caller dropped before the actor replied");
    }
}
