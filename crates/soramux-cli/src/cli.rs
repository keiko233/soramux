//! Command-line surface (`soramux`), mapped to the Phase 1 RPC contract in
//! docs/standards/agent-prompt-template.md.

use clap::{Args, Parser, Subcommand, ValueEnum};
use soramux_sdk::{ClusterId, SdkError, v1};
use std::fmt;

/// `soramux` companion CLI.
#[derive(Debug, Parser)]
#[command(
    name = "soramux",
    version,
    about = "soramux companion CLI",
    long_about = "Companion CLI for soramuxd. Managed agents should rely on \
                  SORAMUX_SOCKET, SORAMUX_SESSION_TOKEN, SORAMUX_SESSION_ID and \
                  SORAMUX_CLUSTER_ID instead of passing them explicitly."
)]
pub struct Cli {
    /// Target cluster (`x-cluster-id`); defaults to `$SORAMUX_CLUSTER_ID` or `local`.
    #[arg(long, global = true, value_name = "ID")]
    pub cluster: Option<String>,

    /// Daemon socket / named pipe; defaults to `$SORAMUX_SOCKET` or the platform default.
    #[arg(long, global = true, value_name = "PATH")]
    pub socket: Option<String>,

    /// Scoped session token; defaults to `$SORAMUX_SESSION_TOKEN`.
    #[arg(long, global = true, value_name = "TOKEN")]
    pub token: Option<String>,

    /// Acting session id; defaults to `$SORAMUX_SESSION_ID`.
    #[arg(long, global = true, value_name = "ID")]
    pub session: Option<String>,

    /// Machine-readable JSON output for agents and scripts (`--json=false` disables
    /// the `SORAMUX_OUTPUT=json` default).
    #[arg(
        long,
        global = true,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        action = clap::ArgAction::Set
    )]
    pub json: Option<bool>,

    #[command(subcommand)]
    pub command: Command,
}

/// Phase 1 CLI commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Ask the human a question (non-blocking by default).
    Ask(AskArgs),
    /// Send or list inter-agent messages.
    #[command(subcommand)]
    Msg(MsgCommand),
    /// Report task progress to the parent / human.
    #[command(subcommand)]
    Task(TaskCommand),
    /// Delegate a sub-task to a new child session.
    Delegate(DelegateArgs),
    /// Orchestrator tooling: capabilities, managed top-level sessions, runtime mode.
    #[command(subcommand)]
    Orchestrator(OrchestratorCommand),
    /// Operator commands to start sessions and attach to their terminals (ADR 0010).
    #[command(subcommand)]
    Session(SessionCommand),
    /// Inspect and manage the agent catalog, ACP Registry, and custom agents (operator only).
    #[command(subcommand)]
    Agents(AgentsCommand),
    /// Inspect and maintain `<repo_root>/.worktree/`.
    #[command(subcommand)]
    Worktree(WorktreeCommand),
    /// Inspect and manage provider account profiles (operator only).
    #[command(subcommand)]
    Account(AccountCommand),
    /// Multi-cluster federation: identity, peers, pairing and health (operator only).
    #[command(subcommand)]
    Cluster(ClusterCommand),
    /// Run the stdio MCP server exposing coordination tools to agents.
    Mcp(McpArgs),
    /// Run as a northbound ACP agent over stdio (Phase 2).
    Acp,
    /// Inspect and manage per-profile agent tool integration (operator only, ADR 0015).
    #[command(subcommand)]
    Integrate(IntegrateCommand),
}

/// `soramux mcp` role-tier and surface options (ADR 0015 §4.1).
#[derive(Debug, Default, Args)]
pub struct McpArgs {
    /// Tool tier (`full` or `worker`); defaults to `$SORAMUX_MCP_TIER` or `full`.
    #[arg(long, value_name = "TIER", value_enum)]
    pub tier: Option<McpTierArg>,
    /// Eager tool surface; defaults to `$SORAMUX_MCP_SURFACE` or `all`.
    #[arg(long, value_name = "SURFACE", value_enum)]
    pub surface: Option<McpSurfaceArg>,
    /// Caller delegation depth (`0..=2`); defaults to `$SORAMUX_CALLER_DEPTH` or `0`.
    #[arg(long = "caller-depth", value_name = "DEPTH")]
    pub caller_depth: Option<u8>,
}

/// `soramux mcp --tier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum McpTierArg {
    /// Top-level session: every allowed tool.
    Full,
    /// Delegated subagent: block-task and mailbox tools only.
    Worker,
}

/// `soramux mcp --surface`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum McpSurfaceArg {
    /// List every allowed tool eagerly.
    All,
    /// Lean blocking/coordination surface.
    Core,
    /// Core tools plus `soramux_tool_search` / `soramux_tool_call`.
    Deferred,
}

/// Resolved `soramux mcp` role-tier and surface options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpOptions {
    /// Role tier.
    pub tier: McpTierArg,
    /// Eager surface.
    pub surface: McpSurfaceArg,
    /// Caller delegation depth (`0..=2`).
    pub caller_depth: u8,
}

impl Default for McpOptions {
    fn default() -> Self {
        Self {
            tier: McpTierArg::Full,
            surface: McpSurfaceArg::All,
            caller_depth: 0,
        }
    }
}

impl McpOptions {
    /// Resolves CLI flags over environment defaults.
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] for unknown env slugs or a depth outside `0..=2`.
    pub fn resolve(args: &McpArgs, env: impl Fn(&str) -> Option<String>) -> Result<Self, SdkError> {
        let tier = match args.tier {
            Some(tier) => tier,
            None => match env("SORAMUX_MCP_TIER").as_deref().map(str::trim) {
                None | Some("" | "full") => McpTierArg::Full,
                Some("worker") => McpTierArg::Worker,
                Some(other) => {
                    return Err(SdkError::InvalidArgument(format!(
                        "unknown SORAMUX_MCP_TIER `{other}`; expected full or worker"
                    )));
                }
            },
        };
        let surface = match args.surface {
            Some(surface) => surface,
            None => match env("SORAMUX_MCP_SURFACE").as_deref().map(str::trim) {
                None | Some("" | "all") => McpSurfaceArg::All,
                Some("core") => McpSurfaceArg::Core,
                Some("deferred") => McpSurfaceArg::Deferred,
                Some(other) => {
                    return Err(SdkError::InvalidArgument(format!(
                        "unknown SORAMUX_MCP_SURFACE `{other}`; expected all, core or deferred"
                    )));
                }
            },
        };
        let caller_depth = match args.caller_depth {
            Some(depth) => depth,
            None => match env("SORAMUX_CALLER_DEPTH").as_deref().map(str::trim) {
                None | Some("") => 0,
                Some(value) => value.parse::<u8>().map_err(|_| {
                    SdkError::InvalidArgument(format!(
                        "invalid SORAMUX_CALLER_DEPTH `{value}`; expected 0, 1 or 2"
                    ))
                })?,
            },
        };
        if caller_depth > 2 {
            return Err(SdkError::InvalidArgument(format!(
                "invalid caller depth {caller_depth}; expected 0, 1 or 2"
            )));
        }
        Ok(Self {
            tier,
            surface,
            caller_depth,
        })
    }

    /// Reads the server-side block timeout, default 45s, clamped to `1..=45`.
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] for a non-numeric value.
    pub fn block_timeout_secs(env: impl Fn(&str) -> Option<String>) -> Result<u64, SdkError> {
        let Some(raw) = env("SORAMUX_MCP_BLOCK_TIMEOUT_SECS") else {
            return Ok(45);
        };
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(45);
        }
        raw.parse::<u64>()
            .map(|value| value.clamp(1, 45))
            .map_err(|_| {
                SdkError::InvalidArgument(format!(
                    "invalid SORAMUX_MCP_BLOCK_TIMEOUT_SECS `{raw}`; expected 1..=45"
                ))
            })
    }
}

/// `soramux account ...`.
#[derive(Debug, Subcommand)]
pub enum AccountCommand {
    /// List account profiles with their cached status.
    List(AccountListArgs),
    /// Update an account profile.
    Update(AccountUpdateArgs),
    /// Probe one profile status, or every profile with `--all`.
    Check(AccountCheckArgs),
    /// Detect and import installed local built-in providers.
    Import(AccountImportArgs),
}

/// `soramux account list`.
#[derive(Debug, Args)]
pub struct AccountListArgs {
    /// Only return profiles for this provider.
    #[arg(long, value_name = "PROVIDER", value_enum)]
    pub provider: Option<ProviderArg>,
    /// Only return profiles with this canonical provider id (`codex`, `custom:<slug>`, …).
    #[arg(long = "provider-id", value_name = "ID")]
    pub provider_id: Option<String>,
    /// Only return enabled profiles.
    #[arg(long)]
    pub enabled: bool,
}

/// `soramux account update <PROFILE_ID>`.
#[derive(Debug, Args)]
pub struct AccountUpdateArgs {
    /// Account profile id.
    #[arg(value_name = "PROFILE_ID")]
    pub profile_id: Option<String>,
    /// New display name.
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,
    /// New 1–4 character Icon Rail badge (`""` clears it).
    #[arg(long = "short-badge", value_name = "BADGE")]
    pub short_badge: Option<String>,
    /// Enable or disable the profile (`--enabled true|false`).
    #[arg(long, action = clap::ArgAction::Set)]
    pub enabled: Option<bool>,
    /// Disable the profile.
    #[arg(long = "no-enabled", conflicts_with = "enabled")]
    pub no_enabled: bool,
    /// Allow or deny session-history usage scans (`--usage-access-enabled` /
    /// `--usage-access-enabled true|false`).
    #[arg(long = "usage-access-enabled", action = clap::ArgAction::Set)]
    pub usage_access_enabled: Option<bool>,
    /// Deny session-history usage scans for this profile.
    #[arg(
        long = "no-usage-access-enabled",
        conflicts_with = "usage_access_enabled"
    )]
    pub no_usage_access_enabled: bool,
    /// Per-instance executable override (`""` clears it).
    #[arg(long = "executable-path", value_name = "PATH")]
    pub executable_path: Option<String>,
    /// Shared provider home directory (`""` clears it).
    #[arg(long = "provider-home-dir", value_name = "DIR")]
    pub provider_home_dir: Option<String>,
    /// Isolated account config directory (`""` resets to the daemon-managed default).
    #[arg(long = "isolated-config-dir", value_name = "DIR")]
    pub isolated_config_dir: Option<String>,
    /// Replace the profile's launch args with these values.
    #[arg(long = "launch-arg", value_name = "ARG", allow_hyphen_values = true)]
    pub launch_args: Vec<String>,
    /// Extra environment variable (`KEY=VALUE`); replaces the profile's map when present.
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub env: Vec<String>,
}

/// `soramux account check`.
#[derive(Debug, Args)]
#[command(group(
    clap::ArgGroup::new("scope")
        .required(true)
        .args(["profile", "all"])
))]
pub struct AccountCheckArgs {
    /// Account profile id to check.
    #[arg(long, value_name = "ID")]
    pub profile: Option<String>,
    /// Check every account profile.
    #[arg(long)]
    pub all: bool,
    /// Bypass the cached status.
    #[arg(long)]
    pub force: bool,
}

/// `soramux account import`.
#[derive(Debug, Args)]
pub struct AccountImportArgs {
    /// Report detections without creating profiles.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
}

/// `soramux cluster ...`.
#[derive(Debug, Subcommand)]
pub enum ClusterCommand {
    /// Show this daemon's cluster id, version and Ed25519 federation identity.
    Info,
    /// List paired peers with online state and round-trip time.
    List,
    /// Pair with a peer daemon over Ed25519 mTLS. Pass the peer's pairing token with the global
    /// `--token` (or `--pairing-token` / `$SORAMUX_PAIRING_TOKEN`).
    Pair(PairArgs),
    /// Forget a peer (re-pair to accept a rotated key).
    Remove {
        /// Peer cluster id or alias.
        cluster_id: String,
    },
    /// Round-trip a health ping (add `--cluster <peer>` to ping a peer through this daemon).
    Ping,
    /// Show discovered per-profile agent models/efforts and capability provenance.
    Capabilities(CapabilitiesArgs),
    /// Bootstrap and pair a remote host over SSH in one step (ADR 0021).
    #[command(name = "ssh-bootstrap")]
    SshBootstrap(SshBootstrapArgs),
}

/// Transport mode for `soramux cluster ssh-bootstrap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SshPeerModeArg {
    /// Forward remote UDS over an SSH tunnel (zero remote TCP ports).
    Tunnel,
    /// Connect to a remote `--peer-listen` endpoint over `X25519MLKEM768` mTLS.
    #[value(name = "direct-mtls")]
    DirectMtls,
}

impl SshPeerModeArg {
    /// Maps the CLI flag to the protobuf `SshPeerMode` enum.
    #[must_use]
    pub const fn to_proto(self) -> v1::SshPeerMode {
        match self {
            Self::Tunnel => v1::SshPeerMode::SSH_PEER_MODE_SSH_TUNNEL,
            Self::DirectMtls => v1::SshPeerMode::SSH_PEER_MODE_DIRECT_MTLS,
        }
    }
}

/// `soramux cluster ssh-bootstrap`.
#[derive(Debug, Args)]
pub struct SshBootstrapArgs {
    /// SSH destination (`user@host` or `~/.ssh/config` host alias).
    #[arg(value_name = "DESTINATION")]
    pub destination: String,
    /// Optional SSH port override (`0` uses `~/.ssh/config` / default 22).
    #[arg(long, default_value_t = 0, value_name = "PORT")]
    pub port: u32,
    /// Local alias for the peer (usable as `--cluster` / `x-cluster-id`).
    #[arg(long, value_name = "NAME")]
    pub alias: Option<String>,
    /// Connection topology (`tunnel` or `direct-mtls`).
    #[arg(long, value_enum, value_name = "MODE")]
    pub mode: Option<SshPeerModeArg>,
    /// Remote `--peer-listen` address when `--mode direct-mtls` is selected.
    #[arg(long = "remote-peer-listen", value_name = "ADDR")]
    pub remote_peer_listen: Option<String>,
    /// Automatically install `soramuxd` on the remote host if missing.
    #[arg(long = "install-if-missing")]
    pub install_if_missing: bool,
}

/// `soramux cluster capabilities`.
#[derive(Debug, Args)]
pub struct CapabilitiesArgs {
    /// Restrict output to one provider.
    #[arg(long, value_name = "PROVIDER", value_enum)]
    pub provider: Option<ProviderArg>,
    /// Account profile id (empty selects the daemon's default profile without creating one).
    #[arg(long, value_name = "ID")]
    pub profile: Option<String>,
    /// Enqueue background probes and return immediately (`in_flight = true`).
    #[arg(long)]
    pub refresh: bool,
}

/// `soramux cluster pair`.
#[derive(Debug, Args)]
pub struct PairArgs {
    /// The peer's federation endpoint, e.g. `https://peer:7443`.
    #[arg(long, value_name = "URL")]
    pub endpoint: String,
    /// Local alias for the peer (usable as `--cluster` / `x-cluster-id`).
    #[arg(long, value_name = "NAME")]
    pub alias: Option<String>,
    /// The peer's Ed25519 public key (from `soramux cluster info` on the peer). Without it the
    /// key is fetched and its fingerprint printed: verify it out of band.
    #[arg(long, value_name = "KEY")]
    pub pubkey: Option<String>,
    /// Pairing token configured on the peer (`soramuxd --pairing-token`).
    #[arg(
        long = "pairing-token",
        value_name = "TOKEN",
        env = "SORAMUX_PAIRING_TOKEN",
        hide_env_values = true
    )]
    pub pairing_token: Option<String>,
}

/// `soramux ask ...` or `soramux ask resolve|list ...`.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct AskArgs {
    #[command(subcommand)]
    pub action: Option<AskCommand>,

    /// Raw JSON matching `soramux_ask_human`, or `-` for stdin.
    #[arg(long = "input-json", value_name = "JSON|")]
    pub input_json: Option<String>,

    /// Question text shown in the Ask Inbox (positional form).
    #[arg(value_name = "QUESTION")]
    pub question: Option<String>,

    /// Question text shown in the Ask Inbox (flag form used by the agent prompt).
    #[arg(long = "question", value_name = "TEXT", conflicts_with = "question")]
    pub question_flag: Option<String>,

    /// Suggested answer; repeat for multiple options.
    #[arg(long = "option", value_name = "OPTION")]
    pub options: Vec<String>,

    /// Wait for `ResolveAsk` and print the answer.
    #[arg(long, conflicts_with = "no_wait")]
    pub blocking: bool,

    /// Deadline for `--blocking` in seconds (unbounded when omitted).
    #[arg(long = "timeout-secs", value_name = "N")]
    pub timeout_secs: Option<u64>,

    /// Return immediately with the ask id (the default).
    #[arg(long = "no-wait", conflicts_with = "blocking")]
    pub no_wait: bool,
}

/// Operator commands for the Ask Inbox.
#[derive(Debug, Subcommand)]
pub enum AskCommand {
    /// Answer or cancel a pending ask.
    Resolve {
        /// Ask id returned by `soramux ask`.
        ask_id: String,
        /// Free-text answer (or elicitation JSON).
        #[arg(long, value_name = "TEXT")]
        answer: Option<String>,
        /// ACP permission option id.
        #[arg(long = "option-id", value_name = "ID")]
        option_id: Option<String>,
        /// Dismiss the ask.
        #[arg(long)]
        cancel: bool,
    },
    /// List unanswered asks.
    List,
}

/// Inter-agent messaging.
#[derive(Debug, Subcommand)]
pub enum MsgCommand {
    /// Send a message to another session.
    Send(SendArgs),
    /// List recent messages for a session (defaults to `--session`).
    List(ListArgs),
}

/// `soramux msg send`.
#[derive(Debug, Args)]
pub struct SendArgs {
    /// Raw JSON matching `soramux_send_message`, or `-` for stdin.
    #[arg(long = "input-json", value_name = "JSON|")]
    pub input_json: Option<String>,

    /// Recipient session id (positional form).
    #[arg(value_name = "TO_SESSION")]
    pub to_session: Option<String>,
    /// Message body (positional form).
    #[arg(value_name = "BODY")]
    pub body: Option<String>,
    /// Recipient session id (flag form used by the agent prompt).
    #[arg(long = "to-session", value_name = "ID", conflicts_with = "to_session")]
    pub to_session_flag: Option<String>,
    /// Message body (flag form used by the agent prompt).
    #[arg(long = "body", value_name = "TEXT", conflicts_with = "body")]
    pub body_flag: Option<String>,
    /// Recipient cluster id (empty means local).
    #[arg(long = "to-cluster", value_name = "ID")]
    pub to_cluster: Option<String>,
    /// Artifact path visible to the recipient; repeat for multiple.
    #[arg(long = "artifact", value_name = "PATH")]
    pub artifacts: Vec<String>,
}

impl SendArgs {
    /// The recipient session from either the positional or flag form.
    #[must_use]
    pub fn recipient(&self) -> Option<&str> {
        self.to_session
            .as_deref()
            .or(self.to_session_flag.as_deref())
    }

    /// The message body from either the positional or flag form.
    #[must_use]
    pub fn message_body(&self) -> Option<&str> {
        self.body.as_deref().or(self.body_flag.as_deref())
    }
}

/// `soramux msg list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Maximum number of messages to return.
    #[arg(long, value_name = "N", default_value_t = 20)]
    pub limit: u32,
}

/// Task status reporting.
#[derive(Debug, Subcommand)]
pub enum TaskCommand {
    /// Report progress / completion / failure.
    Report(ReportArgs),
    /// Read one delegated task (marks a finished result as delivered).
    Status(TaskStatusArgs),
    /// Cancel a delegated task and stop its child session.
    Cancel(TaskCancelArgs),
    /// List the subagents this session delegated to.
    List(TaskListArgs),
}

/// `soramux task status`.
#[derive(Debug, Args)]
pub struct TaskStatusArgs {
    /// Delegated task id.
    #[arg(value_name = "TASK_ID")]
    pub task_id: String,
}

/// `soramux task cancel`.
#[derive(Debug, Args)]
pub struct TaskCancelArgs {
    /// Delegated task id.
    #[arg(value_name = "TASK_ID")]
    pub task_id: String,
    /// Reason recorded on the task.
    #[arg(long, value_name = "TEXT", default_value = "")]
    pub reason: String,
    /// Remove the child's worktree when clean.
    #[arg(long)]
    pub cleanup_worktree: bool,
}

/// `soramux task list`.
#[derive(Debug, Args)]
pub struct TaskListArgs {
    /// Include finished tasks.
    #[arg(long)]
    pub include_finished: bool,
}

/// `soramux orchestrator ...`.
#[derive(Debug, Subcommand)]
#[expect(
    clippy::large_enum_variant,
    reason = "clap subcommand args are parsed once at startup"
)]
pub enum OrchestratorCommand {
    /// Show providers, account profiles, cached models/efforts and allowed runtime modes.
    Capabilities(OrchestratorCapabilitiesArgs),
    /// Managed top-level sessions launched by this session.
    #[command(subcommand)]
    Session(ManagedSessionCommand),
}

/// `soramux integrate ...` (ADR 0015 §8.1, operator only).
#[derive(Debug, Subcommand)]
pub enum IntegrateCommand {
    /// Show configured/recommended/effective integration for one or more profiles.
    Status(IntegrateStatusArgs),
    /// Persist a mode/surface and materialize managed skills.
    Install(IntegrateInstallArgs),
    /// Remove soramux-managed artifacts from the selected scope.
    Uninstall(IntegrateUninstallArgs),
    /// Aggregate artifact health, overlaps and Codex sandbox warnings.
    Doctor(IntegrateDoctorArgs),
}

/// Profile/provider selection shared by `soramux integrate` subcommands.
#[derive(Debug, Default, Args)]
#[command(group(
    clap::ArgGroup::new("target")
        .required(true)
        .multiple(true)
        .args(["profile", "provider_id", "all"])
))]
pub struct IntegrateTargetArgs {
    /// Account profile id.
    #[arg(long, value_name = "ID")]
    pub profile: Option<String>,
    /// Select every profile of this canonical provider id.
    #[arg(long = "provider-id", value_name = "ID")]
    pub provider_id: Option<String>,
    /// Select every account profile.
    #[arg(long)]
    pub all: bool,
}

/// `soramux integrate status`.
#[derive(Debug, Args)]
pub struct IntegrateStatusArgs {
    #[command(flatten)]
    pub target: IntegrateTargetArgs,
}

/// `soramux integrate install`.
#[derive(Debug, Args)]
pub struct IntegrateInstallArgs {
    #[command(flatten)]
    pub target: IntegrateTargetArgs,
    /// Tool integration mode (`auto`, `hybrid`, `mcp`, `skill-cli`, `prompt-cli`, `disabled`);
    /// omitted means provider-recommended (`INSTALL_RECOMMENDED`). Passing `--mode`
    /// or `--mcp-surface` persists the requested value with `APPLY_MODE`.
    #[arg(long, value_name = "MODE")]
    pub mode: Option<String>,
    /// MCP surface (`auto`, `all`, `core`, `deferred`); omitted keeps the profile value.
    #[arg(long = "mcp-surface", value_name = "SURFACE")]
    pub mcp_surface: Option<String>,
    /// Install into the profile's isolated config dir (default) or explicitly into host home.
    #[arg(long, value_name = "SCOPE", value_enum, default_value_t = IntegrateScopeArg::Profile)]
    pub scope: IntegrateScopeArg,
    /// Report planned actions without writing anything.
    #[arg(long)]
    pub dry_run: bool,
}

/// `soramux integrate uninstall`.
#[derive(Debug, Args)]
pub struct IntegrateUninstallArgs {
    #[command(flatten)]
    pub target: IntegrateTargetArgs,
    /// Remove from the profile's isolated config dir (default) or the host home.
    #[arg(long, value_name = "SCOPE", value_enum, default_value_t = IntegrateScopeArg::Profile)]
    pub scope: IntegrateScopeArg,
    /// Report planned removals without writing anything.
    #[arg(long)]
    pub dry_run: bool,
}

/// `soramux integrate doctor`.
#[derive(Debug, Args)]
pub struct IntegrateDoctorArgs {
    #[command(flatten)]
    pub target: IntegrateTargetArgs,
}

/// Tool-integration scope accepted by `soramux integrate`.
///
/// `doctor` exit semantics: `0` clean or warnings only, `7` at least one
/// blocking/corrective finding (missing/outdated/unmanaged-conflict artifact).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum IntegrateScopeArg {
    /// The profile's isolated config directory (never mutates the host home).
    Profile,
    /// Explicit host provider home (Skills only in v1).
    Host,
}

/// `soramux orchestrator capabilities`.
#[derive(Debug, Args)]
pub struct OrchestratorCapabilitiesArgs {
    /// Case-insensitive filter on provider / model.
    #[arg(long, value_name = "TEXT", default_value = "")]
    pub search: String,
}

/// `soramux orchestrator session ...`.
#[derive(Debug, Subcommand)]
#[expect(
    clippy::large_enum_variant,
    reason = "clap subcommand args are parsed once at startup"
)]
pub enum ManagedSessionCommand {
    /// Launch an independent top-level session.
    Launch(ManagedSessionLaunchArgs),
    /// List top-level sessions (optionally including subagents / stopped ones).
    List(ManagedSessionListArgs),
    /// Read a session's metadata, subagents and the tail of its assistant text.
    Read(ManagedSessionReadArgs),
    /// Send a follow-up prompt to a top-level session.
    Send(ManagedSessionSendArgs),
    /// Interrupt the active turn (or stop the session).
    Cancel(ManagedSessionCancelArgs),
    /// Change a live session's runtime permission mode.
    RuntimeMode(ManagedSessionRuntimeModeArgs),
}

/// `soramux orchestrator session launch`.
#[derive(Debug, Args)]
pub struct ManagedSessionLaunchArgs {
    /// Raw JSON matching `soramux_session_launch`, or `-` for stdin.
    #[arg(long = "input-json", value_name = "JSON|")]
    pub input_json: Option<String>,

    /// Initial prompt for the new session.
    #[arg(value_name = "PROMPT")]
    pub prompt: Option<String>,
    /// Registered project id (defaults to the caller's project).
    #[arg(long, value_name = "ID")]
    pub project: Option<String>,
    /// Canonical provider id (defaults to the caller's provider).
    #[arg(long = "provider-id", value_name = "ID")]
    pub provider_id: Option<String>,
    /// Account profile id.
    #[arg(long, value_name = "ID")]
    pub profile: Option<String>,
    /// Model id.
    #[arg(long, value_name = "ID")]
    pub model: Option<String>,
    /// Reasoning effort id.
    #[arg(long = "effort", value_name = "ID")]
    pub reasoning_effort: Option<String>,
    /// Runtime mode slug (`approval-required`, `auto-accept-edits`, `auto`, `full-access`).
    #[arg(long = "runtime-mode", value_name = "MODE")]
    pub runtime_mode: Option<String>,
    /// Interaction mode (`inherit`, `default`, `plan`).
    #[arg(long = "interaction-mode", value_name = "MODE")]
    pub interaction_mode: Option<String>,
    /// Workspace strategy (`current` or `worktree`).
    #[arg(long, value_name = "STRATEGY")]
    pub workspace: Option<String>,
    /// Base branch for `--workspace worktree`.
    #[arg(long, value_name = "BRANCH")]
    pub base_branch: Option<String>,
    /// Session title.
    #[arg(long, value_name = "TEXT")]
    pub title: Option<String>,
    /// Idempotency key.
    #[arg(long, value_name = "KEY")]
    pub client_request_id: Option<String>,
}

/// `soramux orchestrator session list`.
#[derive(Debug, Args)]
pub struct ManagedSessionListArgs {
    /// Registered project id filter.
    #[arg(long, value_name = "ID")]
    pub project: Option<String>,
    /// Include stopped sessions.
    #[arg(long)]
    pub include_stopped: bool,
    /// Include delegated subagent sessions.
    #[arg(long = "include-subagents")]
    pub include_subagents: bool,
}

/// `soramux orchestrator session read`.
#[derive(Debug, Args)]
pub struct ManagedSessionReadArgs {
    /// Session id.
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
    /// Maximum assistant-text excerpt size (default 4000).
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub max_transcript_chars: u32,
}

/// `soramux orchestrator session send`.
#[derive(Debug, Args)]
pub struct ManagedSessionSendArgs {
    /// Session id.
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
    /// Prompt text.
    #[arg(value_name = "TEXT")]
    pub text: String,
}

/// `soramux orchestrator session cancel`.
#[derive(Debug, Args)]
pub struct ManagedSessionCancelArgs {
    /// Session id.
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
    /// Stop the session instead of only cancelling the active turn.
    #[arg(long)]
    pub stop: bool,
}

/// `soramux orchestrator session runtime-mode`.
#[derive(Debug, Args)]
pub struct ManagedSessionRuntimeModeArgs {
    /// Session id.
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
    /// Runtime mode slug (`approval-required`, `auto-accept-edits`, `auto`, `full-access`).
    #[arg(value_name = "MODE")]
    pub mode: String,
}

/// `soramux task report`.
#[derive(Debug, Args)]
pub struct ReportArgs {
    /// Raw JSON matching `soramux_report_task_status`, or `-` for stdin.
    #[arg(long = "input-json", value_name = "JSON|")]
    pub input_json: Option<String>,

    /// Task state (positional form).
    #[arg(value_name = "STATE", value_enum)]
    pub state: Option<TaskState>,
    /// One-line summary of what changed or what is blocking (positional form).
    #[arg(value_name = "SUMMARY")]
    pub summary: Option<String>,
    /// Task state (flag form used by the agent prompt).
    #[arg(
        long = "state",
        value_name = "STATE",
        value_enum,
        conflicts_with = "state"
    )]
    pub state_flag: Option<TaskState>,
    /// One-line summary (flag form used by the agent prompt).
    #[arg(long = "summary", value_name = "TEXT", conflicts_with = "summary")]
    pub summary_flag: Option<String>,
    /// Artifact path a reviewer needs; repeat for multiple.
    #[arg(long = "artifact", value_name = "PATH")]
    pub artifacts: Vec<String>,
}

impl ReportArgs {
    /// The task state from either the positional or flag form.
    #[must_use]
    pub fn task_state(&self) -> Option<TaskState> {
        self.state.or(self.state_flag)
    }

    /// The summary from either the positional or flag form.
    #[must_use]
    pub fn task_summary(&self) -> Option<&str> {
        self.summary.as_deref().or(self.summary_flag.as_deref())
    }
}

/// The four Phase 1 task states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TaskState {
    /// Work is ongoing.
    Progress,
    /// Work is complete.
    Done,
    /// Work cannot proceed without input.
    Blocked,
    /// Work failed.
    Failed,
}

impl TaskState {
    /// Wire value used by `ReportTaskStatusRequest.state`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Progress => "progress",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
        }
    }

    /// Parses the wire value accepted by the daemon.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "progress" => Some(Self::Progress),
            "done" => Some(Self::Done),
            "blocked" => Some(Self::Blocked),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// `soramux delegate`.
#[derive(Debug, Args)]
pub struct DelegateArgs {
    /// Raw JSON matching `soramux_delegate_task`, or `-` for stdin.
    #[arg(long = "input-json", value_name = "JSON|")]
    pub input_json: Option<String>,

    /// Task prompt for the child session (positional form).
    #[arg(value_name = "PROMPT")]
    pub prompt: Option<String>,
    /// Task prompt for the child session (flag form used by the agent prompt).
    #[arg(long = "prompt", value_name = "TEXT", conflicts_with = "prompt")]
    pub prompt_flag: Option<String>,
    /// Agent provider (claude-code, codex, antigravity, opencode, cursor, custom).
    #[arg(long, value_name = "PROVIDER")]
    pub provider: Option<ProviderArg>,
    /// Canonical provider id (`claude_code`, `registry:<id>`, `custom:<slug>`, `terminal`);
    /// takes precedence over `--provider`.
    #[arg(long = "provider-id", value_name = "ID")]
    pub provider_id: Option<String>,
    /// Account profile id.
    #[arg(long, value_name = "ID")]
    pub profile: Option<String>,
    /// Runtime (host, podman, docker, apple-container, wsl, win-sandbox, kubernetes).
    #[arg(long, value_name = "RUNTIME")]
    pub runtime: Option<RuntimeArg>,
    /// Registered project id.
    #[arg(long, value_name = "ID")]
    pub project: Option<String>,
    /// Place the child session on another cluster.
    #[arg(long = "target-cluster", value_name = "ID")]
    pub target_cluster: Option<String>,
    /// Create an isolated worktree for the child session.
    #[arg(long)]
    pub worktree: bool,
    /// Model id (defaults to the parent's model).
    #[arg(long, value_name = "ID")]
    pub model: Option<String>,
    /// Reasoning effort id (defaults to the target model's default).
    #[arg(long = "effort", value_name = "ID")]
    pub reasoning_effort: Option<String>,
    /// Delegate role (`implementation`, `research`, `review`, `design`, `test`, `general`).
    #[arg(long, value_name = "ROLE")]
    pub role: Option<String>,
    /// Isolation (`shared` or `worktree`); defaults to `shared`.
    #[arg(long, value_name = "ISOLATION")]
    pub isolation: Option<String>,
    /// Delegation mode (`async` or `wait`); async wakes the parent automatically.
    #[arg(long, value_name = "MODE")]
    pub mode: Option<String>,
    /// `wait` timeout in milliseconds (max 60000).
    #[arg(long, value_name = "MS")]
    pub timeout_ms: Option<u32>,
    /// Child runtime mode slug (`approval-required`, `auto-accept-edits`, `auto`, `full-access`,
    /// `inherit`).
    #[arg(long = "runtime-mode", value_name = "MODE")]
    pub runtime_mode: Option<String>,
    /// Interaction mode (`inherit`, `default`, `plan`).
    #[arg(long = "interaction-mode", value_name = "MODE")]
    pub interaction_mode: Option<String>,
    /// Task title shown in the parent transcript.
    #[arg(long, value_name = "TEXT")]
    pub title: Option<String>,
    /// Idempotency key: retrying with the same key returns the existing task.
    #[arg(long, value_name = "KEY")]
    pub client_request_id: Option<String>,
}

impl DelegateArgs {
    /// The child task prompt from either the positional or flag form.
    #[must_use]
    pub fn task_prompt(&self) -> Option<&str> {
        self.prompt.as_deref().or(self.prompt_flag.as_deref())
    }
}

/// `soramux session ...` (operator only).
#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// Start a session in a registered project (optional profile, worktree, and terminal mode).
    Create(SessionCreateArgs),
    /// Attach the current terminal to a session's operator shell (`PTY_KIND_TERMINAL`).
    Attach(TerminalAttachArgs),
}

/// `soramux session create`.
#[derive(Debug, Args)]
pub struct SessionCreateArgs {
    /// Registered project id (required unless `--no-project` is passed for scratch space).
    #[arg(long, value_name = "ID")]
    pub project: Option<String>,
    /// Canonical provider id (`claude_code`, `codex`, `registry:<id>`, `custom:<slug>`,
    /// `terminal`); takes precedence over `--provider`.
    #[arg(long = "provider-id", value_name = "ID")]
    pub provider_id: Option<String>,
    /// Agent provider enum (`claude-code`, `codex`, `antigravity`, `opencode`, `cursor`, `custom`).
    #[arg(long, value_name = "PROVIDER", value_enum)]
    pub provider: Option<ProviderArg>,
    /// Session title (defaults to the provider id / "terminal").
    #[arg(long, value_name = "TEXT")]
    pub title: Option<String>,
    /// Account profile id; terminal sessions accept a profile of any provider.
    #[arg(long, value_name = "ID")]
    pub profile: Option<String>,
    /// Transport: `acp` (default for agents), `terminal` (standalone operator shell), or the
    /// deprecated `pty` escape hatch. Omit to use the catalog entry's default.
    #[arg(long, value_name = "TRANSPORT", value_enum)]
    pub transport: Option<TransportArg>,
    /// Runtime (host, podman, docker, apple-container, wsl, win-sandbox, kubernetes).
    #[arg(long, value_name = "RUNTIME", value_enum)]
    pub runtime: Option<RuntimeArg>,
    /// Create an isolated worktree under `<repo_root>/.worktree/<slug>`.
    #[arg(long)]
    pub worktree: bool,
    /// Branch name for the new worktree.
    #[arg(long = "branch", value_name = "NAME")]
    pub branch: Option<String>,
    /// Initial prompt for ACP sessions (rejected for terminal sessions).
    #[arg(long, value_name = "TEXT")]
    pub prompt: Option<String>,
    /// Ad-hoc custom command (ACP entrypoint when `--transport acp`, shell otherwise).
    #[arg(long = "command", value_name = "CMD")]
    pub custom_command: Option<String>,
}

/// Transport names accepted by `soramux session create --transport`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TransportArg {
    /// Agent Client Protocol (default for agents).
    Acp,
    /// Standalone operator shell in the session directory.
    Terminal,
    /// Deprecated explicit raw-TUI PTY escape hatch.
    Pty,
}

impl TransportArg {
    /// Maps to the protobuf enum.
    #[must_use]
    pub fn to_proto(self) -> v1::AgentTransport {
        match self {
            Self::Acp => v1::AgentTransport::Acp,
            Self::Terminal => v1::AgentTransport::Terminal,
            Self::Pty => v1::AgentTransport::Pty,
        }
    }
}

/// `soramux session attach`.
#[derive(Debug, Args)]
pub struct TerminalAttachArgs {
    /// Session id (positional form).
    #[arg(value_name = "SESSION_ID")]
    pub session_id: Option<String>,
    /// Session id (flag form).
    #[arg(long = "session-id", value_name = "ID", conflicts_with = "session_id")]
    pub session_id_flag: Option<String>,
    /// Attach to the legacy agent-TUI PTY instead of the operator shell (only valid on
    /// `AGENT_TRANSPORT_PTY` sessions).
    #[arg(long = "agent-tui", conflicts_with = "terminal")]
    pub agent_tui: bool,
    /// Attach to the operator shell (`PTY_KIND_TERMINAL`) — the default.
    #[arg(long)]
    pub terminal: bool,
}

impl TerminalAttachArgs {
    /// The session id from either the positional or flag form.
    #[must_use]
    pub fn target_session(&self) -> Option<&str> {
        self.session_id
            .as_deref()
            .or(self.session_id_flag.as_deref())
    }
}

/// `soramux agents ...` (operator only, ADR 0010).
#[derive(Debug, Subcommand)]
pub enum AgentsCommand {
    /// List catalog rows with provider id, resolution source, default transport, and install hint.
    List(AgentsListArgs),
    /// Re-read `<data_dir>/agents.toml` and rebuild the catalog.
    Reload,
    /// Install a pinned built-in or ACP Registry adapter and follow progress to completion.
    Install(AgentsInstallArgs),
    /// ACP Registry operations.
    #[command(subcommand)]
    Registry(RegistryCommand),
    /// SQLite custom-agent operations.
    #[command(subcommand)]
    Custom(CustomAgentCommand),
}

/// `soramux agents list`.
#[derive(Debug, Args)]
pub struct AgentsListArgs {
    /// Restrict output to one canonical provider id.
    #[arg(long = "provider-id", value_name = "ID")]
    pub provider_id: Option<String>,
    /// Restrict output to one agent provider enum.
    #[arg(long, value_name = "PROVIDER", value_enum)]
    pub provider: Option<ProviderArg>,
}

/// `soramux agents install`.
#[derive(Debug, Args)]
pub struct AgentsInstallArgs {
    /// Agent id: built-in (`claude_code`, `codex`) or ACP Registry id (an optional `registry:`
    /// prefix is accepted).
    #[arg(value_name = "AGENT")]
    pub agent: String,
    /// Exact version to install (defaults to the compiled-in pin / registry latest).
    #[arg(long, value_name = "VERSION")]
    pub version: Option<String>,
    /// Accept a registry binary that omits its SHA-256 digest.
    #[arg(long = "allow-unverified")]
    pub allow_unverified: bool,
}

/// `soramux agents registry ...`.
#[derive(Debug, Subcommand)]
pub enum RegistryCommand {
    /// Fetch and cache the ACP Registry, then print its entries.
    Sync,
    /// List cached ACP Registry entries, optionally filtered by substring.
    List(RegistryListArgs),
}

/// `soramux agents registry list`.
#[derive(Debug, Args)]
pub struct RegistryListArgs {
    /// Substring filter over registry id, name, and description.
    #[arg(long, value_name = "TEXT")]
    pub query: Option<String>,
}

/// `soramux agents custom ...`.
#[derive(Debug, Subcommand)]
pub enum CustomAgentCommand {
    /// Create or replace a custom agent (`provider_id = "custom:<slug>"`).
    Upsert(CustomUpsertArgs),
    /// Remove a custom agent by slug.
    Remove(CustomRemoveArgs),
}

/// `soramux agents custom upsert`.
#[derive(Debug, Args)]
pub struct CustomUpsertArgs {
    /// Slug forming `custom:<slug>` (`^[a-z0-9][a-z0-9._-]{0,63}$`).
    #[arg(value_name = "SLUG")]
    pub slug: String,
    /// Human-readable name (defaults to the slug).
    #[arg(long = "name", value_name = "TEXT")]
    pub display_name: Option<String>,
    /// Transport for the custom agent: `acp` or `terminal`.
    #[arg(long, value_name = "TRANSPORT", value_enum, default_value_t = CustomTransportArg::Acp)]
    pub transport: CustomTransportArg,
    /// Command argv; repeat the flag for multiple arguments (e.g. `--command node --command
    /// agent.js`).
    #[arg(
        long = "command",
        value_name = "ARG",
        required = true,
        allow_hyphen_values = true
    )]
    pub command: Vec<String>,
    /// Environment variable (`KEY=VALUE`); repeat for multiple.
    #[arg(long = "env", value_name = "KEY=VALUE")]
    pub env: Vec<String>,
    /// Config-dir environment variable (defaults to `XDG_CONFIG_HOME`).
    #[arg(long = "config-dir-env", value_name = "NAME")]
    pub config_dir_env: Option<String>,
}

/// Custom-agent transport names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CustomTransportArg {
    /// ACP agent launched over stdio.
    Acp,
    /// Standalone operator shell command.
    Terminal,
}

impl CustomTransportArg {
    /// Maps to the protobuf enum.
    #[must_use]
    pub fn to_proto(self) -> v1::AgentTransport {
        match self {
            Self::Acp => v1::AgentTransport::Acp,
            Self::Terminal => v1::AgentTransport::Terminal,
        }
    }
}

/// `soramux agents custom remove`.
#[derive(Debug, Args)]
pub struct CustomRemoveArgs {
    /// Slug to remove (the `custom:` prefix is optional).
    #[arg(value_name = "SLUG")]
    pub slug: String,
}

/// Agent provider names accepted by `--provider`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProviderArg {
    /// Claude Code.
    ClaudeCode,
    /// Codex CLI.
    Codex,
    /// Google Antigravity (`agy`).
    Antigravity,
    /// `OpenCode`.
    Opencode,
    /// Cursor.
    Cursor,
    /// User-defined provider.
    Custom,
}

impl ProviderArg {
    /// Maps to the protobuf enum.
    #[must_use]
    pub fn to_proto(self) -> v1::AgentProvider {
        match self {
            Self::ClaudeCode => v1::AgentProvider::ClaudeCode,
            Self::Codex => v1::AgentProvider::Codex,
            Self::Antigravity => v1::AgentProvider::Antigravity,
            Self::Opencode => v1::AgentProvider::Opencode,
            Self::Cursor => v1::AgentProvider::Cursor,
            Self::Custom => v1::AgentProvider::Custom,
        }
    }
}

/// Runtime names accepted by `--runtime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RuntimeArg {
    /// Bare-metal host process.
    Host,
    /// Rootless Podman.
    Podman,
    /// Docker.
    Docker,
    /// macOS 26+ Apple Container.
    AppleContainer,
    /// WSL2 / wslc.
    Wsl,
    /// Windows Sandbox.
    WinSandbox,
    /// Kubernetes (reserved).
    Kubernetes,
}

impl RuntimeArg {
    /// Maps to the protobuf enum.
    #[must_use]
    pub fn to_proto(self) -> v1::RuntimeKind {
        match self {
            Self::Host => v1::RuntimeKind::Host,
            Self::Podman => v1::RuntimeKind::Podman,
            Self::Docker => v1::RuntimeKind::Docker,
            Self::AppleContainer => v1::RuntimeKind::AppleContainer,
            Self::Wsl => v1::RuntimeKind::Wsl,
            Self::WinSandbox => v1::RuntimeKind::WinSandbox,
            Self::Kubernetes => v1::RuntimeKind::Kubernetes,
        }
    }
}

/// Worktree management.
#[derive(Debug, Subcommand)]
pub enum WorktreeCommand {
    /// Compact worktree table for one project.
    List(ProjectArgs),
    /// Detailed disk / dirty / unmerged / orphan report.
    Analyze(ProjectArgs),
    /// Remove orphaned/clean worktrees (dry run unless `--apply`).
    Prune(PruneArgs),
    /// Lock a worktree so prune/cleanup never removes it.
    Lock(LockArgs),
    /// Remove a worktree lock.
    Unlock(UnlockArgs),
}

/// `--project <id>`.
#[derive(Debug, Args)]
pub struct ProjectArgs {
    /// Registered project id.
    #[arg(long, value_name = "ID")]
    pub project: String,
}

/// `soramux worktree prune`.
#[derive(Debug, Args)]
pub struct PruneArgs {
    /// Registered project id.
    #[arg(long, value_name = "ID")]
    pub project: String,
    /// Keep the default dry-run behaviour (explicit form).
    #[arg(long = "dry-run", conflicts_with = "apply")]
    pub dry_run: bool,
    /// Actually delete worktrees (default is a dry run).
    #[arg(long)]
    pub apply: bool,
    /// Also remove dirty worktrees (never removes locked ones).
    #[arg(long = "include-dirty")]
    pub include_dirty: bool,
}

/// `soramux worktree lock`.
#[derive(Debug, Args)]
pub struct LockArgs {
    /// Worktree slug (`<repo_root>/.worktree/<slug>`).
    pub slug: String,
    /// Registered project id.
    #[arg(long, value_name = "ID")]
    pub project: String,
    /// Reason recorded by `git worktree lock`.
    #[arg(long, value_name = "TEXT")]
    pub reason: Option<String>,
}

/// `soramux worktree unlock`.
#[derive(Debug, Args)]
pub struct UnlockArgs {
    /// Worktree slug (`<repo_root>/.worktree/<slug>`).
    pub slug: String,
    /// Registered project id.
    #[arg(long, value_name = "ID")]
    pub project: String,
}

/// Resolved global options, including environment fallbacks.
#[derive(Clone, PartialEq, Eq)]
pub struct GlobalOptions {
    /// Target cluster.
    pub cluster: ClusterId,
    /// Socket / named-pipe override.
    pub socket: Option<String>,
    /// Scoped session token.
    pub token: Option<String>,
    /// Acting session id.
    pub session: Option<String>,
    /// Whether output should be JSON.
    pub json: bool,
}

impl GlobalOptions {
    /// Resolves flags with environment fallbacks.
    ///
    /// Explicit flags win; then `SORAMUX_CLUSTER_ID`, `SORAMUX_SOCKET`,
    /// `SORAMUX_SESSION_TOKEN` and `SORAMUX_SESSION_ID`; then `local` for the
    /// cluster and the platform default for the socket. `--json=false` overrides
    /// `SORAMUX_OUTPUT=json`.
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] when the cluster id is malformed.
    pub fn resolve(cli: &Cli, env: impl Fn(&str) -> Option<String>) -> Result<Self, SdkError> {
        let cluster_raw = cli
            .cluster
            .clone()
            .or_else(|| env("SORAMUX_CLUSTER_ID"))
            .unwrap_or_else(|| "local".to_owned());
        let cluster = ClusterId::parse(&cluster_raw)
            .map_err(|error| SdkError::InvalidArgument(error.to_string()))?;
        let socket = cli
            .socket
            .clone()
            .or_else(|| env("SORAMUX_SOCKET"))
            .filter(|value| !value.trim().is_empty());
        let token = cli
            .token
            .clone()
            .or_else(|| env("SORAMUX_SESSION_TOKEN"))
            .filter(|value| !value.is_empty());
        let session = cli
            .session
            .clone()
            .or_else(|| env("SORAMUX_SESSION_ID"))
            .filter(|value| !value.is_empty());
        Ok(Self {
            cluster,
            socket,
            token,
            session,
            json: cli.json.unwrap_or_else(|| {
                env("SORAMUX_OUTPUT").is_some_and(|value| value.trim().eq_ignore_ascii_case("json"))
            }),
        })
    }

    /// Resolves flags from the process environment.
    ///
    /// # Errors
    /// See [`Self::resolve`].
    pub fn from_process_env(cli: &Cli) -> Result<Self, SdkError> {
        Self::resolve(cli, |key| std::env::var(key).ok())
    }

    /// The acting session id, or a usage error explaining how to set it.
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] when no session id is configured.
    pub fn require_session(&self) -> Result<&str, SdkError> {
        self.session.as_deref().ok_or_else(|| {
            SdkError::InvalidArgument(
                "no session id: pass --session or set SORAMUX_SESSION_ID".to_owned(),
            )
        })
    }
}

impl fmt::Debug for GlobalOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlobalOptions")
            .field("cluster", &self.cluster)
            .field("socket", &self.socket)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("session", &self.session)
            .field("json", &self.json)
            .finish()
    }
}

/// Parses an MCP `state` string into a [`TaskState`].
#[must_use]
pub fn parse_task_state(value: &str) -> Option<TaskState> {
    TaskState::parse(value)
}

/// Parses a runtime-mode slug into the protobuf enum (`""` / `inherit` → `UNSPECIFIED`).
#[must_use]
pub fn parse_runtime_mode_slug(value: &str) -> Option<v1::RuntimeMode> {
    match soramux_core::orchestration::parse_runtime_mode_slug(value)? {
        soramux_core::proto::RuntimeMode::RUNTIME_MODE_UNSPECIFIED => {
            Some(v1::RuntimeMode::Unspecified)
        }
        soramux_core::proto::RuntimeMode::RUNTIME_MODE_APPROVAL_REQUIRED => {
            Some(v1::RuntimeMode::ApprovalRequired)
        }
        soramux_core::proto::RuntimeMode::RUNTIME_MODE_AUTO_ACCEPT_EDITS => {
            Some(v1::RuntimeMode::AutoAcceptEdits)
        }
        soramux_core::proto::RuntimeMode::RUNTIME_MODE_AUTO => Some(v1::RuntimeMode::Auto),
        soramux_core::proto::RuntimeMode::RUNTIME_MODE_FULL_ACCESS => {
            Some(v1::RuntimeMode::FullAccess)
        }
    }
}

/// Parses a task-isolation slug (`shared` / `worktree`); `""` → `UNSPECIFIED`.
#[must_use]
pub fn parse_task_isolation_slug(value: &str) -> Option<v1::TaskIsolation> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "inherit" | "unspecified" => Some(v1::TaskIsolation::Unspecified),
        "shared" => Some(v1::TaskIsolation::Shared),
        "worktree" => Some(v1::TaskIsolation::Worktree),
        _ => None,
    }
}

/// Parses a delegate-mode slug (`async` / `wait`); `""` → `ASYNC` (the default).
#[must_use]
pub fn parse_delegate_mode_slug(value: &str) -> Option<v1::DelegateMode> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "async" => Some(v1::DelegateMode::Async),
        "wait" => Some(v1::DelegateMode::Wait),
        _ => None,
    }
}

/// Parses an MCP/provider string into a protobuf [`v1::AgentProvider`].
#[must_use]
pub fn parse_provider(value: &str) -> Option<v1::AgentProvider> {
    match value {
        "claude-code" | "claude" => Some(v1::AgentProvider::ClaudeCode),
        "codex" => Some(v1::AgentProvider::Codex),
        "antigravity" | "agy" => Some(v1::AgentProvider::Antigravity),
        "opencode" => Some(v1::AgentProvider::Opencode),
        "cursor" => Some(v1::AgentProvider::Cursor),
        "custom" => Some(v1::AgentProvider::Custom),
        _ => None,
    }
}

/// Parses an MCP/runtime string into a protobuf [`v1::RuntimeKind`].
#[must_use]
pub fn parse_runtime(value: &str) -> Option<v1::RuntimeKind> {
    match value {
        "host" => Some(v1::RuntimeKind::Host),
        "podman" => Some(v1::RuntimeKind::Podman),
        "docker" => Some(v1::RuntimeKind::Docker),
        "apple-container" => Some(v1::RuntimeKind::AppleContainer),
        "wsl" => Some(v1::RuntimeKind::Wsl),
        "win-sandbox" => Some(v1::RuntimeKind::WinSandbox),
        "kubernetes" => Some(v1::RuntimeKind::Kubernetes),
        _ => None,
    }
}

/// `soramux ask --input-json` payload; mirrors the MCP `soramux_ask_human` params.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskInputJson {
    /// Question to show the human in the Ask Inbox.
    pub question: String,
    /// Suggested answers rendered as buttons.
    #[serde(default)]
    pub options: Vec<String>,
    /// Suggested answers under the MCP parameter name.
    #[serde(default)]
    pub suggested_options: Vec<String>,
    /// Wait for the human's answer instead of returning the ask id immediately.
    #[serde(default)]
    pub blocking: Option<bool>,
    /// Optional deadline in seconds for a blocking ask.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

impl AskInputJson {
    /// Merges the parsed JSON payload with explicit CLI flags (flags win).
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] when no question is present.
    pub fn merged(self, args: &AskArgs) -> Result<AskFlags, SdkError> {
        let question = args
            .question
            .clone()
            .or_else(|| args.question_flag.clone())
            .unwrap_or(self.question);
        if question.is_empty() {
            return Err(SdkError::InvalidArgument(
                "missing question for `soramux ask`".to_owned(),
            ));
        }
        let options = if args.options.is_empty() {
            if self.suggested_options.is_empty() {
                self.options
            } else {
                self.suggested_options
            }
        } else {
            args.options.clone()
        };
        let blocking = args.blocking || (!args.no_wait && self.blocking.unwrap_or(false));
        let timeout_secs = args.timeout_secs.or(self.timeout_secs);
        Ok(AskFlags {
            question,
            options,
            blocking,
            timeout_secs,
        })
    }
}

/// Effective ask fields after merging `--input-json` and explicit flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskFlags {
    /// Question text.
    pub question: String,
    /// Suggested answers.
    pub options: Vec<String>,
    /// Wait server-side.
    pub blocking: bool,
    /// Deadline in seconds.
    pub timeout_secs: Option<u64>,
}

/// `soramux delegate --input-json` payload; mirrors the MCP `soramux_delegate_task` params.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegateInputJson {
    /// Task prompt for the child session.
    pub prompt: String,
    /// Agent provider slug.
    #[serde(default)]
    pub provider: Option<String>,
    /// Canonical provider id; precedence over `provider`.
    #[serde(default)]
    pub provider_id: Option<String>,
    /// Account profile id.
    #[serde(default)]
    pub profile_id: Option<String>,
    /// Runtime slug.
    #[serde(default)]
    pub runtime: Option<String>,
    /// Registered project id.
    #[serde(default)]
    pub project_id: Option<String>,
    /// Target cluster id.
    #[serde(default)]
    pub target_cluster_id: Option<String>,
    /// Create an isolated worktree for the child session.
    #[serde(default)]
    pub create_worktree: bool,
    /// Model id.
    #[serde(default)]
    pub model_id: Option<String>,
    /// Reasoning effort id.
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// Delegation role.
    #[serde(default)]
    pub role: Option<String>,
    /// `shared` or `worktree`.
    #[serde(default)]
    pub isolation: Option<String>,
    /// `async` or `wait`.
    #[serde(default)]
    pub mode: Option<String>,
    /// `wait` timeout in milliseconds.
    #[serde(default)]
    pub timeout_ms: Option<u32>,
    /// Child runtime mode slug.
    #[serde(default)]
    pub runtime_mode: Option<String>,
    /// Interaction mode.
    #[serde(default)]
    pub interaction_mode: Option<String>,
    /// Task title.
    #[serde(default)]
    pub title: Option<String>,
    /// Idempotency key.
    #[serde(default)]
    pub client_request_id: Option<String>,
}

impl DelegateInputJson {
    /// Resolves the child provider enum from a slug.
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] for an unknown provider.
    pub fn provider(&self) -> Result<Option<v1::AgentProvider>, SdkError> {
        self.provider
            .as_deref()
            .map(|value| {
                parse_provider(value).ok_or_else(|| {
                    SdkError::InvalidArgument(format!(
                        "unknown provider `{value}`; expected claude-code, codex, antigravity, \
                         opencode, cursor or custom"
                    ))
                })
            })
            .transpose()
    }

    /// Resolves the runtime enum from a slug.
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] for an unknown runtime.
    pub fn runtime(&self) -> Result<Option<v1::RuntimeKind>, SdkError> {
        self.runtime
            .as_deref()
            .map(|value| {
                parse_runtime(value).ok_or_else(|| {
                    SdkError::InvalidArgument(format!(
                        "unknown runtime `{value}`; expected host, podman, docker, \
                         apple-container, wsl, win-sandbox or kubernetes"
                    ))
                })
            })
            .transpose()
    }
}

/// Effective delegate fields after merging `--input-json` with explicit flags.
///
/// Explicit CLI flags win per field. When a flag is omitted the JSON payload
/// value is used; when both are absent the documented default applies. The
/// boolean `--worktree` flag is additive: `--worktree` or
/// `"create_worktree": true` both request a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegateFlags {
    /// Task prompt.
    pub prompt: String,
    /// Agent provider enum.
    pub provider: Option<v1::AgentProvider>,
    /// Canonical provider id.
    pub provider_id: String,
    /// Account profile id.
    pub profile_id: String,
    /// Runtime enum.
    pub runtime: Option<v1::RuntimeKind>,
    /// Registered project id.
    pub project_id: String,
    /// Target cluster or `""` for the local cluster.
    pub target_cluster_id: String,
    /// Create an isolated worktree.
    pub create_worktree: bool,
    /// Model id.
    pub model_id: String,
    /// Reasoning effort id.
    pub reasoning_effort: String,
    /// Delegation role.
    pub role: String,
    /// Task isolation.
    pub isolation: v1::TaskIsolation,
    /// Delegation mode.
    pub mode: v1::DelegateMode,
    /// `wait` timeout in milliseconds (`0` = daemon default).
    pub timeout_ms: u32,
    /// Child runtime mode.
    pub runtime_mode: v1::RuntimeMode,
    /// Interaction mode (`""` = inherit).
    pub interaction_mode: String,
    /// Task title.
    pub title: String,
    /// Idempotency key.
    pub client_request_id: String,
}

impl DelegateInputJson {
    /// Merges the JSON payload with explicit CLI flags (flags win).
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] for unknown slugs or a missing prompt.
    #[expect(
        clippy::too_many_lines,
        reason = "one explicit precedence assignment per delegate field"
    )]
    pub fn merged(self, args: &DelegateArgs) -> Result<DelegateFlags, SdkError> {
        let prompt = args
            .task_prompt()
            .map_or_else(|| self.prompt.clone(), str::to_owned);
        if prompt.is_empty() {
            return Err(SdkError::InvalidArgument(
                "missing prompt for `soramux delegate`".to_owned(),
            ));
        }
        let provider = match args.provider {
            Some(provider) => Some(provider.to_proto()),
            None => self.provider()?,
        };
        let runtime = match args.runtime {
            Some(runtime) => Some(runtime.to_proto()),
            None => self.runtime()?,
        };
        let provider_id = args
            .provider_id
            .clone()
            .or(self.provider_id)
            .unwrap_or_default();
        let target_cluster_id = args
            .target_cluster
            .clone()
            .or(self.target_cluster_id)
            .unwrap_or_default();
        let isolation_slug = args
            .isolation
            .as_deref()
            .or(self.isolation.as_deref())
            .unwrap_or("");
        let isolation = parse_task_isolation_slug(isolation_slug).ok_or_else(|| {
            SdkError::InvalidArgument(format!(
                "unknown isolation `{isolation_slug}`; expected shared or worktree"
            ))
        })?;
        let mode_slug = args.mode.as_deref().or(self.mode.as_deref()).unwrap_or("");
        let mode = parse_delegate_mode_slug(mode_slug).ok_or_else(|| {
            SdkError::InvalidArgument(format!(
                "unknown delegation mode `{mode_slug}`; expected async or wait"
            ))
        })?;
        let runtime_mode_slug = args
            .runtime_mode
            .as_deref()
            .or(self.runtime_mode.as_deref())
            .unwrap_or("");
        let runtime_mode = parse_runtime_mode_slug(runtime_mode_slug).ok_or_else(|| {
            SdkError::InvalidArgument(format!(
                "unknown runtime mode `{runtime_mode_slug}`; expected approval-required, \
                 auto-accept-edits, auto, full-access or inherit"
            ))
        })?;
        let interaction_mode = args
            .interaction_mode
            .clone()
            .or(self.interaction_mode)
            .unwrap_or_default();
        let interaction_mode = match interaction_mode.trim() {
            "" | "inherit" | "default" | "plan" => interaction_mode.trim().to_owned(),
            other => {
                return Err(SdkError::InvalidArgument(format!(
                    "unknown interaction mode `{other}`; expected inherit, default or plan"
                )));
            }
        };
        let role = args.role.clone().or(self.role).unwrap_or_default();
        if soramux_core::orchestration::normalize_delegate_role(&role).is_none() {
            return Err(SdkError::InvalidArgument(format!(
                "unknown role `{role}`; expected implementation, research, review, design, \
                 test or general"
            )));
        }
        Ok(DelegateFlags {
            prompt,
            provider,
            provider_id,
            profile_id: args.profile.clone().or(self.profile_id).unwrap_or_default(),
            runtime,
            project_id: args.project.clone().or(self.project_id).unwrap_or_default(),
            target_cluster_id,
            create_worktree: args.worktree || self.create_worktree,
            model_id: args.model.clone().or(self.model_id).unwrap_or_default(),
            reasoning_effort: args
                .reasoning_effort
                .clone()
                .or(self.reasoning_effort)
                .unwrap_or_default(),
            role,
            isolation,
            mode,
            timeout_ms: args.timeout_ms.or(self.timeout_ms).unwrap_or(0),
            runtime_mode,
            interaction_mode,
            title: args.title.clone().or(self.title).unwrap_or_default(),
            client_request_id: args
                .client_request_id
                .clone()
                .or(self.client_request_id)
                .unwrap_or_default(),
        })
    }
}

/// `soramux task report --input-json` payload; mirrors `soramux_report_task_status`.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportInputJson {
    /// Task state (`progress`, `done`, `blocked`, `failed`).
    pub state: String,
    /// One-line summary.
    pub summary: String,
    /// Paths to artifacts a reviewer needs.
    #[serde(default)]
    pub artifact_paths: Vec<String>,
}

impl ReportInputJson {
    /// Parses the wire task state.
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] for an unknown state.
    pub fn task_state(&self) -> Result<TaskState, SdkError> {
        TaskState::parse(&self.state).ok_or_else(|| {
            SdkError::InvalidArgument(format!(
                "unknown state `{}`; expected progress, done, blocked or failed",
                self.state
            ))
        })
    }

    /// Merges the JSON payload with explicit CLI flags (flags win).
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] for a missing/unknown state or summary.
    pub fn merged(self, args: &ReportArgs) -> Result<ReportFlags, SdkError> {
        let state = match args.task_state() {
            Some(state) => state,
            None => self.task_state()?,
        };
        let summary = args
            .task_summary()
            .map(str::to_owned)
            .unwrap_or(self.summary);
        if summary.is_empty() {
            return Err(SdkError::InvalidArgument(
                "missing summary for `soramux task report`".to_owned(),
            ));
        }
        let artifact_paths = if args.artifacts.is_empty() {
            self.artifact_paths
        } else {
            args.artifacts.clone()
        };
        Ok(ReportFlags {
            state,
            summary,
            artifact_paths,
        })
    }
}

/// Effective task-report fields after merging `--input-json` with explicit flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportFlags {
    /// Parsed task state.
    pub state: TaskState,
    /// One-line summary.
    pub summary: String,
    /// Artifact paths.
    pub artifact_paths: Vec<String>,
}

/// `soramux msg send --input-json` payload; mirrors `soramux_send_message`.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendInputJson {
    /// Recipient session id.
    pub to_session_id: String,
    /// Message body.
    pub body: String,
    /// Recipient cluster id.
    #[serde(default)]
    pub to_cluster_id: Option<String>,
    /// Paths to artifacts the recipient should read.
    #[serde(default)]
    pub artifact_paths: Vec<String>,
}

impl SendInputJson {
    /// Merges the JSON payload with explicit CLI flags (flags win).
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] when the recipient or body is missing.
    pub fn merged(self, args: &SendArgs) -> Result<SendFlags, SdkError> {
        let to_session_id = args
            .recipient()
            .map(str::to_owned)
            .unwrap_or(self.to_session_id);
        if to_session_id.is_empty() {
            return Err(SdkError::InvalidArgument(
                "missing recipient for `soramux msg send`".to_owned(),
            ));
        }
        let body = args.message_body().map(str::to_owned).unwrap_or(self.body);
        if body.is_empty() {
            return Err(SdkError::InvalidArgument(
                "missing body for `soramux msg send`".to_owned(),
            ));
        }
        Ok(SendFlags {
            to_session_id,
            body,
            to_cluster_id: args
                .to_cluster
                .clone()
                .or(self.to_cluster_id)
                .unwrap_or_default(),
            artifact_paths: if args.artifacts.is_empty() {
                self.artifact_paths
            } else {
                args.artifacts.clone()
            },
        })
    }
}

/// Effective message fields after merging `--input-json` with explicit flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendFlags {
    /// Recipient session id.
    pub to_session_id: String,
    /// Message body.
    pub body: String,
    /// Recipient cluster id (`""` = local cluster).
    pub to_cluster_id: String,
    /// Artifact paths.
    pub artifact_paths: Vec<String>,
}

/// `soramux orchestrator session launch --input-json` payload.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionLaunchInputJson {
    /// Initial prompt for the new top-level session.
    pub prompt: String,
    /// Registered project id.
    #[serde(default)]
    pub project_id: Option<String>,
    /// Canonical provider id.
    #[serde(default)]
    pub provider_id: Option<String>,
    /// Account profile id.
    #[serde(default)]
    pub profile_id: Option<String>,
    /// Model id.
    #[serde(default)]
    pub model_id: Option<String>,
    /// Reasoning effort id.
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// Runtime mode slug.
    #[serde(default)]
    pub runtime_mode: Option<String>,
    /// Interaction mode.
    #[serde(default)]
    pub interaction_mode: Option<String>,
    /// `current` or `worktree`.
    #[serde(default)]
    pub workspace_strategy: Option<String>,
    /// Base branch for a worktree workspace.
    #[serde(default)]
    pub base_branch: Option<String>,
    /// Session title.
    #[serde(default)]
    pub title: Option<String>,
    /// Idempotency key.
    #[serde(default)]
    pub client_request_id: Option<String>,
}

/// Effective managed-session launch fields after merging `--input-json` with flags.
///
/// Explicit CLI flags win per field; omitted flags fall back to the JSON
/// payload and then to the documented defaults (`inherit`/`current`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLaunchFlags {
    /// Initial prompt.
    pub prompt: String,
    /// Registered project id.
    pub project_id: String,
    /// Canonical provider id.
    pub provider_id: String,
    /// Account profile id.
    pub profile_id: String,
    /// Model id.
    pub model_id: String,
    /// Reasoning effort id.
    pub reasoning_effort: String,
    /// Runtime mode enum.
    pub runtime_mode: v1::RuntimeMode,
    /// Interaction mode (`inherit`, `default` or `plan`).
    pub interaction_mode: String,
    /// Workspace strategy (`current` or `worktree`).
    pub workspace_strategy: String,
    /// Base branch for a worktree workspace.
    pub base_branch: String,
    /// Session title.
    pub title: String,
    /// Idempotency key.
    pub client_request_id: String,
}

impl SessionLaunchInputJson {
    /// Merges the JSON payload with explicit CLI flags (flags win).
    ///
    /// # Errors
    /// Returns [`SdkError::InvalidArgument`] for unknown slugs or a missing prompt.
    pub fn merged(self, args: &ManagedSessionLaunchArgs) -> Result<SessionLaunchFlags, SdkError> {
        let prompt = args.prompt.clone().unwrap_or(self.prompt);
        if prompt.is_empty() {
            return Err(SdkError::InvalidArgument(
                "missing prompt for `soramux orchestrator session launch`".to_owned(),
            ));
        }
        let runtime_mode_slug = args
            .runtime_mode
            .as_deref()
            .or(self.runtime_mode.as_deref())
            .unwrap_or("");
        let runtime_mode = parse_runtime_mode_slug(runtime_mode_slug).ok_or_else(|| {
            SdkError::InvalidArgument(format!(
                "unknown runtime mode `{runtime_mode_slug}`; expected approval-required, \
                 auto-accept-edits, auto, full-access or inherit"
            ))
        })?;
        let interaction_mode = args
            .interaction_mode
            .clone()
            .or(self.interaction_mode)
            .unwrap_or_default();
        let interaction_mode = match interaction_mode.trim() {
            "" | "inherit" | "default" | "plan" => interaction_mode.trim().to_owned(),
            other => {
                return Err(SdkError::InvalidArgument(format!(
                    "unknown interaction mode `{other}`; expected inherit, default or plan"
                )));
            }
        };
        let workspace_strategy = args
            .workspace
            .clone()
            .or(self.workspace_strategy)
            .unwrap_or_default();
        let workspace_strategy = match workspace_strategy.trim() {
            "" | "current" | "worktree" => workspace_strategy.trim().to_owned(),
            other => {
                return Err(SdkError::InvalidArgument(format!(
                    "unknown workspace strategy `{other}`; expected current or worktree"
                )));
            }
        };
        Ok(SessionLaunchFlags {
            prompt,
            project_id: args.project.clone().or(self.project_id).unwrap_or_default(),
            provider_id: args
                .provider_id
                .clone()
                .or(self.provider_id)
                .unwrap_or_default(),
            profile_id: args.profile.clone().or(self.profile_id).unwrap_or_default(),
            model_id: args.model.clone().or(self.model_id).unwrap_or_default(),
            reasoning_effort: args
                .reasoning_effort
                .clone()
                .or(self.reasoning_effort)
                .unwrap_or_default(),
            runtime_mode,
            interaction_mode,
            workspace_strategy,
            base_branch: args
                .base_branch
                .clone()
                .or(self.base_branch)
                .unwrap_or_default(),
            title: args.title.clone().or(self.title).unwrap_or_default(),
            client_request_id: args
                .client_request_id
                .clone()
                .or(self.client_request_id)
                .unwrap_or_default(),
        })
    }
}

/// Parses an [`AskInputJson`] value.
///
/// # Errors
/// Returns [`SdkError::InvalidArgument`] when the JSON shape is wrong.
pub fn parse_ask_input_json(value: serde_json::Value) -> Result<AskInputJson, SdkError> {
    serde_json::from_value(value)
        .map_err(|error| SdkError::InvalidArgument(format!("invalid --input-json: {error}")))
}

/// Parses a [`DelegateInputJson`] value.
///
/// # Errors
/// Returns [`SdkError::InvalidArgument`] when the JSON shape is wrong.
pub fn parse_delegate_input_json(value: serde_json::Value) -> Result<DelegateInputJson, SdkError> {
    serde_json::from_value(value)
        .map_err(|error| SdkError::InvalidArgument(format!("invalid --input-json: {error}")))
}

/// Parses a [`ReportInputJson`] value.
///
/// # Errors
/// Returns [`SdkError::InvalidArgument`] when the JSON shape is wrong.
pub fn parse_report_input_json(value: serde_json::Value) -> Result<ReportInputJson, SdkError> {
    serde_json::from_value(value)
        .map_err(|error| SdkError::InvalidArgument(format!("invalid --input-json: {error}")))
}

/// Parses a [`SendInputJson`] value.
///
/// # Errors
/// Returns [`SdkError::InvalidArgument`] when the JSON shape is wrong.
pub fn parse_send_input_json(value: serde_json::Value) -> Result<SendInputJson, SdkError> {
    serde_json::from_value(value)
        .map_err(|error| SdkError::InvalidArgument(format!("invalid --input-json: {error}")))
}

/// Parses a [`SessionLaunchInputJson`] value.
///
/// # Errors
/// Returns [`SdkError::InvalidArgument`] when the JSON shape is wrong.
pub fn parse_session_launch_input_json(
    value: serde_json::Value,
) -> Result<SessionLaunchInputJson, SdkError> {
    serde_json::from_value(value)
        .map_err(|error| SdkError::InvalidArgument(format!("invalid --input-json: {error}")))
}

/// Reads `--input-json <JSON|->` from the command line or stdin.
///
/// # Errors
/// Returns [`SdkError::InvalidArgument`] for invalid JSON or an unreadable stdin.
pub fn read_input_json(
    raw: Option<&str>,
    mut stdin: impl std::io::Read,
) -> Result<Option<serde_json::Value>, SdkError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let text = if raw == "-" {
        let mut buffer = String::new();
        stdin
            .read_to_string(&mut buffer)
            .map_err(|error| SdkError::InvalidArgument(format!("reading --input-json: {error}")))?;
        buffer
    } else {
        raw.to_owned()
    };
    let value = serde_json::from_str(&text)
        .map_err(|error| SdkError::InvalidArgument(format!("invalid --input-json: {error}")))?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cluster_ssh_bootstrap_command_and_flags() {
        let cli = Cli::try_parse_from([
            "soramux",
            "cluster",
            "ssh-bootstrap",
            "keiko@devbox.tailnet",
            "--port",
            "2222",
            "--alias",
            "devbox",
            "--mode",
            "tunnel",
            "--install-if-missing",
        ])
        .expect("parse ssh-bootstrap");
        match cli.command {
            Command::Cluster(ClusterCommand::SshBootstrap(args)) => {
                assert_eq!(args.destination, "keiko@devbox.tailnet");
                assert_eq!(args.port, 2222);
                assert_eq!(args.alias.as_deref(), Some("devbox"));
                assert_eq!(args.mode, Some(SshPeerModeArg::Tunnel));
                assert!(args.install_if_missing);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn parse(argv: &[&str]) -> Cli {
        Cli::try_parse_from(argv).unwrap_or_else(|error| panic!("{argv:?}: {error}"))
    }

    #[test]
    fn global_defaults_are_local_and_json_off() {
        let cli = parse(&["soramux", "acp"]);
        let options = GlobalOptions::resolve(&cli, no_env).expect("options");
        assert!(options.cluster.is_local());
        assert_eq!(options.socket, None);
        assert_eq!(options.token, None);
        assert_eq!(options.session, None);
        assert!(!options.json);
    }

    #[test]
    fn global_env_fallbacks_and_flag_precedence() {
        let cli = parse(&[
            "soramux",
            "--cluster",
            "flag-cluster",
            "--socket",
            "/tmp/flag.sock",
            "msg",
            "list",
        ]);
        let env = |key: &str| match key {
            "SORAMUX_CLUSTER_ID" => Some("env-cluster".to_owned()),
            "SORAMUX_SOCKET" => Some("/tmp/env.sock".to_owned()),
            "SORAMUX_SESSION_TOKEN" => Some("env-token".to_owned()),
            "SORAMUX_SESSION_ID" => Some("env-session".to_owned()),
            _ => None,
        };
        let options = GlobalOptions::resolve(&cli, env).expect("options");
        assert_eq!(options.cluster.as_str(), "flag-cluster");
        assert_eq!(options.socket.as_deref(), Some("/tmp/flag.sock"));
        assert_eq!(options.token.as_deref(), Some("env-token"));
        assert_eq!(options.session.as_deref(), Some("env-session"));

        let cli = parse(&["soramux", "ask", "why?", "--json"]);
        let options = GlobalOptions::resolve(&cli, env).expect("options");
        assert_eq!(options.cluster.as_str(), "env-cluster");
        assert_eq!(options.socket.as_deref(), Some("/tmp/env.sock"));
        assert!(options.json);
    }

    #[test]
    fn invalid_cluster_id_is_an_error() {
        let cli = parse(&["soramux", "--cluster", "bad id", "acp"]);
        let error = GlobalOptions::resolve(&cli, no_env).expect_err("invalid cluster");
        assert!(matches!(error, SdkError::InvalidArgument(_)));
    }

    #[test]
    fn ask_parses_question_options_and_modes() {
        let cli = parse(&[
            "soramux",
            "ask",
            "ship it?",
            "--option",
            "yes",
            "--option",
            "no",
            "--blocking",
        ]);
        let Command::Ask(args) = cli.command else {
            panic!("expected ask");
        };
        assert!(args.action.is_none());
        assert_eq!(args.question.as_deref(), Some("ship it?"));
        assert_eq!(args.question_flag, None);
        assert_eq!(args.options, ["yes", "no"]);
        assert!(args.blocking);
        assert!(!args.no_wait);

        let cli = parse(&["soramux", "ask", "--question", "why?", "--blocking"]);
        let Command::Ask(args) = cli.command else {
            panic!("expected ask");
        };
        assert_eq!(args.question, None);
        assert_eq!(args.question_flag.as_deref(), Some("why?"));

        let cli = parse(&["soramux", "ask", "why?", "--no-wait"]);
        let Command::Ask(args) = cli.command else {
            panic!("expected ask");
        };
        assert!(args.no_wait);
        assert!(!args.blocking);
    }

    #[test]
    fn ask_blocking_and_no_wait_conflict() {
        let error = Cli::try_parse_from(["soramux", "ask", "why?", "--blocking", "--no-wait"])
            .expect_err("conflict");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn ask_subcommands_parse() {
        let cli = parse(&[
            "soramux",
            "ask",
            "resolve",
            "ask-1",
            "--answer",
            "yes",
            "--option-id",
            "allow",
        ]);
        let Command::Ask(args) = cli.command else {
            panic!("expected ask");
        };
        let Some(AskCommand::Resolve {
            ask_id,
            answer,
            option_id,
            cancel,
        }) = args.action
        else {
            panic!("expected resolve");
        };
        assert_eq!(ask_id, "ask-1");
        assert_eq!(answer.as_deref(), Some("yes"));
        assert_eq!(option_id.as_deref(), Some("allow"));
        assert!(!cancel);

        let cli = parse(&["soramux", "ask", "list"]);
        let Command::Ask(args) = cli.command else {
            panic!("expected ask");
        };
        assert!(matches!(args.action, Some(AskCommand::List)));
    }

    #[test]
    fn account_subcommands_parse() {
        let cli = parse(&[
            "soramux",
            "account",
            "update",
            "profile-1",
            "--name",
            "work",
            "--short-badge",
            "wk",
            "--no-enabled",
            "--executable-path",
            "/opt/claude",
            "--launch-arg",
            "--verbose",
            "--env",
            "FOO=bar",
        ]);
        let Command::Account(AccountCommand::Update(args)) = cli.command else {
            panic!("expected account update");
        };
        assert_eq!(args.profile_id.as_deref(), Some("profile-1"));
        assert_eq!(args.name.as_deref(), Some("work"));
        assert_eq!(args.short_badge.as_deref(), Some("wk"));
        assert!(args.no_enabled);
        assert_eq!(args.enabled, None);
        assert_eq!(args.executable_path.as_deref(), Some("/opt/claude"));
        assert_eq!(args.launch_args, vec!["--verbose"]);
        assert_eq!(args.env, vec!["FOO=bar"]);

        let cli = parse(&["soramux", "account", "check", "--profile", "p1", "--force"]);
        let Command::Account(AccountCommand::Check(args)) = cli.command else {
            panic!("expected account check");
        };
        assert_eq!(args.profile.as_deref(), Some("p1"));
        assert!(!args.all);
        assert!(args.force);

        let cli = parse(&["soramux", "account", "check", "--all"]);
        let Command::Account(AccountCommand::Check(args)) = cli.command else {
            panic!("expected account check --all");
        };
        assert!(args.all);
        assert!(args.profile.is_none());

        let cli = parse(&["soramux", "account", "import", "--dry-run"]);
        let Command::Account(AccountCommand::Import(args)) = cli.command else {
            panic!("expected account import");
        };
        assert!(args.dry_run);

        let cli = parse(&[
            "soramux",
            "account",
            "list",
            "--provider-id",
            "codex",
            "--enabled",
        ]);
        let Command::Account(AccountCommand::List(args)) = cli.command else {
            panic!("expected account list");
        };
        assert_eq!(args.provider_id.as_deref(), Some("codex"));
        assert!(args.enabled);
    }

    #[test]
    fn account_check_requires_profile_or_all() {
        let error = Cli::try_parse_from(["soramux", "account", "check"]).expect_err("scope");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn msg_send_and_list_parse() {
        let cli = parse(&[
            "soramux",
            "msg",
            "send",
            "session-2",
            "hello",
            "--to-cluster",
            "edge",
            "--artifact",
            "a.txt",
            "--artifact",
            "b.txt",
        ]);
        let Command::Msg(MsgCommand::Send(args)) = cli.command else {
            panic!("expected msg send");
        };
        assert_eq!(args.recipient(), Some("session-2"));
        assert_eq!(args.message_body(), Some("hello"));
        assert_eq!(args.to_cluster.as_deref(), Some("edge"));
        assert_eq!(args.artifacts, ["a.txt", "b.txt"]);

        let cli = parse(&[
            "soramux",
            "msg",
            "send",
            "--to-session",
            "session-3",
            "--body",
            "flag form",
        ]);
        let Command::Msg(MsgCommand::Send(args)) = cli.command else {
            panic!("expected msg send");
        };
        assert_eq!(args.recipient(), Some("session-3"));
        assert_eq!(args.message_body(), Some("flag form"));

        let cli = parse(&["soramux", "msg", "list", "--limit", "5"]);
        let Command::Msg(MsgCommand::List(args)) = cli.command else {
            panic!("expected msg list");
        };
        assert_eq!(args.limit, 5);
    }

    #[test]
    fn task_report_validates_state() {
        let cli = parse(&[
            "soramux",
            "task",
            "report",
            "blocked",
            "waiting on review",
            "--artifact",
            "report.md",
        ]);
        let Command::Task(TaskCommand::Report(args)) = cli.command else {
            panic!("expected task report");
        };
        assert_eq!(args.task_state(), Some(TaskState::Blocked));
        assert_eq!(args.task_summary(), Some("waiting on review"));
        assert_eq!(args.artifacts, ["report.md"]);

        let cli = parse(&[
            "soramux",
            "task",
            "report",
            "--state",
            "done",
            "--summary",
            "finished",
        ]);
        let Command::Task(TaskCommand::Report(args)) = cli.command else {
            panic!("expected task report");
        };
        assert_eq!(args.task_state(), Some(TaskState::Done));
        assert_eq!(args.task_summary(), Some("finished"));

        let error = Cli::try_parse_from(["soramux", "task", "report", "sideways", "nope"])
            .expect_err("invalid state");
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidValue);
    }

    #[test]
    fn delegate_parses_every_flag() {
        let cli = parse(&[
            "soramux",
            "delegate",
            "do the thing",
            "--provider",
            "codex",
            "--profile",
            "profile-1",
            "--runtime",
            "podman",
            "--project",
            "project-1",
            "--target-cluster",
            "edge",
            "--worktree",
        ]);
        let Command::Delegate(args) = cli.command else {
            panic!("expected delegate");
        };
        assert_eq!(args.task_prompt(), Some("do the thing"));
        assert_eq!(args.provider, Some(ProviderArg::Codex));
        assert_eq!(args.profile.as_deref(), Some("profile-1"));
        assert_eq!(args.runtime, Some(RuntimeArg::Podman));
        assert_eq!(args.project.as_deref(), Some("project-1"));
        assert_eq!(args.target_cluster.as_deref(), Some("edge"));
        assert!(args.worktree);

        let cli = parse(&["soramux", "delegate", "--prompt", "flag form"]);
        let Command::Delegate(args) = cli.command else {
            panic!("expected delegate");
        };
        assert_eq!(args.task_prompt(), Some("flag form"));
    }

    #[test]
    fn agents_subcommands_parse() {
        let cli = parse(&[
            "soramux",
            "agents",
            "list",
            "--provider-id",
            "registry:goose",
        ]);
        let Command::Agents(AgentsCommand::List(args)) = cli.command else {
            panic!("expected agents list");
        };
        assert_eq!(args.provider_id.as_deref(), Some("registry:goose"));

        let cli = parse(&[
            "soramux",
            "agents",
            "install",
            "codex",
            "--version",
            "2.13.0",
            "--allow-unverified",
        ]);
        let Command::Agents(AgentsCommand::Install(args)) = cli.command else {
            panic!("expected agents install");
        };
        assert_eq!(args.agent, "codex");
        assert_eq!(args.version.as_deref(), Some("2.13.0"));
        assert!(args.allow_unverified);

        let cli = parse(&["soramux", "agents", "registry", "list", "--query", "goose"]);
        let Command::Agents(AgentsCommand::Registry(RegistryCommand::List(args))) = cli.command
        else {
            panic!("expected agents registry list");
        };
        assert_eq!(args.query.as_deref(), Some("goose"));

        let cli = parse(&[
            "soramux",
            "agents",
            "custom",
            "upsert",
            "reviewer",
            "--name",
            "Reviewer",
            "--transport",
            "terminal",
            "--command",
            "sh",
            "--command",
            "-l",
            "--env",
            "A=B",
        ]);
        let Command::Agents(AgentsCommand::Custom(CustomAgentCommand::Upsert(args))) = cli.command
        else {
            panic!("expected agents custom upsert");
        };
        assert_eq!(args.slug, "reviewer");
        assert_eq!(args.display_name.as_deref(), Some("Reviewer"));
        assert_eq!(args.transport, CustomTransportArg::Terminal);
        assert_eq!(args.command, ["sh", "-l"]);
        assert_eq!(args.env, ["A=B"]);

        let cli = parse(&["soramux", "agents", "custom", "remove", "custom:reviewer"]);
        let Command::Agents(AgentsCommand::Custom(CustomAgentCommand::Remove(args))) = cli.command
        else {
            panic!("expected agents custom remove");
        };
        assert_eq!(args.slug, "custom:reviewer");

        assert!(Cli::try_parse_from(["soramux", "agents", "custom", "upsert", "x"]).is_err());
    }

    #[test]
    fn session_and_attach_parse() {
        let cli = parse(&[
            "soramux",
            "session",
            "create",
            "--project",
            "project-1",
            "--provider-id",
            "terminal",
            "--transport",
            "terminal",
            "--profile",
            "profile-1",
            "--worktree",
        ]);
        let Command::Session(SessionCommand::Create(args)) = cli.command else {
            panic!("expected session create");
        };
        assert_eq!(args.project.as_deref(), Some("project-1"));
        assert_eq!(args.provider_id.as_deref(), Some("terminal"));
        assert_eq!(args.transport, Some(TransportArg::Terminal));
        assert_eq!(args.profile.as_deref(), Some("profile-1"));
        assert!(args.worktree);

        let cli = parse(&["soramux", "session", "attach", "session-1"]);
        let Command::Session(SessionCommand::Attach(args)) = cli.command else {
            panic!("expected session attach");
        };
        assert_eq!(args.target_session(), Some("session-1"));
        assert!(!args.agent_tui);

        let cli = parse(&[
            "soramux",
            "session",
            "attach",
            "--session-id",
            "session-2",
            "--agent-tui",
        ]);
        let Command::Session(SessionCommand::Attach(args)) = cli.command else {
            panic!("expected session attach");
        };
        assert_eq!(args.target_session(), Some("session-2"));
        assert!(args.agent_tui);
    }

    #[test]
    fn cluster_capabilities_parses_filters_and_refresh() {
        let cli = parse(&[
            "soramux",
            "cluster",
            "capabilities",
            "--provider",
            "codex",
            "--profile",
            "profile-1",
            "--refresh",
        ]);
        let Command::Cluster(ClusterCommand::Capabilities(args)) = cli.command else {
            panic!("expected cluster capabilities");
        };
        assert_eq!(args.provider, Some(ProviderArg::Codex));
        assert_eq!(args.profile.as_deref(), Some("profile-1"));
        assert!(args.refresh);

        let cli = parse(&["soramux", "cluster", "capabilities"]);
        let Command::Cluster(ClusterCommand::Capabilities(args)) = cli.command else {
            panic!("expected cluster capabilities");
        };
        assert_eq!(args.provider, None);
        assert_eq!(args.profile, None);
        assert!(!args.refresh);
    }

    #[test]
    fn worktree_subcommands_parse() {
        let cli = parse(&["soramux", "worktree", "list", "--project", "p1"]);
        let Command::Worktree(WorktreeCommand::List(args)) = cli.command else {
            panic!("expected worktree list");
        };
        assert_eq!(args.project, "p1");

        let cli = parse(&["soramux", "worktree", "analyze", "--project", "p1"]);
        assert!(matches!(
            cli.command,
            Command::Worktree(WorktreeCommand::Analyze(_))
        ));

        let cli = parse(&[
            "soramux",
            "worktree",
            "prune",
            "--project",
            "p1",
            "--apply",
            "--include-dirty",
        ]);
        let Command::Worktree(WorktreeCommand::Prune(args)) = cli.command else {
            panic!("expected worktree prune");
        };
        assert!(!args.dry_run);
        assert!(args.apply);
        assert!(args.include_dirty);

        let cli = parse(&[
            "soramux",
            "worktree",
            "prune",
            "--project",
            "p1",
            "--dry-run",
        ]);
        let Command::Worktree(WorktreeCommand::Prune(args)) = cli.command else {
            panic!("expected worktree prune");
        };
        assert!(args.dry_run);
        assert!(!args.apply);

        let cli = parse(&[
            "soramux",
            "worktree",
            "lock",
            "slug-1",
            "--project",
            "p1",
            "--reason",
            "investigating",
        ]);
        let Command::Worktree(WorktreeCommand::Lock(args)) = cli.command else {
            panic!("expected worktree lock");
        };
        assert_eq!(args.slug, "slug-1");
        assert_eq!(args.reason.as_deref(), Some("investigating"));

        let cli = parse(&["soramux", "worktree", "unlock", "slug-1", "--project", "p1"]);
        let Command::Worktree(WorktreeCommand::Unlock(args)) = cli.command else {
            panic!("expected worktree unlock");
        };
        assert_eq!(args.slug, "slug-1");
    }

    #[test]
    fn mcp_and_acp_parse() {
        assert!(matches!(
            parse(&["soramux", "mcp"]).command,
            Command::Mcp(_)
        ));
        assert!(matches!(parse(&["soramux", "acp"]).command, Command::Acp));
    }

    #[test]
    fn integrate_subcommands_parse_adr_0015_flags() {
        let cli = parse(&[
            "soramux",
            "integrate",
            "install",
            "--provider-id",
            "codex",
            "--mode",
            "hybrid",
            "--mcp-surface",
            "deferred",
            "--scope",
            "host",
            "--dry-run",
        ]);
        let Command::Integrate(IntegrateCommand::Install(args)) = cli.command else {
            panic!("expected integrate install");
        };
        assert_eq!(args.target.provider_id.as_deref(), Some("codex"));
        assert!(args.target.profile.is_none());
        assert!(!args.target.all);
        assert_eq!(args.mode.as_deref(), Some("hybrid"));
        assert_eq!(args.mcp_surface.as_deref(), Some("deferred"));
        assert_eq!(args.scope, IntegrateScopeArg::Host);
        assert!(args.dry_run);

        let cli = parse(&[
            "soramux",
            "integrate",
            "uninstall",
            "--profile",
            "profile-1",
            "--scope",
            "profile",
        ]);
        let Command::Integrate(IntegrateCommand::Uninstall(args)) = cli.command else {
            panic!("expected integrate uninstall");
        };
        assert_eq!(args.target.profile.as_deref(), Some("profile-1"));
        assert_eq!(args.scope, IntegrateScopeArg::Profile);

        let cli = parse(&["soramux", "integrate", "doctor", "--all", "--json"]);
        let Command::Integrate(IntegrateCommand::Doctor(args)) = cli.command else {
            panic!("expected integrate doctor");
        };
        assert!(args.target.all);

        let cli = parse(&["soramux", "integrate", "status", "--profile", "profile-1"]);
        let Command::Integrate(IntegrateCommand::Status(args)) = cli.command else {
            panic!("expected integrate status");
        };
        assert_eq!(args.target.profile.as_deref(), Some("profile-1"));

        let error =
            Cli::try_parse_from(["soramux", "integrate", "status"]).expect_err("target group");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn mcp_options_prefer_flags_over_env_and_reject_bad_values() {
        let env = |key: &str| match key {
            "SORAMUX_MCP_TIER" => Some("worker".to_owned()),
            "SORAMUX_MCP_SURFACE" => Some("deferred".to_owned()),
            "SORAMUX_CALLER_DEPTH" => Some("1".to_owned()),
            _ => None,
        };
        let cli = parse(&["soramux", "mcp"]);
        let Command::Mcp(args) = cli.command else {
            panic!("expected mcp");
        };
        let options = McpOptions::resolve(&args, env).expect("env options");
        assert_eq!(options.tier, McpTierArg::Worker);
        assert_eq!(options.surface, McpSurfaceArg::Deferred);
        assert_eq!(options.caller_depth, 1);

        let cli = parse(&[
            "soramux",
            "mcp",
            "--tier",
            "full",
            "--surface",
            "core",
            "--caller-depth",
            "0",
        ]);
        let Command::Mcp(args) = cli.command else {
            panic!("expected mcp");
        };
        let options = McpOptions::resolve(&args, env).expect("flag options");
        assert_eq!(options.tier, McpTierArg::Full);
        assert_eq!(options.surface, McpSurfaceArg::Core);
        assert_eq!(options.caller_depth, 0);

        let cli = parse(&["soramux", "mcp"]);
        let Command::Mcp(args) = cli.command else {
            panic!("expected mcp");
        };
        let error = McpOptions::resolve(&args, |key| {
            (key == "SORAMUX_MCP_TIER").then(|| "worker+".to_owned())
        })
        .expect_err("bad tier");
        assert!(matches!(error, SdkError::InvalidArgument(_)));

        let error = McpOptions::resolve(
            &McpArgs {
                tier: None,
                surface: None,
                caller_depth: Some(3),
            },
            no_env,
        )
        .expect_err("depth out of range");
        assert!(matches!(error, SdkError::InvalidArgument(_)));
    }

    #[test]
    fn mcp_block_timeout_defaults_and_clamps() {
        assert_eq!(McpOptions::block_timeout_secs(no_env).expect("default"), 45);
        assert_eq!(
            McpOptions::block_timeout_secs(|key| {
                (key == "SORAMUX_MCP_BLOCK_TIMEOUT_SECS").then(|| "0".to_owned())
            })
            .expect("clamped low"),
            1
        );
        assert_eq!(
            McpOptions::block_timeout_secs(|key| {
                (key == "SORAMUX_MCP_BLOCK_TIMEOUT_SECS").then(|| "600".to_owned())
            })
            .expect("clamped high"),
            45
        );
        assert_eq!(
            McpOptions::block_timeout_secs(|key| {
                (key == "SORAMUX_MCP_BLOCK_TIMEOUT_SECS").then(|| "12".to_owned())
            })
            .expect("custom"),
            12
        );
        let error = McpOptions::block_timeout_secs(|key| {
            (key == "SORAMUX_MCP_BLOCK_TIMEOUT_SECS").then(|| "soon".to_owned())
        })
        .expect_err("not a number");
        assert!(matches!(error, SdkError::InvalidArgument(_)));
    }

    #[test]
    fn require_session_error_is_usage_error() {
        let cli = parse(&["soramux", "msg", "send", "s2", "hello"]);
        let options = GlobalOptions::resolve(&cli, no_env).expect("options");
        let error = options.require_session().expect_err("missing session");
        assert!(matches!(error, SdkError::InvalidArgument(_)));
    }

    #[test]
    fn output_json_env_default_can_be_disabled_explicitly() {
        let env = |key: &str| match key {
            "SORAMUX_OUTPUT" => Some("json".to_owned()),
            _ => None,
        };
        let cli = parse(&["soramux", "acp"]);
        let options = GlobalOptions::resolve(&cli, env).expect("options");
        assert!(options.json);

        let cli = parse(&["soramux", "--json=false", "acp"]);
        let options = GlobalOptions::resolve(&cli, env).expect("options");
        assert!(!options.json);

        let cli = parse(&["soramux", "--json", "acp"]);
        let options = GlobalOptions::resolve(&cli, no_env).expect("options");
        assert!(options.json);
    }

    #[test]
    fn input_json_reads_literal_and_stdin() {
        let value = read_input_json(Some(r#"{"question":"why?"}"#), std::io::empty())
            .expect("literal JSON")
            .expect("value");
        assert_eq!(value["question"], "why?");

        let stdin = std::io::Cursor::new(r#"{"query":"codex"}"#);
        let value = read_input_json(Some("-"), stdin)
            .expect("stdin JSON")
            .expect("value");
        assert_eq!(value["query"], "codex");

        let error = read_input_json(Some("{not json"), std::io::empty()).expect_err("invalid JSON");
        assert!(matches!(error, SdkError::InvalidArgument(_)));
        assert!(error.to_string().contains("invalid --input-json"));
    }

    #[test]
    fn ask_input_json_and_flags_merge_with_flag_precedence() {
        let cli = parse(&[
            "soramux",
            "ask",
            "--input-json",
            r#"{"question":"json question","options":["json-a"],"blocking":true,"timeout_secs":10}"#,
            "--option",
            "flag-a",
            "--timeout-secs",
            "30",
        ]);
        let Command::Ask(args) = cli.command else {
            panic!("expected ask");
        };
        let flags = parse_ask_input_json(serde_json::json!({
            "question": "json question",
            "options": ["json-a"],
            "blocking": true,
            "timeout_secs": 10
        }))
        .expect("ask input")
        .merged(&args)
        .expect("merged");
        assert_eq!(flags.question, "json question");
        assert_eq!(flags.options, ["flag-a"]);
        assert!(flags.blocking);
        assert_eq!(flags.timeout_secs, Some(30));
    }

    #[test]
    fn ask_input_json_uses_json_when_flags_absent() {
        let cli = parse(&[
            "soramux",
            "ask",
            "--input-json",
            r#"{"question":"json question","blocking":true}"#,
        ]);
        let Command::Ask(args) = cli.command else {
            panic!("expected ask");
        };
        let flags = parse_ask_input_json(serde_json::json!({
            "question": "json question",
            "blocking": true
        }))
        .expect("ask input")
        .merged(&args)
        .expect("merged");
        assert_eq!(flags.question, "json question");
        assert!(flags.blocking);
        assert_eq!(flags.timeout_secs, None);
    }

    #[test]
    fn delegate_input_json_and_flags_merge_with_flag_precedence() {
        let cli = parse(&[
            "soramux",
            "delegate",
            "--input-json",
            r#"{"prompt":"json prompt","mode":"wait","timeout_ms":5000,"role":"research","isolation":"worktree"}"#,
            "--mode",
            "async",
            "--timeout-ms",
            "9000",
            "--role",
            "review",
        ]);
        let Command::Delegate(args) = cli.command else {
            panic!("expected delegate");
        };
        let input = parse_delegate_input_json(serde_json::json!({
            "prompt": "json prompt",
            "mode": "wait",
            "timeout_ms": 5000,
            "role": "research",
            "isolation": "worktree"
        }))
        .expect("delegate input");
        let flags = input.merged(&args).expect("merged");
        assert_eq!(flags.prompt, "json prompt");
        assert_eq!(flags.mode, v1::DelegateMode::Async);
        assert_eq!(flags.timeout_ms, 9000);
        assert_eq!(flags.role, "review");
        assert_eq!(flags.isolation, v1::TaskIsolation::Worktree);

        let cli = parse(&[
            "soramux",
            "delegate",
            "--input-json",
            r#"{"prompt":"json prompt","runtime_mode":"full-access","runtime":"podman","provider":"codex"}"#,
            "--runtime-mode",
            "auto",
            "--runtime",
            "host",
            "--provider",
            "claude-code",
        ]);
        let Command::Delegate(args) = cli.command else {
            panic!("expected delegate");
        };
        let input = parse_delegate_input_json(serde_json::json!({
            "prompt": "json prompt",
            "runtime_mode": "full-access",
            "runtime": "podman",
            "provider": "codex"
        }))
        .expect("delegate input");
        let flags = input.merged(&args).expect("merged");
        assert_eq!(flags.runtime_mode, v1::RuntimeMode::Auto);
        assert_eq!(flags.runtime, Some(v1::RuntimeKind::Host));
        assert_eq!(flags.provider, Some(v1::AgentProvider::ClaudeCode));
    }

    #[test]
    fn delegate_input_json_defaults_apply_when_unset() {
        let cli = parse(&[
            "soramux",
            "delegate",
            "--input-json",
            r#"{"prompt":"json prompt"}"#,
        ]);
        let Command::Delegate(args) = cli.command else {
            panic!("expected delegate");
        };
        let flags = parse_delegate_input_json(serde_json::json!({"prompt": "json prompt"}))
            .expect("delegate input")
            .merged(&args)
            .expect("merged");
        assert_eq!(flags.mode, v1::DelegateMode::Async);
        assert_eq!(flags.isolation, v1::TaskIsolation::Unspecified);
        assert_eq!(flags.timeout_ms, 0);
        assert_eq!(flags.runtime_mode, v1::RuntimeMode::Unspecified);
    }

    #[test]
    fn delegate_explicit_flag_beats_json_for_every_sentinel_field() {
        let cli = parse(&[
            "soramux",
            "delegate",
            "--input-json",
            r#"{"prompt":"json","mode":"wait","isolation":"worktree","runtime_mode":"full-access","interaction_mode":"plan","title":"json title","workspace":"unused"}"#,
            "--mode",
            "async",
            "--isolation",
            "shared",
            "--runtime-mode",
            "approval-required",
            "--interaction-mode",
            "default",
            "--title",
            "flag title",
        ]);
        let Command::Delegate(args) = cli.command else {
            panic!("expected delegate");
        };
        let input = parse_delegate_input_json(serde_json::json!({
            "prompt": "json",
            "mode": "wait",
            "isolation": "worktree",
            "runtime_mode": "full-access",
            "interaction_mode": "plan",
            "title": "json title"
        }))
        .expect("delegate input");
        let flags = input.merged(&args).expect("merged");
        assert_eq!(flags.mode, v1::DelegateMode::Async);
        assert_eq!(flags.isolation, v1::TaskIsolation::Shared);
        assert_eq!(flags.runtime_mode, v1::RuntimeMode::ApprovalRequired);
        assert_eq!(flags.interaction_mode, "default");
        assert_eq!(flags.title, "flag title");
    }

    #[test]
    fn delegate_rejects_unknown_merged_slugs() {
        let cli = parse(&[
            "soramux",
            "delegate",
            "--input-json",
            r#"{"prompt":"json","mode":"sideways"}"#,
        ]);
        let Command::Delegate(args) = cli.command else {
            panic!("expected delegate");
        };
        let error = parse_delegate_input_json(serde_json::json!({
            "prompt": "json",
            "mode": "sideways"
        }))
        .expect("delegate input")
        .merged(&args)
        .expect_err("bad mode");
        assert!(matches!(error, SdkError::InvalidArgument(_)));

        let cli = parse(&[
            "soramux",
            "delegate",
            "--input-json",
            r#"{"prompt":"json","role":"wizard"}"#,
        ]);
        let Command::Delegate(args) = cli.command else {
            panic!("expected delegate");
        };
        let error = parse_delegate_input_json(serde_json::json!({
            "prompt": "json",
            "role": "wizard"
        }))
        .expect("delegate input")
        .merged(&args)
        .expect_err("bad role");
        assert!(matches!(error, SdkError::InvalidArgument(_)));
    }

    #[test]
    fn report_input_json_and_flags_merge_with_flag_precedence() {
        let cli = parse(&[
            "soramux",
            "task",
            "report",
            "--input-json",
            r#"{"state":"progress","summary":"json summary","artifact_paths":["json.txt"]}"#,
            "--summary",
            "flag summary",
            "--artifact",
            "flag.txt",
        ]);
        let Command::Task(TaskCommand::Report(args)) = cli.command else {
            panic!("expected task report");
        };
        let parsed = parse_report_input_json(serde_json::json!({
            "state": "progress",
            "summary": "json summary",
            "artifact_paths": ["json.txt"]
        }))
        .expect("report input");
        let flags = parsed.clone().merged(&args).expect("merged");
        assert_eq!(flags.state, TaskState::Progress);
        assert_eq!(flags.summary, "flag summary", "flags win over JSON");
        assert_eq!(flags.artifact_paths, ["flag.txt"]);
        assert_eq!(
            parsed.task_state().expect("json state"),
            TaskState::Progress
        );

        let mapped = parse(&["soramux", "task", "report", "--input-json", "{}"]);
        let Command::Task(TaskCommand::Report(args)) = mapped.command else {
            panic!("expected task report");
        };
        let error =
            parse_report_input_json(serde_json::json!({"state": "progress", "summary": ""}))
                .expect("report input")
                .merged(&args)
                .expect_err("missing summary");
        assert!(matches!(error, SdkError::InvalidArgument(_)));

        let cli = parse(&[
            "soramux",
            "task",
            "report",
            "--input-json",
            r#"{"state":"progress","summary":"json summary"}"#,
        ]);
        let Command::Task(TaskCommand::Report(args)) = cli.command else {
            panic!("expected task report");
        };
        let flags = parse_report_input_json(serde_json::json!({
            "state": "progress",
            "summary": "json summary"
        }))
        .expect("report input")
        .merged(&args)
        .expect("merged");
        assert_eq!(flags.summary, "json summary");
        assert_eq!(flags.state, TaskState::Progress);
    }

    #[test]
    fn send_input_json_and_flags_merge_with_flag_precedence() {
        let cli = parse(&[
            "soramux",
            "msg",
            "send",
            "--input-json",
            r#"{"to_session_id":"json-target","body":"json body","to_cluster_id":"json-cluster","artifact_paths":["json.txt"]}"#,
            "--to-session",
            "flag-target",
            "--body",
            "flag body",
            "--to-cluster",
            "flag-cluster",
            "--artifact",
            "flag.txt",
        ]);
        let Command::Msg(MsgCommand::Send(args)) = cli.command else {
            panic!("expected msg send");
        };
        let parsed = parse_send_input_json(serde_json::json!({
            "to_session_id": "json-target",
            "body": "json body",
            "to_cluster_id": "json-cluster",
            "artifact_paths": ["json.txt"]
        }))
        .expect("send input");
        assert_eq!(args.recipient(), Some("flag-target"));
        assert_eq!(args.message_body(), Some("flag body"));
        assert_eq!(args.to_cluster.as_deref(), Some("flag-cluster"));
        assert_eq!(args.artifacts, ["flag.txt"]);
        assert_eq!(parsed.to_session_id, "json-target");
        assert_eq!(parsed.body, "json body");
        assert_eq!(parsed.to_cluster_id.as_deref(), Some("json-cluster"));
        assert_eq!(parsed.artifact_paths, ["json.txt"]);

        let cli = parse(&[
            "soramux",
            "msg",
            "send",
            "--input-json",
            r#"{"to_session_id":"json-target","body":"json body"}"#,
        ]);
        let Command::Msg(MsgCommand::Send(args)) = cli.command else {
            panic!("expected msg send");
        };
        let flags = parse_send_input_json(serde_json::json!({
            "to_session_id": "json-target",
            "body": "json body"
        }))
        .expect("send input")
        .merged(&args)
        .expect("merged");
        assert_eq!(flags.to_session_id, "json-target");
        assert_eq!(flags.body, "json body");
        assert_eq!(flags.to_cluster_id, "");
        assert_eq!(flags.artifact_paths, Vec::<String>::new());
    }

    #[test]
    fn session_launch_input_json_and_flags_merge_with_flag_precedence() {
        let cli = parse(&[
            "soramux",
            "orchestrator",
            "session",
            "launch",
            "--input-json",
            r#"{"prompt":"json prompt","runtime_mode":"full-access","interaction_mode":"plan","workspace_strategy":"worktree","title":"json title"}"#,
            "--runtime-mode",
            "auto",
            "--interaction-mode",
            "default",
            "--workspace",
            "current",
            "--title",
            "flag title",
        ]);
        let Command::Orchestrator(OrchestratorCommand::Session(ManagedSessionCommand::Launch(
            args,
        ))) = cli.command
        else {
            panic!("expected session launch");
        };
        let input = parse_session_launch_input_json(serde_json::json!({
            "prompt": "json prompt",
            "runtime_mode": "full-access",
            "interaction_mode": "plan",
            "workspace_strategy": "worktree",
            "title": "json title"
        }))
        .expect("launch input");
        let flags = input.merged(&args).expect("merged");
        assert_eq!(flags.prompt, "json prompt");
        assert_eq!(flags.runtime_mode, v1::RuntimeMode::Auto);
        assert_eq!(flags.interaction_mode, "default");
        assert_eq!(flags.workspace_strategy, "current");
        assert_eq!(flags.title, "flag title");
    }

    #[test]
    fn session_launch_defaults_when_flags_and_json_are_unset() {
        let cli = parse(&[
            "soramux",
            "orchestrator",
            "session",
            "launch",
            "--input-json",
            r#"{"prompt":"json prompt"}"#,
        ]);
        let Command::Orchestrator(OrchestratorCommand::Session(ManagedSessionCommand::Launch(
            args,
        ))) = cli.command
        else {
            panic!("expected session launch");
        };
        let flags = parse_session_launch_input_json(serde_json::json!({"prompt": "json prompt"}))
            .expect("launch input")
            .merged(&args)
            .expect("merged");
        assert_eq!(flags.interaction_mode, "");
        assert_eq!(flags.workspace_strategy, "");
        assert_eq!(flags.runtime_mode, v1::RuntimeMode::Unspecified);
    }
}
