//! `soramuxd` — thin CLI entrypoint over [`soramux_daemon::run`].

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use soramux_daemon::{DaemonConfig, LocalEndpoint};
use soramux_transport::PeerPqPolicy;
use tracing_subscriber::EnvFilter;

/// mimalloc 0.1.x (never the `v3` feature; docs/SPEC.md §4.2, enforced by `cargo xtask ledger`).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Debug, Parser)]
#[command(name = "soramuxd", version, about = "soramux daemon")]
struct Args {
    /// Also serve the hardened loopback web bridge on `127.0.0.1:<port>` and print its
    /// `http://127.0.0.1:<port>/#token=…` URL once. Without it, zero TCP ports are opened.
    #[arg(long)]
    web: bool,

    /// Loopback port for `--web` (`0` picks an ephemeral port).
    #[arg(long, value_name = "PORT", default_value_t = 0, requires = "web")]
    web_port: u16,

    /// Disable bearer token auth on the `--web` loopback bridge (local development only;
    /// Host/Origin checks still apply).
    #[arg(long, requires = "web")]
    web_no_auth: bool,

    /// Built WebUI assets served by `--web` (SPA fallback to `index.html`). Without it, the
    /// bridge serves a placeholder page.
    #[arg(long, value_name = "PATH", requires = "web")]
    web_dir: Option<PathBuf>,

    /// Override the local IPC endpoint (UDS path or named pipe name).
    #[arg(long, env = "SORAMUX_SOCKET")]
    socket: Option<String>,

    /// Override the data directory (default: the platform data dir, e.g. ~/.local/share/soramux).
    #[arg(long, env = "SORAMUX_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// `soramux` binary injected into ACP sessions as the `soramux mcp` server
    /// (default: a `soramux` next to this executable, if present).
    #[arg(long)]
    mcp_command: Option<PathBuf>,

    /// This daemon's cluster id for federation (`[A-Za-z0-9._:-]`). Default: `local`, or the
    /// Ed25519 key fingerprint when `--peer-listen` is set.
    #[arg(long, env = "SORAMUXD_CLUSTER_ID", value_name = "ID")]
    cluster_id: Option<String>,

    /// Serve the federation listener (HTTPS + mandatory Ed25519 mTLS) for paired peer daemons,
    /// e.g. `0.0.0.0:7443`. Opt-in: without it no TCP port is opened for federation.
    #[arg(long, value_name = "ADDR")]
    peer_listen: Option<SocketAddr>,

    /// `https://host:port` URL peers use to reach `--peer-listen` (required when binding a
    /// wildcard address).
    #[arg(long, value_name = "URL", requires = "peer_listen")]
    peer_advertise: Option<String>,

    /// Token peers must present to pair with this daemon (`soramux cluster pair --token`).
    /// Prefer the environment variable so it stays out of process listings; never logged.
    #[arg(
        long,
        env = "SORAMUXD_PAIRING_TOKEN",
        value_name = "TOKEN",
        hide_env_values = true
    )]
    pairing_token: Option<String>,

    /// Federation mTLS key-exchange policy (ADR 0013): `preferred` offers hybrid post-quantum
    /// `X25519MLKEM768` with an `X25519` fallback for classical peers; `required` rejects peers
    /// that cannot negotiate `X25519MLKEM768`.
    #[arg(
        long,
        env = "SORAMUXD_PEER_PQ_POLICY",
        value_name = "POLICY",
        default_value_t = PeerPqPolicy::Preferred
    )]
    peer_pq_policy: PeerPqPolicy,

    /// Seconds between peer `Ping` health probes.
    #[arg(long, value_name = "SECS", default_value_t = 30)]
    peer_probe_interval: u64,

    /// Allowed root directory for `WorkspaceService.BrowseHostDirectory` (repeatable).
    /// Defaults to the user's home directory, or `SORAMUXD_BROWSE_ROOTS` (PATH-separated).
    #[arg(long = "browse-root", value_name = "DIR", action = clap::ArgAction::Append)]
    browse_roots: Vec<PathBuf>,

    /// Do not import detected local built-in providers when no account profiles exist.
    #[arg(long)]
    no_import_local_providers: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let args = Args::parse();
    let endpoint = args.socket.map(|s| {
        if cfg!(windows) {
            LocalEndpoint::NamedPipe(s)
        } else {
            LocalEndpoint::Unix(PathBuf::from(s))
        }
    });
    let mut config = DaemonConfig::from_env(args.data_dir, endpoint)?;
    if let Some(mcp) = args.mcp_command {
        config.mcp_command = Some(mcp);
    }
    config.web_enabled = args.web;
    config.web_port = args.web_port;
    config.web_no_auth = args.web_no_auth;
    config.web_static_dir = args.web_dir;
    if let Some(cluster_id) = args.cluster_id {
        config.cluster_id = cluster_id;
    }
    config.peer_listen = args.peer_listen;
    config.peer_advertise_url = args.peer_advertise;
    config.peer_pq_policy = args.peer_pq_policy;
    config.pairing_token = args.pairing_token.filter(|t| !t.is_empty());
    config.peer_probe_interval = Duration::from_secs(args.peer_probe_interval.max(1));
    if !args.browse_roots.is_empty() {
        config.browse_roots = args.browse_roots;
    }
    if args.no_import_local_providers {
        config.auto_import_local_providers = false;
    }
    soramux_daemon::run(config).await
}
