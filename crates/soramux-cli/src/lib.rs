//! `soramux` companion CLI, stdio MCP server and (Phase 2) ACP agent bridge.
//!
//! The binary is a thin [`tokio`] entry point; everything testable lives here.
//! Managed agents use the CLI and `soramux mcp` through `SORAMUX_SOCKET` +
//! `SORAMUX_SESSION_TOKEN` (docs/standards/agent-prompt-template.md).

pub mod account;
pub mod acp;
pub mod agents;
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
    let mut options = GlobalOptions::from_process_env(&cli)?;
    match cli.command {
        Command::Cluster(cli::ClusterCommand::Pair(mut args)) => {
            // For `cluster pair`, an explicit global `--token` is the peer's pairing token, not a
            // session token: pairing is an operator action and never sends a bearer token.
            if args.pairing_token.is_none() {
                args.pairing_token = cli.token.clone();
            }
            options.token = None;
            let client = client_for(&options)?;
            commands::execute(
                &client,
                &options,
                Command::Cluster(cli::ClusterCommand::Pair(args)),
            )
            .await
        }
        Command::Mcp => {
            let session_id = options.require_session()?.to_owned();
            let client = client_for(&options)?;
            mcp::serve_stdio(client, session_id).await
        }
        Command::Acp => {
            let client = client_for(&options)?;
            acp::serve_stdio(client).await
        }
        command => {
            let client = client_for(&options)?;
            match command {
                Command::Account(command) => {
                    account::handle_account(&client, &options, command).await
                }
                Command::Agents(command) => agents::handle_agents(&client, &options, command).await,
                Command::Session(command) => {
                    agents::handle_session(&client, &options, command).await
                }
                command => commands::execute(&client, &options, command).await,
            }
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
