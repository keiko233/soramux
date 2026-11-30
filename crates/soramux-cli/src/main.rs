//! `soramux` — companion CLI for humans and managed agents.
//!
//! Inside a managed session it authenticates with `SORAMUX_SOCKET` +
//! `SORAMUX_SESSION_TOKEN` (docs/standards/agent-prompt-template.md).

use std::process::ExitCode;

use clap::Parser;
use soramux_cli::{
    cli::Cli,
    output::{exit_code, format_error},
};

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match soramux_cli::run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}", format_error(&error));
            ExitCode::from(exit_code(&error))
        }
    }
}
