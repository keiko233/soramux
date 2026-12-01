//! `soramuxd` — thin CLI entrypoint over [`soramux_daemon::run`].

use std::path::PathBuf;

use clap::Parser;
use soramux_daemon::{DaemonConfig, LocalEndpoint};
use tracing_subscriber::EnvFilter;

/// mimalloc 0.1.x (never the `v3` feature; docs/SPEC.md §4.2, enforced by `cargo xtask ledger`).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Debug, Parser)]
#[command(name = "soramuxd", version, about = "soramux daemon")]
struct Args {
    /// Also serve the hardened loopback web bridge on `127.0.0.1:<ephemeral>` and print its
    /// `http://127.0.0.1:<port>/#token=…` URL once. Without it, zero TCP ports are opened.
    #[arg(long)]
    web: bool,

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
    config.web_static_dir = args.web_dir;
    soramux_daemon::run(config).await
}
