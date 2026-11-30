//! `soramux` — companion CLI for humans and managed agents.
//!
//! Inside a managed session it authenticates with `SORAMUX_SOCKET` +
//! `SORAMUX_SESSION_TOKEN` (docs/standards/agent-prompt-template.md).

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "soramux", version, about = "soramux companion CLI")]
struct Cli {
    /// Target cluster (`x-cluster-id`); defaults to the local daemon.
    #[arg(
        long,
        global = true,
        env = "SORAMUX_CLUSTER_ID",
        default_value = "local"
    )]
    cluster: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Ask the human a question and (optionally) block until answered.
    Ask {
        question: String,
        /// Suggested answers shown as buttons.
        #[arg(long = "option")]
        options: Vec<String>,
        #[arg(long)]
        no_wait: bool,
    },
    /// Send or list inter-agent messages.
    #[command(subcommand)]
    Msg(MsgCommand),
    /// Report task progress to the parent / human.
    #[command(subcommand)]
    Task(TaskCommand),
    /// Delegate a sub-task to a new child session (optionally on another cluster).
    Delegate {
        prompt: String,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        worktree: bool,
    },
    /// Inspect and maintain `<repo>/.worktree/` worktrees.
    #[command(subcommand)]
    Worktree(WorktreeCommand),
    /// Run the stdio MCP server exposing coordination tools to agents.
    Mcp,
    /// Run as an ACP agent over stdio, so ACP editors (Zed, JetBrains, ...) can
    /// drive soramux-managed sessions.
    Acp,
}

#[derive(Debug, Subcommand)]
enum MsgCommand {
    Send {
        to_session: String,
        body: String,
    },
    List {
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
}

#[derive(Debug, Subcommand)]
enum TaskCommand {
    Report {
        /// progress | done | blocked | failed
        state: String,
        summary: String,
    },
}

#[derive(Debug, Subcommand)]
enum WorktreeCommand {
    List,
    Analyze,
    Prune {
        /// Actually delete (default is a dry run).
        #[arg(long)]
        apply: bool,
    },
    Lock {
        slug: String,
    },
    Unlock {
        slug: String,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let cluster = soramux_sdk::ClusterId::parse(&cli.cluster)?;
    let what = match cli.command {
        Command::Ask { .. } => "ask",
        Command::Msg(_) => "msg",
        Command::Task(_) => "task",
        Command::Delegate { .. } => "delegate",
        Command::Worktree(_) => "worktree",
        Command::Mcp => "mcp",
        Command::Acp => "acp",
    };
    Err(soramux_sdk::SdkError::NotImplemented(what))
        .map_err(|e| anyhow::anyhow!("{e} (cluster {cluster})"))
}
