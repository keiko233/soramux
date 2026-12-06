//! `soramuxd` — the headless soramux daemon, as a library so it can be embedded and tested.
//!
//! The only crate allowed to wire storage, transport and runtime together
//! (docs/standards/architecture-ledger.md). It brings up the `ractor` supervision tree
//! (docs/architecture/actor-supervision.md) and serves the ConnectRPC services plus
//! `GET /ws/pty` (docs/protocols/connectrpc-and-pty.md) on `axum` over the zero-port local IPC
//! endpoint (UDS / named pipe, docs/SPEC.md §6.1). Only when [`DaemonConfig::web_enabled`] is
//! set does it additionally open the hardened loopback `--web` bridge (docs/SPEC.md §6.2):
//! `127.0.0.1:<ephemeral>` with a Host allowlist, Origin exact match and a CSPRNG bearer token.
//! Only when [`DaemonConfig::peer_listen`] is set does it open the federation listener
//! (docs/architecture/multi-cluster-mesh.md): HTTPS with mandatory Ed25519 mTLS for paired peer
//! daemons. Outbound federation (pairing, `x-cluster-id` routing) needs no listener.
//!
//! ```rust,no_run
//! # async fn demo() -> anyhow::Result<()> {
//! let config = soramux_daemon::DaemonConfig::from_env(None, None)?;
//! let daemon = soramux_daemon::DaemonHandle::spawn(config).await?;
//! // ... serve until a signal arrives ...
//! daemon.shutdown().await?;
//! # Ok(()) }
//! ```

mod actors;
pub mod adapter_installer;
pub mod agent_config;
pub mod attachment_store;
mod context;
pub mod error;
pub mod integration;
mod quota;
pub mod registry;
mod rpc;
#[cfg(test)]
mod test_support;

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use ractor::{Actor, ActorRef};
use soramux_core::ids::ClusterId;
use soramux_core::proto::ClusterRef;
use soramux_core::storage::{AccountStore as _, ClusterRecord, ClusterStore as _};
use soramux_runtime::capability::{CapabilityProbe, HostCapabilityProbe};
use soramux_runtime::host::HostDriver;
use soramux_storage::{EVENT_RING_CAPACITY, HOT_FILE, HotStore, SQLITE_FILE, SqliteStore};
use soramux_transport::{
    LocalListener, PeerIdentity, PeerListener, PeerPqPolicy, SessionTokenAuthority, TransportError,
    WebBridgeConfig, WebListener, WebToken,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub use soramux_transport::LocalEndpoint;

use crate::actors::account::AccountQuotaMsg;
use crate::actors::catalog::{AgentCatalogMsg, load_initial_catalog};
use crate::actors::root::{RootMsg, RootSupervisor};
use crate::actors::session_supervisor::{SessionSupervisorMsg, recover_stale_sessions};
use crate::actors::usage::UsageScannerMsg;
use crate::context::{
    ActorKind, Ctx, Federation, PairingToken, SharedCtx, Tunables, call, call_infallible, now_ms,
};

pub use crate::actors::usage::ScannerStatus;
pub use crate::context::OciSettings;
pub use crate::rpc::agent_proxy::AgentProxy;

/// Daemon configuration.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Data directory (`soramux.db`, `hot.redb`, `profiles/`, `scratch/`).
    pub data_dir: PathBuf,
    /// Local IPC endpoint (UDS path or named pipe name).
    pub endpoint: LocalEndpoint,
    /// This cluster's id (`"local"` unless federated).
    pub cluster_id: String,
    /// Human-readable cluster name.
    pub display_name: String,
    /// Retained events for `WatchEvents(after_seq)` replay.
    pub event_ring_capacity: u64,
    /// Lifetime of scoped agent tokens.
    pub session_token_ttl: Duration,
    /// Deadline for spawning an agent and completing its ACP handshake.
    pub agent_start_timeout: Duration,
    /// `soramux` binary to inject as the `soramux mcp` server into ACP sessions.
    pub mcp_command: Option<PathBuf>,
    /// Grace period for each shutdown phase.
    pub shutdown_grace: Duration,
    /// Open the hardened `--web` loopback bridge on `127.0.0.1:<web_port>` (default `false`:
    /// zero TCP ports).
    pub web_enabled: bool,
    /// Loopback port for the `--web` bridge (`0` picks an OS-assigned ephemeral port).
    pub web_port: u16,
    /// Disable bearer token authentication on the `--web` loopback bridge (local dev only;
    /// Host/Origin checks still apply). Default `false`.
    pub web_no_auth: bool,
    /// Built WebUI assets served by the bridge (SPA fallback to `index.html`). `None` serves a
    /// minimal placeholder page on `GET /`.
    pub web_static_dir: Option<PathBuf>,
    /// Podman / Docker container runtime settings.
    pub oci: OciSettings,
    /// Open the federation listener (HTTPS + Ed25519 mTLS) on this address (`--peer-listen`).
    /// `None` (the default) opens no TCP port.
    pub peer_listen: Option<SocketAddr>,
    /// `https://` URL peers use to reach [`Self::peer_listen`] (`--peer-advertise`). Defaults to
    /// `https://<bound addr>` when the bind address is not a wildcard.
    pub peer_advertise_url: Option<String>,
    /// Federation mTLS key-exchange policy (`--peer-pq-policy`, ADR 0013), applied to the
    /// listener and every outbound peer client. Default [`PeerPqPolicy::Preferred`].
    pub peer_pq_policy: PeerPqPolicy,
    /// Token a peer must present when it pairs with this daemon (`--pairing-token`). Never
    /// logged. Without it, only already-paired keys may re-register.
    pub pairing_token: Option<String>,
    /// Interval of the peer `ClusterService.Ping` health prober.
    pub peer_probe_interval: Duration,
    /// Allowed root directories for `WorkspaceService.BrowseHostDirectory` (read-only folder
    /// picker). Defaults to the current user's home directory; empty disables host browsing.
    pub browse_roots: Vec<PathBuf>,
    /// Overrides the host home directory used for host-scope skill artifacts and the
    /// direct-host-home overlap guard (`None` uses the platform home). Tests set this to a
    /// temp dir so host-scope integration never writes the real `$HOME`.
    pub home_dir: Option<PathBuf>,
    /// Import detected local built-in providers when the account table is empty at startup
    /// (ADR 0012). Disable with `--no-import-local-providers` or in tests.
    pub auto_import_local_providers: bool,
}

impl DaemonConfig {
    /// A configuration with Phase 1 defaults for `data_dir` / `endpoint`.
    #[must_use]
    pub fn new(data_dir: impl Into<PathBuf>, endpoint: LocalEndpoint) -> Self {
        Self {
            data_dir: data_dir.into(),
            endpoint,
            cluster_id: ClusterId::LOCAL.to_owned(),
            display_name: hostname(),
            event_ring_capacity: EVENT_RING_CAPACITY,
            session_token_ttl: Duration::from_hours(12),
            agent_start_timeout: Duration::from_secs(60),
            mcp_command: None,
            shutdown_grace: Duration::from_secs(10),
            web_enabled: false,
            web_port: 0,
            web_no_auth: false,
            web_static_dir: None,
            oci: OciSettings::default(),
            peer_listen: None,
            peer_advertise_url: None,
            peer_pq_policy: PeerPqPolicy::default(),
            pairing_token: None,
            peer_probe_interval: Duration::from_secs(30),
            browse_roots: default_browse_roots(),
            home_dir: None,
            auto_import_local_providers: true,
        }
    }

    /// Defaults from the platform: `~/.local/share/soramux` (or the platform equivalent) and
    /// `$XDG_RUNTIME_DIR/soramux.sock` / `\\.\pipe\soramux-<user>`, unless overridden.
    ///
    /// # Errors
    /// If no home directory or IPC endpoint can be determined.
    pub fn from_env(
        data_dir: Option<PathBuf>,
        endpoint: Option<LocalEndpoint>,
    ) -> anyhow::Result<Self> {
        let data_dir = match data_dir {
            Some(dir) => dir,
            None => default_data_dir()?,
        };
        let endpoint = match endpoint {
            Some(endpoint) => endpoint,
            None => soramux_transport::default_endpoint(|k| std::env::var(k).ok())
                .context("resolving the local IPC endpoint")?,
        };
        let mut config = Self::new(data_dir, endpoint);
        config.mcp_command = sibling_cli();
        config.oci = oci_settings_from_env(|k| std::env::var(k).ok());
        if let Some(raw_roots) = std::env::var_os("SORAMUXD_BROWSE_ROOTS")
            && !raw_roots.is_empty()
        {
            config.browse_roots = std::env::split_paths(&raw_roots)
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
        }
        config.auto_import_local_providers = std::env::var("SORAMUXD_AUTO_IMPORT_LOCAL_PROVIDERS")
            .map_or(true, |value| {
                !matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "no" | "off"
                )
            });
        Ok(config)
    }
}

/// Default browse root for `WorkspaceService.BrowseHostDirectory`: the current user's home dir.
#[must_use]
pub fn default_browse_roots() -> Vec<PathBuf> {
    directories::BaseDirs::new().map_or_default(|dirs| vec![dirs.home_dir().to_path_buf()])
}

async fn resolve_browse_roots(
    configured: &[PathBuf],
    home_override: Option<&Path>,
) -> anyhow::Result<(Vec<PathBuf>, Option<PathBuf>)> {
    let raw = configured.to_vec();
    let home_override = home_override.map(Path::to_path_buf);
    let (browse_roots, home_dir) = tokio::task::spawn_blocking(move || {
        let roots = soramux_runtime::workspace::canonicalize_browse_roots(&raw);
        let home = match home_override {
            Some(dir) => std::fs::canonicalize(&dir).ok().or(Some(dir)),
            None => {
                directories::BaseDirs::new().and_then(|d| std::fs::canonicalize(d.home_dir()).ok())
            }
        };
        (roots, home)
    })
    .await
    .context("resolving browse roots")?;
    if !configured.is_empty() && browse_roots.len() < configured.len() {
        tracing::warn!(
            configured = configured.len(),
            active = browse_roots.len(),
            "some configured browse_roots do not exist or are not directories and were skipped"
        );
    }
    Ok((browse_roots, home_dir))
}

/// Container settings from the environment: `SORAMUX_OCI_IMAGE`, `SORAMUX_OCI_ENGINE`
/// (`podman` / `docker`), `SORAMUX_OCI_MCP_COMMAND`, `SORAMUX_OCI_NETWORK`, and the shared caches
/// `SCCACHE_DIR` / `PNPM_STORE_DIR`.
fn oci_settings_from_env(env: impl Fn(&str) -> Option<String>) -> OciSettings {
    let non_empty = |k: &str| env(k).filter(|v| !v.trim().is_empty());
    OciSettings {
        default_image: non_empty("SORAMUX_OCI_IMAGE"),
        engine: soramux_runtime::oci::OciConfig {
            engine: match non_empty("SORAMUX_OCI_ENGINE").as_deref() {
                Some("podman") => Some(soramux_runtime::oci::OciEngineKind::Podman),
                Some("docker") => Some(soramux_runtime::oci::OciEngineKind::Docker),
                _ => None,
            },
            socket: None,
        },
        sccache_dir: non_empty("SCCACHE_DIR").map(PathBuf::from),
        pnpm_store_dir: non_empty("PNPM_STORE_DIR").map(PathBuf::from),
        mcp_command: non_empty("SORAMUX_OCI_MCP_COMMAND"),
        network_mode: non_empty("SORAMUX_OCI_NETWORK"),
    }
}

/// `~/.local/share/soramux` on Linux (platform data dir elsewhere).
///
/// # Errors
/// If the platform has no home directory.
pub fn default_data_dir() -> anyhow::Result<PathBuf> {
    directories::ProjectDirs::from("", "", "soramux")
        .map(|dirs| dirs.data_dir().to_path_buf())
        .context("cannot determine the platform data directory (no home directory?)")
}

/// The `soramux` CLI installed next to this binary, if any (injected as `soramux mcp`).
fn sibling_cli() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let name = if cfg!(windows) {
        "soramux.exe"
    } else {
        "soramux"
    };
    let candidate = exe.parent()?.join(name);
    candidate.is_file().then_some(candidate)
}

fn hostname() -> String {
    ["HOSTNAME", "COMPUTERNAME"]
        .into_iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "localhost".to_owned())
}

async fn create_private_dir(path: &Path) -> anyhow::Result<()> {
    tokio::fs::create_dir_all(path)
        .await
        .with_context(|| format!("creating data dir `{}`", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .await
            .with_context(|| format!("restricting data dir `{}`", path.display()))?;
    }
    Ok(())
}

/// The running `--web` loopback bridge.
#[derive(Debug)]
struct WebBridge {
    addr: SocketAddr,
    token: WebToken,
    server: JoinHandle<Result<(), TransportError>>,
}

/// The running federation listener.
#[derive(Debug)]
struct PeerBridge {
    addr: SocketAddr,
    server: JoinHandle<Result<(), TransportError>>,
}

/// A running daemon. Drop does not stop it; call [`DaemonHandle::shutdown`].
#[derive(Debug)]
pub struct DaemonHandle {
    ctx: SharedCtx,
    root: ActorRef<RootMsg>,
    root_task: JoinHandle<()>,
    server: JoinHandle<Result<(), TransportError>>,
    web: Option<WebBridge>,
    peer: Option<PeerBridge>,
    listener_shutdown: CancellationToken,
}

/// Resolves this daemon's `ClusterRef` and records it in SQLite.
///
/// A federated daemon (one that serves peers) needs a routable id: `"local"` becomes the key
/// fingerprint so its sessions, reports and events carry a stable cluster identity.
async fn register_cluster(
    sqlite: &SqliteStore,
    config: &DaemonConfig,
    identity: &PeerIdentity,
    serves_peers: bool,
) -> anyhow::Result<ClusterRef> {
    let configured = ClusterId::parse(&config.cluster_id)?;
    let cluster_id = if configured.is_local() && serves_peers {
        identity.fingerprint()
    } else {
        configured.as_str().to_owned()
    };
    let cluster = ClusterRef {
        cluster_id,
        display_name: config.display_name.clone(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        ..Default::default()
    };
    let now = now_ms();
    let created = sqlite
        .get_cluster(&cluster.cluster_id)
        .await?
        .map_or(now, |c| c.created_unix_ms);
    sqlite
        .upsert_cluster(&ClusterRecord {
            cluster_ref: cluster.clone(),
            daemon_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            created_unix_ms: created,
            updated_unix_ms: now,
        })
        .await?;
    Ok(cluster)
}

/// Loads the Ed25519 identity and, when configured, binds the federation listener.
async fn bind_federation(
    config: &DaemonConfig,
) -> anyhow::Result<(Arc<PeerIdentity>, Option<PeerListener>, Option<String>)> {
    if config
        .pairing_token
        .as_deref()
        .is_some_and(|t| t.trim().is_empty())
    {
        anyhow::bail!("--pairing-token must not be empty");
    }
    let data_dir = config.data_dir.clone();
    let identity = tokio::task::spawn_blocking(move || PeerIdentity::load_or_create(&data_dir))
        .await
        .context("loading the peer identity")?
        .context("loading the peer identity")?;
    let identity = Arc::new(identity);
    let listener = match config.peer_listen {
        Some(addr) => Some(
            PeerListener::bind(addr, &identity, config.peer_pq_policy)
                .await
                .with_context(|| format!("binding the federation listener on {addr}"))?,
        ),
        None => None,
    };
    let advertise = advertise_url(config, listener.as_ref().map(PeerListener::local_addr))?;
    Ok((identity, listener, advertise))
}

/// The advertised federation URL: explicit, or `https://<addr>` for a concrete bind address.
fn advertise_url(
    config: &DaemonConfig,
    bound: Option<SocketAddr>,
) -> anyhow::Result<Option<String>> {
    if let Some(url) = &config.peer_advertise_url {
        return soramux_transport::peer::validate_peer_endpoint(url)
            .map(Some)
            .context("invalid --peer-advertise URL");
    }
    Ok(bound
        .filter(|addr| !addr.ip().is_unspecified())
        .map(|addr| format!("https://{addr}")))
}

impl WebBridge {
    /// Serves the WebUI + RPC router on a bound bridge until `shutdown`.
    fn start(
        ctx: &SharedCtx,
        listener: WebListener,
        static_dir: Option<PathBuf>,
        shutdown: &CancellationToken,
    ) -> Self {
        let addr = listener.local_addr();
        let token = listener.token().clone();
        let app = rpc::web_router(ctx, static_dir);
        let server = tokio::spawn(listener.serve(app, shutdown.clone()));
        // The address only: the token is shown once by `run` (or the embedder), never logged.
        tracing::info!(%addr, "--web loopback bridge is serving");
        Self {
            addr,
            token,
            server,
        }
    }
}

/// Binds the `--web` bridge and resolves its asset dir when enabled.
async fn bind_web(config: &DaemonConfig) -> anyhow::Result<Option<(WebListener, Option<PathBuf>)>> {
    if !config.web_enabled {
        return Ok(None);
    }
    let static_dir = resolve_static_dir(config.web_static_dir.as_deref()).await?;
    let listener = WebListener::bind(WebBridgeConfig {
        bind: SocketAddr::from((Ipv4Addr::LOCALHOST, config.web_port)),
    })
    .await
    .context("binding the --web loopback bridge")?;
    Ok(Some((listener, static_dir)))
}

/// Canonicalizes and checks the `--web-dir` asset directory.
async fn resolve_static_dir(dir: Option<&Path>) -> anyhow::Result<Option<PathBuf>> {
    let Some(dir) = dir else {
        return Ok(None);
    };
    let canonical = tokio::fs::canonicalize(dir)
        .await
        .with_context(|| format!("resolving the web asset dir `{}`", dir.display()))?;
    let metadata = tokio::fs::metadata(&canonical)
        .await
        .with_context(|| format!("inspecting the web asset dir `{}`", canonical.display()))?;
    anyhow::ensure!(
        metadata.is_dir(),
        "the web asset dir `{}` is not a directory",
        canonical.display()
    );
    Ok(Some(canonical))
}

impl DaemonHandle {
    /// Opens storage, starts the supervision tree and serves the local IPC endpoint.
    /// Opens **zero** TCP ports unless [`DaemonConfig::web_enabled`] is set, in which case the
    /// loopback-only `--web` bridge is served as well.
    ///
    /// # Errors
    /// If the endpoint is in use, storage cannot be opened, the web bridge cannot be bound,
    /// or an actor fails to start.
    pub async fn spawn(config: DaemonConfig) -> anyhow::Result<Self> {
        let capability_probe: Arc<dyn CapabilityProbe> = Arc::new(HostCapabilityProbe::new());
        Self::spawn_with_capability_probe(config, capability_probe).await
    }

    /// Like [`Self::spawn`], injecting an explicit [`CapabilityProbe`] implementation
    /// (used by tests and when wiring a concrete probe driver).
    ///
    /// # Errors
    /// If the endpoint is in use, storage cannot be opened, the web bridge cannot be bound,
    /// or an actor fails to start.
    pub async fn spawn_with_capability_probe(
        config: DaemonConfig,
        capability_probe: Arc<dyn CapabilityProbe>,
    ) -> anyhow::Result<Self> {
        let fetcher: Arc<dyn registry::RegistryHttpFetcher> =
            Arc::new(registry::WebPkiRegistryFetcher::new()?);
        Self::spawn_with_capability_probe_and_fetcher(config, capability_probe, fetcher).await
    }

    /// Like [`Self::spawn_with_capability_probe`], also injecting a custom
    /// [`registry::RegistryHttpFetcher`] (used by tests with local registry/archive fixtures).
    ///
    /// # Errors
    /// If the endpoint is in use, storage cannot be opened, the web bridge cannot be bound,
    /// or an actor fails to start.
    #[expect(
        clippy::too_many_lines,
        reason = "daemon startup is one linear wiring sequence"
    )]
    pub async fn spawn_with_capability_probe_and_fetcher(
        config: DaemonConfig,
        capability_probe: Arc<dyn CapabilityProbe>,
        registry_fetcher: Arc<dyn registry::RegistryHttpFetcher>,
    ) -> anyhow::Result<Self> {
        // Bind first: a second daemon must fail before touching shared state.
        let listener = LocalListener::bind(config.endpoint.clone())
            .await
            .with_context(|| format!("binding {}", config.endpoint.display()))?;
        let web_listener = bind_web(&config).await?;

        create_private_dir(&config.data_dir).await?;
        let (identity, peer_listener, advertise) = bind_federation(&config).await?;

        let sqlite = SqliteStore::open(&config.data_dir.join(SQLITE_FILE))
            .await
            .context("opening soramux.db")?;
        let hot_path = config.data_dir.join(HOT_FILE);
        let capacity = config.event_ring_capacity;
        let hot =
            tokio::task::spawn_blocking(move || HotStore::open_with_capacity(&hot_path, capacity))
                .await
                .context("opening hot.redb")?
                .context("opening hot.redb")?;

        let cluster =
            register_cluster(&sqlite, &config, &identity, peer_listener.is_some()).await?;
        let (browse_roots, home_dir) =
            resolve_browse_roots(&config.browse_roots, config.home_dir.as_deref()).await?;

        // Build the initial AgentCatalog snapshot BEFORE constructing SharedCtx and starting
        // actors so CapabilityRegistryActor::pre_start fingerprints against the real catalog
        // (no spurious invalidation of Tier 1/3 entries on restart, ADR 0010 §3.2).
        let (_initial_toml, initial_catalog) =
            load_initial_catalog(&config.data_dir, &sqlite).await;
        let (catalog_tx, catalog_rx) = tokio::sync::watch::channel(Arc::new(initial_catalog));
        let adapter_installer =
            Arc::new(adapter_installer::AdapterInstaller::new(registry_fetcher));

        let ctx: SharedCtx = Arc::new(Ctx {
            ns: soramux_core::ids::SessionId::new().to_string(),
            cluster,
            data_dir: config.data_dir.clone(),
            browse_roots,
            home_dir,
            endpoint: config.endpoint.clone(),
            sqlite,
            hot,
            tokens: SessionTokenAuthority::new()?,
            web_token: web_listener.as_ref().map(|(web, _)| web.token().clone()),
            web_no_auth: config.web_no_auth,
            driver: HostDriver::new(),
            oci: config.oci.clone(),
            shutdown: CancellationToken::new(),
            tunables: Tunables {
                session_token_ttl: config.session_token_ttl,
                agent_start_timeout: config.agent_start_timeout,
                mcp_command: config.mcp_command.clone(),
                shutdown_grace: config.shutdown_grace,
            },
            federation: Federation {
                identity,
                advertise_url: advertise,
                pairing_token: config.pairing_token.clone().map(PairingToken::new),
                pq_policy: config.peer_pq_policy,
                probe_interval: config.peer_probe_interval,
            },
            catalog_rx,
            adapter_installer,
            profile_fs_locks: Mutex::new(HashMap::new()),
        });

        let recovered = recover_stale_sessions(&ctx).await?;
        if recovered > 0 {
            tracing::info!(recovered, "marked sessions from a previous run as stopped");
        }

        let (root, root_task) = Actor::spawn(
            Some(ctx.actor_name(ActorKind::Root)),
            RootSupervisor::new(capability_probe, catalog_tx),
            Arc::clone(&ctx),
        )
        .await
        .context("starting the supervision tree")?;

        if config.auto_import_local_providers
            && ctx.sqlite.list_profiles(None).await?.is_empty()
            && let Ok(accounts) = ctx.accounts()
            && let Err(error) = call(
                &accounts,
                |reply| AccountQuotaMsg::ImportLocalProviders {
                    dry_run: false,
                    reply,
                },
                None,
            )
            .await
        {
            tracing::warn!(%error, "startup local-provider import failed");
        }

        let app = rpc::router(&ctx);
        let listener_shutdown = CancellationToken::new();
        let server = tokio::spawn(listener.serve(app, listener_shutdown.clone()));
        let web = web_listener
            .map(|(web, static_dir)| WebBridge::start(&ctx, web, static_dir, &listener_shutdown));
        let peer = peer_listener.map(|listener| {
            let addr = listener.local_addr();
            let server = tokio::spawn(listener.serve(rpc::router(&ctx), listener_shutdown.clone()));
            tracing::info!(%addr, fingerprint = %ctx.federation.identity.fingerprint(), "federation peer listener is serving");
            PeerBridge { addr, server }
        });
        tracing::info!(
            endpoint = %ctx.endpoint.display(),
            data_dir = %ctx.data_dir.display(),
            cluster_id = %ctx.cluster.cluster_id,
            web = web.is_some(),
            federation = peer.is_some(),
            "soramuxd is serving"
        );
        Ok(Self {
            ctx,
            root,
            root_task,
            server,
            web,
            peer,
            listener_shutdown,
        })
    }

    /// The `--web` bridge's bound loopback address, or `None` in zero-port mode.
    #[must_use]
    pub fn web_addr(&self) -> Option<SocketAddr> {
        self.web.as_ref().map(|web| web.addr)
    }

    /// The operator URL `http://127.0.0.1:<port>/#token=<token>` (or `http://127.0.0.1:<port>/`
    /// under `--web-no-auth`), or `None` in zero-port mode. Contains the bearer token when auth
    /// is enabled: show it to the operator once, never log it.
    #[must_use]
    pub fn web_url(&self) -> Option<String> {
        self.web.as_ref().map(|web| {
            if self.ctx.web_no_auth {
                format!("http://{}/", web.addr)
            } else {
                soramux_transport::web::operator_url(web.addr, &web.token)
            }
        })
    }

    /// The `--web` bridge's loopback bearer token, or `None` in zero-port mode. Never log it.
    #[must_use]
    pub fn web_token(&self) -> Option<&str> {
        self.web.as_ref().map(|web| web.token.expose())
    }

    /// This daemon's cluster id (`"local"`, `--cluster-id`, or its key fingerprint when it
    /// serves peers).
    #[must_use]
    pub fn cluster_id(&self) -> &str {
        &self.ctx.cluster.cluster_id
    }

    /// This daemon's Ed25519 federation public key (base64url).
    #[must_use]
    pub fn peer_public_key(&self) -> String {
        self.ctx.federation.identity.public_key().encode()
    }

    /// The federation listener's bound address, or `None` when federation is not served.
    #[must_use]
    pub fn peer_addr(&self) -> Option<SocketAddr> {
        self.peer.as_ref().map(|peer| peer.addr)
    }

    /// The advertised federation URL, or `None` when federation is not served.
    #[must_use]
    pub fn peer_url(&self) -> Option<&str> {
        self.ctx.federation.advertise_url.as_deref()
    }

    /// The served local IPC endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &LocalEndpoint {
        &self.ctx.endpoint
    }

    /// The data directory.
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.ctx.data_dir
    }

    /// Runs one incremental usage-log scan now and returns the number of rows written.
    ///
    /// This is the admin control behind `UsageScannerMsg::ScanNow`; the scanner also runs it
    /// automatically every 60 s.
    ///
    /// # Errors
    /// If the usage scanner actor is unavailable or the call times out.
    pub async fn scan_usage_now(&self) -> anyhow::Result<u64> {
        let scanner = self.ctx.usage()?;
        call_infallible(&scanner, |reply| UsageScannerMsg::ScanNow { reply }, None)
            .await
            .map_err(anyhow::Error::from)
    }

    /// Pauses or resumes the background usage-log scanner.
    ///
    /// # Errors
    /// If the usage scanner actor is unavailable.
    pub fn set_usage_scan_paused(&self, paused: bool) -> anyhow::Result<()> {
        let scanner = self.ctx.usage()?;
        scanner
            .cast(UsageScannerMsg::SetPaused { paused })
            .context("usage scanner is not running")
    }

    /// Returns the current usage scanner status (`paused`, total rows written).
    ///
    /// # Errors
    /// If the usage scanner actor is unavailable or the call times out.
    pub async fn usage_scan_status(&self) -> anyhow::Result<ScannerStatus> {
        let scanner = self.ctx.usage()?;
        call_infallible(&scanner, |reply| UsageScannerMsg::Status { reply }, None)
            .await
            .map_err(anyhow::Error::from)
    }

    /// Mints a scoped agent token (`SORAMUX_SESSION_TOKEN`) for `session_id`, as the daemon
    /// does for every agent it spawns. For operators and tests; never logged.
    #[must_use]
    pub fn mint_session_token(&self, session_id: &str, project_id: Option<&str>) -> String {
        self.ctx.mint_token(session_id, project_id)
    }

    /// Opens the per-session restricted agent proxy socket for `session_id`
    /// (`<data_dir>/run/<session_id>.sock`), as the daemon does for every container session.
    /// For operators and tests; call [`AgentProxy::shutdown`] to remove it.
    ///
    /// # Errors
    /// If the socket cannot be bound (or a proxy for the session is already running).
    pub async fn open_agent_proxy(&self, session_id: &str) -> anyhow::Result<AgentProxy> {
        Ok(AgentProxy::spawn(&self.ctx, session_id).await?)
    }

    /// Reloads `<data_dir>/agents.toml` and SQLite agent configuration via `AgentCatalogActor`
    /// (also triggered on `SIGHUP` on Unix; ADR 0010 §4.1).
    ///
    /// # Errors
    /// If `agents.toml` is invalid (the previous catalog remains active) or the actor is
    /// unavailable.
    pub async fn reload_agent_config(
        &self,
    ) -> anyhow::Result<Arc<soramux_core::agent::AgentCatalog>> {
        let catalog = self.ctx.agent_catalog()?;
        call(&catalog, |reply| AgentCatalogMsg::Reload { reply }, None)
            .await
            .map_err(anyhow::Error::from)
    }

    /// Graceful shutdown (docs/architecture/actor-supervision.md#shutdown-ordering):
    /// stop the listener and live streams, stop every session (agents are killed), stop the
    /// root actors in order, then checkpoint the SQLite WAL and close the stores.
    ///
    /// # Errors
    /// If the listener failed or the SQLite checkpoint failed.
    pub async fn shutdown(self) -> anyhow::Result<()> {
        let grace = self.ctx.tunables.shutdown_grace;
        tracing::info!("soramuxd shutting down");

        // 1. Stop accepting RPCs; end WatchEvents / /ws/pty / blocking asks so connections drain.
        self.listener_shutdown.cancel();
        self.ctx.shutdown.cancel();
        let served = drain_listener(self.server, "local IPC listener", grace * 2).await;
        let served = match self.web {
            Some(web) => {
                let web_served = drain_listener(web.server, "--web bridge", grace * 2).await;
                served.and(web_served)
            }
            None => served,
        };
        let served = match self.peer {
            Some(peer) => {
                let peer_served =
                    drain_listener(peer.server, "federation listener", grace * 2).await;
                served.and(peer_served)
            }
            None => served,
        };

        // 2–3. Reject new sessions and stop every session with its agent channel.
        if let Ok(sessions) = self.ctx.sessions()
            && let Err(error) = call_infallible(
                &sessions,
                |r| SessionSupervisorMsg::ShutdownAll { reply: r },
                Some(grace * 3),
            )
            .await
        {
            tracing::warn!(%error, "sessions did not stop cleanly");
        }

        // 4–8. Stop the root children in order, then the root.
        if let Err(error) = call_infallible(
            &self.root,
            |r| RootMsg::Shutdown { reply: r },
            Some(grace * 8),
        )
        .await
        {
            tracing::warn!(%error, "root supervisor did not stop cleanly");
            self.root.stop(None);
        }
        if tokio::time::timeout(grace, self.root_task).await.is_err() {
            tracing::warn!("root supervisor task did not finish in time");
        }

        // Never skip the WAL checkpoint; redb commits are already durable per write.
        self.ctx
            .sqlite
            .close()
            .await
            .context("checkpointing soramux.db")?;
        tracing::info!("soramuxd stopped");
        served
    }
}

/// Waits for a listener task to finish draining after its shutdown token was cancelled.
async fn drain_listener(
    server: JoinHandle<Result<(), TransportError>>,
    what: &'static str,
    deadline: Duration,
) -> anyhow::Result<()> {
    match tokio::time::timeout(deadline, server).await {
        Ok(Ok(result)) => result.context(what),
        Ok(Err(join)) => Err(anyhow::anyhow!("{what} task failed: {join}")),
        Err(_) => Err(anyhow::anyhow!("{what} did not drain within {deadline:?}")),
    }
}

/// Runs the daemon until Ctrl-C / SIGTERM, then shuts down gracefully. With the `--web`
/// bridge enabled, prints the operator URL (which carries the token) once to stdout.
///
/// # Errors
/// Start-up or shutdown failures.
pub async fn run(config: DaemonConfig) -> anyhow::Result<()> {
    let daemon = DaemonHandle::spawn(config).await?;
    if let Some(url) = daemon.web_url() {
        println!("soramuxd web UI: {url}");
    }
    if let Some(addr) = daemon.peer_addr() {
        println!(
            "soramuxd federation: cluster {} listening on {addr} (public key {})",
            daemon.cluster_id(),
            daemon.peer_public_key()
        );
    }
    wait_for_signal(&daemon).await;
    daemon.shutdown().await
}

async fn wait_for_signal(daemon: &DaemonHandle) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => Some(s),
            Err(error) => {
                tracing::warn!(%error, "cannot install SIGTERM handler; waiting for Ctrl-C only");
                None
            }
        };
        let mut hup = match signal(SignalKind::hangup()) {
            Ok(s) => Some(s),
            Err(error) => {
                tracing::warn!(%error, "cannot install SIGHUP handler; agents.toml reload via SIGHUP disabled");
                None
            }
        };
        loop {
            let term_wait = async {
                match term.as_mut() {
                    Some(s) => {
                        let _ = s.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            let hup_wait = async {
                match hup.as_mut() {
                    Some(s) => s.recv().await,
                    None => std::future::pending::<Option<()>>().await,
                }
            };
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                () = term_wait => break,
                received = hup_wait => {
                    if received.is_none() {
                        break;
                    }
                    tracing::info!("received SIGHUP; reloading agents.toml");
                    if let Err(error) = daemon.reload_agent_config().await {
                        tracing::error!(%error, "SIGHUP reload of agents.toml failed; keeping previous catalog");
                    }
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = daemon;
        let _ = tokio::signal::ctrl_c().await;
    }
}
