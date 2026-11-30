//! `soramuxd` — the headless soramux daemon.
//!
//! The only crate allowed to wire storage, transport and runtime together
//! (docs/standards/architecture-ledger.md). Phase 1 brings up the ractor supervision
//! tree (docs/architecture/actor-supervision.md) and the ConnectRPC router on axum.

use anyhow::Context as _;
use clap::Parser;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "soramuxd", version, about = "soramux daemon")]
struct Args {
    /// Also serve the hardened loopback web bridge (127.0.0.1:0 + token).
    #[arg(long)]
    web: bool,

    /// Override the local IPC endpoint (UDS path or named pipe name).
    #[arg(long, env = "SORAMUX_SOCKET")]
    socket: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let args = Args::parse();
    let endpoint = match args.socket {
        Some(s) => format!("{s} (override)"),
        None => format!(
            "{:?}",
            soramux_transport::default_endpoint(|k| std::env::var(k).ok())
                .context("resolving local IPC endpoint")?
        ),
    };
    let agents: Vec<_> = soramux_core::agent::DEFAULT_AGENTS
        .iter()
        .map(|a| a.display_name)
        .collect();

    tracing::info!(
        %endpoint,
        web = args.web,
        ?agents,
        acp_protocol = soramux_runtime::ACP_PROTOCOL_VERSION,
        event_ring = soramux_storage::EVENT_RING_CAPACITY,
        "soramuxd scaffolding: no services yet"
    );
    Ok(())
}
