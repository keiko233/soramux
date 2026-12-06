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
pub mod integrate;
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
        Command::Mcp(args) => {
            let session_id = options.require_session()?.to_owned();
            let client = client_for(&options)?;
            let mcp_options = cli::McpOptions::resolve(&args, |key| std::env::var(key).ok())
                .map_err(|error| anyhow::anyhow!(error))?;
            let block_timeout_secs =
                cli::McpOptions::block_timeout_secs(|key| std::env::var(key).ok())
                    .map_err(|error| anyhow::anyhow!(error))?;
            mcp::serve_stdio(
                client,
                session_id,
                mcp_options,
                std::time::Duration::from_secs(block_timeout_secs),
            )
            .await
        }
        Command::Acp => {
            let client = client_for(&options)?;
            acp::serve_stdio(client).await
        }
        Command::Integrate(command) => {
            let client = client_for(&options)?;
            integrate::handle_integrate(&client, &options, command).await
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
    client_for_with_env(options, |key| std::env::var(key).ok())
}

fn client_for_with_env(
    options: &GlobalOptions,
    env: impl Fn(&str) -> Option<String>,
) -> Result<SoramuxClient, SdkError> {
    ensure_authenticated_managed_agent(options, &env)?;
    let endpoint = match &options.socket {
        Some(socket) => endpoint_from_socket_arg(socket.clone()),
        None => default_endpoint(&env).map_err(SdkError::from)?,
    };
    let mut config = SoramuxClientConfig::new(endpoint).with_cluster_id(options.cluster.clone());
    if let Some(token) = &options.token {
        config = config.with_session_token(token.clone());
    }
    SoramuxClient::new(config)
}

/// Rejects managed-agent invocations that carry no session token before any connection opens.
///
/// Managed agents (`SORAMUX_MANAGED_AGENT` non-empty, or `SORAMUX_SESSION_ID` non-empty)
/// must never silently fall back to the anonymous OS-operator socket (ADR 0015 §4.2).
///
/// # Errors
/// Returns [`SdkError::Unauthenticated`] when a managed agent has no explicit token.
pub fn ensure_authenticated_managed_agent(
    options: &GlobalOptions,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<(), SdkError> {
    let managed = env("SORAMUX_MANAGED_AGENT").is_some_and(|value| !value.trim().is_empty())
        || env("SORAMUX_SESSION_ID").is_some_and(|value| !value.trim().is_empty());
    let has_token = options
        .token
        .as_deref()
        .is_some_and(|token| !token.is_empty());
    if managed && !has_token {
        return Err(SdkError::Unauthenticated(
            "managed agent is missing SORAMUX_SESSION_TOKEN".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(token: Option<&str>) -> GlobalOptions {
        GlobalOptions {
            cluster: soramux_sdk::ClusterId::parse("local").expect("cluster"),
            socket: None,
            token: token.map(str::to_owned),
            session: None,
            json: false,
        }
    }

    fn env_with(entries: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let entries: Vec<(String, String)> = entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        move |key| {
            entries
                .iter()
                .find(|(candidate, _)| candidate == key)
                .map(|(_, value)| value.clone())
        }
    }

    /// The shipped exit-code mapping for a missing managed-agent token is `3`.
    fn assert_exit_three(error: &SdkError) {
        let anyhow = anyhow::Error::new(match error {
            SdkError::Unauthenticated(message) => SdkError::Unauthenticated(message.clone()),
            other => panic!("expected Unauthenticated, got {other:?}"),
        });
        assert_eq!(output::exit_code(&anyhow), 3);
    }

    #[test]
    fn managed_agent_without_token_fails_closed() {
        let error = ensure_authenticated_managed_agent(
            &options(None),
            &env_with(&[("SORAMUX_MANAGED_AGENT", "1"), ("SORAMUX_SESSION_ID", "")]),
        )
        .expect_err("managed agent");
        assert_exit_three(&error);

        let error = ensure_authenticated_managed_agent(
            &options(Some("")),
            &env_with(&[("SORAMUX_MANAGED_AGENT", "1")]),
        )
        .expect_err("empty token");
        assert_exit_three(&error);
    }

    #[test]
    fn session_id_without_token_fails_closed() {
        let error = ensure_authenticated_managed_agent(
            &options(None),
            &env_with(&[("SORAMUX_SESSION_ID", "session-1")]),
        )
        .expect_err("session id present");
        assert_exit_three(&error);
    }

    #[test]
    fn pair_clearing_the_token_fails_closed_for_managed_agents() {
        // `run` clears `options.token` for `cluster pair`; the guard runs first.
        let error = ensure_authenticated_managed_agent(
            &options(None),
            &env_with(&[("SORAMUX_MANAGED_AGENT", "1"), ("SORAMUX_SESSION_ID", "s")]),
        )
        .expect_err("pair from a managed agent");
        assert_exit_three(&error);
    }

    #[test]
    fn token_present_allows_managed_agents() {
        ensure_authenticated_managed_agent(
            &options(Some("token")),
            &env_with(&[("SORAMUX_MANAGED_AGENT", "1"), ("SORAMUX_SESSION_ID", "s")]),
        )
        .expect("authenticated managed agent");
    }

    #[test]
    fn unmanaged_operator_without_token_is_allowed() {
        ensure_authenticated_managed_agent(&options(None), &env_with(&[]))
            .expect("operator socket auth");
        ensure_authenticated_managed_agent(
            &options(None),
            &env_with(&[("SORAMUX_MANAGED_AGENT", ""), ("SORAMUX_SESSION_ID", "")]),
        )
        .expect("empty markers are not managed agents");
    }

    #[test]
    fn guard_runs_before_any_connection_is_opened() {
        // `client_for_with_env` must return the auth error even for an unroutable socket.
        let mut options = options(None);
        options.socket = Some("definitely-not-a-socket".to_owned());
        let error = client_for_with_env(&options, env_with(&[("SORAMUX_MANAGED_AGENT", "1")]))
            .expect_err("missing token");
        assert!(matches!(error, SdkError::Unauthenticated(_)));
    }

    #[test]
    fn client_for_with_env_connects_when_authenticated() {
        let mut options = options(Some("token"));
        options.socket = Some("missing-but-valid.sock".to_owned());
        client_for_with_env(&options, env_with(&[("SORAMUX_MANAGED_AGENT", "1")]))
            .expect("client construction is lazy");
    }
}
