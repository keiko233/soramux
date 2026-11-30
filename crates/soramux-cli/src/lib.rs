//! `soramux` companion CLI, stdio MCP server and (Phase 2) ACP agent bridge.
//!
//! The binary is a thin [`tokio`] entry point; everything testable lives here.
//! Managed agents use the CLI and `soramux mcp` through `SORAMUX_SOCKET` +
//! `SORAMUX_SESSION_TOKEN` (docs/standards/agent-prompt-template.md).

pub mod ask;
pub mod cli;
pub mod commands;
pub mod mcp;
pub mod output;

use cli::{Cli, Command, GlobalOptions};
use soramux_sdk::{
    SdkError, SoramuxClient, SoramuxClientConfig, default_endpoint, endpoint_from_socket_arg,
};

/// Runs one parsed CLI invocation.
///
/// # Errors
/// Returns [`SdkError`] for daemon, transport, configuration and RPC failures,
/// and `anyhow` errors for local output or MCP transport failures.
pub async fn run(cli: Cli) -> anyhow::Result<()> {
    let options = GlobalOptions::from_process_env(&cli)?;
    match cli.command {
        Command::Mcp => {
            let session_id = options.require_session()?.to_owned();
            let client = client_for(&options)?;
            mcp::serve_stdio(client, session_id).await
        }
        Command::Acp => {
            println!(
                "soramux acp: the northbound ACP agent bridge ships in Phase 2; \
                 use `soramux mcp` for the Phase 1 agent tool surface"
            );
            Ok(())
        }
        command => {
            let client = client_for(&options)?;
            commands::execute(&client, &options, command).await
        }
    }
}

fn client_for(options: &GlobalOptions) -> Result<SoramuxClient, SdkError> {
    let endpoint = match &options.socket {
        Some(socket) => endpoint_from_socket_arg(socket.clone()),
        None => default_endpoint(|key| std::env::var(key).ok()).map_err(SdkError::from)?,
    };
    let mut config = SoramuxClientConfig::new(endpoint).with_cluster_id(options.cluster.clone());
    if let Some(token) = &options.token {
        config = config.with_session_token(token.clone());
    }
    SoramuxClient::new(config)
}
