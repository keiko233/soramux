//! Command execution against the daemon via `soramux-sdk`.

use std::fmt::Write as _;

use anyhow::{Context as _, bail};
use serde::Serialize;
use soramux_sdk::{
    SdkError, SoramuxClient,
    v1::{
        AnalyzeWorktreesRequest, AskHumanRequest, CapabilitySource, DelegateTaskRequest,
        GetProfileCapabilitiesRequest, ListMessagesRequest, LockWorktreeRequest, PingRequest,
        PruneWorktreesRequest, RefreshAgentCapabilitiesRequest, RegisterPeerRequest,
        ReportTaskStatusRequest, ResolveAskRequest, SendMessageRequest, UnlockWorktreeRequest,
    },
};

use crate::ask::ask_and_wait;
use crate::cli::{
    AskArgs, AskCommand, CapabilitiesArgs, ClusterCommand, Command, DelegateArgs,
    DelegateInputJson, GlobalOptions, LockArgs, ManagedSessionCommand, MsgCommand,
    OrchestratorCommand, PairArgs, PruneArgs, ReportArgs, SendArgs, SessionLaunchInputJson,
    SshBootstrapArgs, TaskCommand, UnlockArgs, WorktreeCommand, read_input_json,
};
use crate::output::format_bytes;

/// Executes one non-MCP command.
///
/// # Errors
/// Returns [`SdkError`] for daemon/RPC failures and `anyhow` errors for local
/// output failures.
pub async fn execute(
    client: &SoramuxClient,
    options: &GlobalOptions,
    command: Command,
) -> anyhow::Result<()> {
    match command {
        Command::Ask(args) => handle_ask(client, options, args).await,
        Command::Msg(MsgCommand::Send(args)) => handle_send(client, options, args).await,
        Command::Msg(MsgCommand::List(args)) => {
            handle_list_messages(client, options, args.limit).await
        }
        Command::Task(TaskCommand::Report(args)) => handle_report(client, options, args).await,
        Command::Task(TaskCommand::Status(args)) => {
            let task = client
                .get_task_status(soramux_sdk::v1::GetTaskStatusRequest {
                    session_id: options.require_session()?.to_owned(),
                    task_id: args.task_id,
                    ..Default::default()
                })
                .await?;
            print_task(options, &task)
        }
        Command::Task(TaskCommand::Cancel(args)) => {
            let task = client
                .cancel_task(soramux_sdk::v1::CancelTaskRequest {
                    session_id: options.require_session()?.to_owned(),
                    task_id: args.task_id,
                    reason: args.reason,
                    cleanup_worktree: args.cleanup_worktree,
                    ..Default::default()
                })
                .await?;
            print_task(options, &task)
        }
        Command::Task(TaskCommand::List(args)) => {
            let response = client
                .list_subagents(soramux_sdk::v1::ListSubagentsRequest {
                    session_id: options.require_session()?.to_owned(),
                    include_finished: args.include_finished,
                    ..Default::default()
                })
                .await?;
            print_tasks(options, &response.tasks)
        }
        Command::Delegate(args) => handle_delegate(client, options, args).await,
        Command::Orchestrator(command) => handle_orchestrator(client, options, command).await,
        Command::Worktree(WorktreeCommand::List(args)) => {
            handle_worktree_analyze(client, options, &args.project, false).await
        }
        Command::Worktree(WorktreeCommand::Analyze(args)) => {
            handle_worktree_analyze(client, options, &args.project, true).await
        }
        Command::Worktree(WorktreeCommand::Prune(args)) => {
            handle_worktree_prune(client, options, args).await
        }
        Command::Worktree(WorktreeCommand::Lock(args)) => {
            handle_worktree_lock(client, options, args).await
        }
        Command::Worktree(WorktreeCommand::Unlock(args)) => {
            handle_worktree_unlock(client, options, args).await
        }
        Command::Cluster(command) => handle_cluster(client, options, command).await,
        Command::Account(_)
        | Command::Agents(_)
        | Command::Session(_)
        | Command::Mcp(_)
        | Command::Integrate(_)
        | Command::Acp => {
            bail!("internal dispatch error")
        }
    }
}

async fn handle_cluster(
    client: &SoramuxClient,
    options: &GlobalOptions,
    command: ClusterCommand,
) -> anyhow::Result<()> {
    match command {
        ClusterCommand::Info => handle_cluster_info(client, options).await,
        ClusterCommand::List => handle_cluster_list(client, options).await,
        ClusterCommand::Pair(args) => handle_cluster_pair(client, options, args).await,
        ClusterCommand::Remove { cluster_id } => {
            client.remove_peer(&cluster_id).await?;
            if options.json {
                print_json(&serde_json::json!({ "removed": cluster_id }))?;
            } else {
                println!("removed peer {cluster_id}");
            }
            Ok(())
        }
        ClusterCommand::Ping => handle_cluster_ping(client, options).await,
        ClusterCommand::Capabilities(args) => {
            handle_cluster_capabilities(client, options, args).await
        }
        ClusterCommand::SshBootstrap(args) => {
            handle_cluster_ssh_bootstrap(client, options, args).await
        }
    }
}

async fn handle_cluster_ssh_bootstrap(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: SshBootstrapArgs,
) -> anyhow::Result<()> {
    if let Some(alias) = &args.alias {
        soramux_sdk::ClusterId::parse(alias)
            .map_err(|error| SdkError::InvalidArgument(error.to_string()))?;
    }
    let mode = args.mode.map_or(
        soramux_sdk::v1::SshPeerMode::SSH_PEER_MODE_UNSPECIFIED,
        crate::cli::SshPeerModeArg::to_proto,
    );
    let peer = client
        .bootstrap_ssh_peer(soramux_sdk::v1::BootstrapSshPeerRequest {
            ssh_destination: args.destination.clone(),
            ssh_port: args.port,
            alias: args.alias.unwrap_or_default(),
            mode: mode.into(),
            remote_peer_listen_addr: args.remote_peer_listen.unwrap_or_default(),
            install_if_missing: args.install_if_missing,
            ..Default::default()
        })
        .await?;
    if options.json {
        return print_json(&peer);
    }
    let r = peer.r#ref.as_option().cloned().unwrap_or_default();
    println!(
        "bootstrapped SSH peer {} ({}) via {}",
        r.cluster_id, peer.endpoint_url, args.destination
    );
    if !peer.ed25519_pubkey.is_empty() {
        let (fingerprint, short) = fingerprints(&peer.ed25519_pubkey);
        println!("fingerprint: {fingerprint} ({short})");
    }
    Ok(())
}

/// `ed25519-…` fingerprint plus the short form operators compare out of band.
fn fingerprints(pubkey: &str) -> (String, String) {
    soramux_sdk::PeerPublicKey::decode(pubkey).map_or_else(
        |_| ("-".to_owned(), "-".to_owned()),
        |key| (key.fingerprint(), key.short_fingerprint()),
    )
}

async fn handle_cluster_info(
    client: &SoramuxClient,
    options: &GlobalOptions,
) -> anyhow::Result<()> {
    let info = client.get_cluster_info().await?;
    if options.json {
        return print_json(&info);
    }
    let me = info.self_.as_option().cloned().unwrap_or_default();
    let (fingerprint, short) = fingerprints(&info.ed25519_pubkey);
    println!("cluster id:   {}", me.cluster_id);
    println!("name:         {}", empty_as(&me.display_name, "-"));
    println!("version:      {}", info.daemon_version);
    println!("platform:     {}/{}", me.os, me.arch);
    println!("sessions:     {} active", info.active_sessions);
    println!("public key:   {}", empty_as(&info.ed25519_pubkey, "-"));
    println!("fingerprint:  {fingerprint} ({short})");
    println!(
        "peer listen:  {}",
        empty_as(&info.peer_endpoint_url, "disabled (no --peer-listen)")
    );
    Ok(())
}

async fn handle_cluster_list(
    client: &SoramuxClient,
    options: &GlobalOptions,
) -> anyhow::Result<()> {
    let response = client.list_peers().await?;
    if options.json {
        return print_json(&response);
    }
    if response.peers.is_empty() {
        println!("no peers; pair one with `soramux cluster pair --endpoint https://<peer>:<port>`");
        return Ok(());
    }
    let rows: Vec<[String; 6]> = response
        .peers
        .iter()
        .map(|peer| {
            let r = peer.r#ref.as_option().cloned().unwrap_or_default();
            [
                r.cluster_id,
                empty_as(&r.display_name, "-").to_owned(),
                empty_as(&peer.endpoint_url, "(inbound only)").to_owned(),
                yes_no(peer.online).to_owned(),
                format!("{} ms", peer.rtt_ms),
                fingerprints(&peer.ed25519_pubkey).1,
            ]
        })
        .collect();
    print_table(
        &[
            "CLUSTER",
            "ALIAS",
            "ENDPOINT",
            "ONLINE",
            "RTT",
            "FINGERPRINT",
        ],
        &rows,
    );
    Ok(())
}

async fn handle_cluster_pair(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: PairArgs,
) -> anyhow::Result<()> {
    if let Some(alias) = &args.alias {
        soramux_sdk::ClusterId::parse(alias)
            .map_err(|error| SdkError::InvalidArgument(error.to_string()))?;
    }
    if let Some(key) = &args.pubkey {
        soramux_sdk::PeerPublicKey::decode(key)
            .map_err(|error| SdkError::InvalidArgument(error.to_string()))?;
    }
    let peer = client
        .register_peer(RegisterPeerRequest {
            alias: args.alias.unwrap_or_default(),
            endpoint_url: args.endpoint,
            ed25519_pubkey: args.pubkey.clone().unwrap_or_default(),
            auth_token: args.pairing_token.unwrap_or_default(),
            ..Default::default()
        })
        .await?;
    if options.json {
        return print_json(&peer);
    }
    let r = peer.r#ref.as_option().cloned().unwrap_or_default();
    let (fingerprint, short) = fingerprints(&peer.ed25519_pubkey);
    println!("paired with {} ({})", r.cluster_id, peer.endpoint_url);
    println!("fingerprint: {fingerprint} ({short})");
    if args.pubkey.is_none() {
        println!("verify this fingerprint out of band with `soramux cluster info` on the peer");
    }
    Ok(())
}

async fn handle_cluster_ping(
    client: &SoramuxClient,
    options: &GlobalOptions,
) -> anyhow::Result<()> {
    let started = std::time::Instant::now();
    let pong = client
        .ping(PingRequest {
            client_unix_ms: jiff::Timestamp::now().as_millisecond(),
            ..Default::default()
        })
        .await?;
    let rtt_ms = started.elapsed().as_millis();
    if options.json {
        return print_json(&serde_json::json!({
            "cluster_id": pong.cluster_id,
            "server_unix_ms": pong.server_unix_ms,
            "rtt_ms": rtt_ms,
        }));
    }
    println!("pong from {} in {rtt_ms} ms", pong.cluster_id);
    Ok(())
}

async fn handle_cluster_capabilities(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: CapabilitiesArgs,
) -> anyhow::Result<()> {
    let provider = args
        .provider
        .map_or_else(Default::default, crate::cli::ProviderArg::to_proto);
    let profile_id = args.profile.unwrap_or_default();
    let response = if args.refresh {
        client
            .refresh_agent_capabilities(RefreshAgentCapabilitiesRequest {
                provider: provider.into(),
                profile_id,
                force: true,
                ..Default::default()
            })
            .await?
    } else {
        client
            .get_profile_capabilities(GetProfileCapabilitiesRequest {
                provider: provider.into(),
                profile_id,
                ..Default::default()
            })
            .await?
    };
    if options.json {
        return print_json(&response);
    }
    if response.agents.is_empty() {
        println!("no capabilities reported");
        return Ok(());
    }

    for agent in &response.agents {
        println!(
            "{} ({}) profile={} source={} in_flight={} auth_required={} fetched={} fetched_unix_ms={}",
            empty_as(&agent.display_name, "agent"),
            provider_label(agent.provider.as_known()),
            empty_as(&agent.profile_id, "default"),
            source_label(agent.source_kind.as_known()),
            yes_no(agent.in_flight),
            yes_no(agent.auth_required),
            fetched_label(agent.fetched_unix_ms),
            agent.fetched_unix_ms,
        );
        if !agent.error_message.is_empty() {
            println!("  error: {}", agent.error_message);
        }
        if agent.models.is_empty() {
            println!("  models: (none)");
            continue;
        }
        for model in &agent.models {
            println!("  model {} ({})", model.name, model.id);
            if !model.description.is_empty() {
                println!("    {}", model.description);
            }
            let efforts = if model.supported_efforts.is_empty() {
                &agent.efforts
            } else {
                &model.supported_efforts
            };
            if efforts.is_empty() {
                println!("    efforts: (none)");
            } else {
                let default_effort = if model.default_effort.is_empty() {
                    empty_as(&agent.default_reasoning_effort, "agent default")
                } else {
                    &model.default_effort
                };
                let rendered = efforts
                    .iter()
                    .map(|effort| {
                        let name = empty_as(&effort.name, &effort.id);
                        if effort.id == default_effort {
                            format!("{name} [default]")
                        } else {
                            name.to_owned()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("    efforts: {rendered}");
            }
        }
    }
    Ok(())
}

fn provider_label(provider: Option<soramux_sdk::v1::AgentProvider>) -> &'static str {
    match provider {
        Some(soramux_sdk::v1::AgentProvider::ClaudeCode) => "claude-code",
        Some(soramux_sdk::v1::AgentProvider::Codex) => "codex",
        Some(soramux_sdk::v1::AgentProvider::Antigravity) => "antigravity",
        Some(soramux_sdk::v1::AgentProvider::Opencode) => "opencode",
        Some(soramux_sdk::v1::AgentProvider::Cursor) => "cursor",
        Some(soramux_sdk::v1::AgentProvider::Custom) => "custom",
        _ => "unspecified",
    }
}

fn source_label(source: Option<CapabilitySource>) -> &'static str {
    match source {
        Some(CapabilitySource::LocalCache) => "local_cache",
        Some(CapabilitySource::CliProbe) => "cli_probe",
        Some(CapabilitySource::AcpProbe) => "acp_probe",
        Some(CapabilitySource::AcpLive) => "acp_live",
        Some(CapabilitySource::None) => "none",
        _ => "unspecified",
    }
}

fn fetched_label(fetched_unix_ms: i64) -> String {
    if fetched_unix_ms <= 0 {
        return "never".to_owned();
    }
    jiff::Timestamp::from_millisecond(fetched_unix_ms).map_or_else(
        |_| fetched_unix_ms.to_string(),
        |timestamp| timestamp.to_string(),
    )
}

async fn handle_ask(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: AskArgs,
) -> anyhow::Result<()> {
    if let Some(action) = args.action {
        return match action {
            AskCommand::Resolve {
                ask_id,
                answer,
                option_id,
                cancel,
            } => handle_resolve(client, options, ask_id, answer, option_id, cancel).await,
            AskCommand::List => handle_list_asks(client, options).await,
        };
    }

    let flags = if let Some(value) = read_input_json(args.input_json.as_deref(), std::io::stdin())?
    {
        crate::cli::parse_ask_input_json(value)?.merged(&args)?
    } else {
        crate::cli::AskInputJson::default().merged(&args)?
    };
    let session = options.require_session()?.to_owned();
    let wait_timeout_ms = crate::ask::timeout_secs_to_millis(flags.timeout_secs);
    let request = AskHumanRequest {
        session_id: session,
        question: flags.question,
        suggested_options: flags.options,
        blocking: flags.blocking,
        wait_timeout_ms,
        ..Default::default()
    };

    if flags.blocking {
        let ask = ask_and_wait(client, request).await?;
        if let Some(resolution) = crate::ask::resolution_of(&ask) {
            if options.json {
                print_json(&serde_json::json!({
                    "ask": ask,
                    "resolution": resolution,
                }))?;
            } else {
                println!("{}", resolution_text(resolution));
            }
        } else if options.json {
            print_json(&serde_json::json!({
                "status": "still_pending",
                "ask": ask,
                "next_hint": STILL_PENDING_HINT,
            }))?;
        } else {
            println!("{STILL_PENDING_HINT}");
        }
    } else {
        let ask = client.ask_human(request).await?;
        if options.json {
            print_json(&ask)?;
        } else {
            println!("{}", ask.ask_id);
        }
    }
    Ok(())
}

/// Shared guidance printed when a bounded blocking wait expires.
pub const STILL_PENDING_HINT: &str = "The human has not answered yet. End your turn; soramux will wake you automatically when \
     they answer.";

fn resolution_text(resolution: &soramux_sdk::v1::AskResolution) -> String {
    if resolution.cancelled {
        return "(cancelled)".to_owned();
    }
    if !resolution.answer.is_empty() {
        return resolution.answer.clone();
    }
    if !resolution.selected_option_id.is_empty() {
        return resolution.selected_option_id.clone();
    }
    "(no answer)".to_owned()
}

async fn handle_resolve(
    client: &SoramuxClient,
    options: &GlobalOptions,
    ask_id: String,
    answer: Option<String>,
    option_id: Option<String>,
    cancel: bool,
) -> anyhow::Result<()> {
    let resolution = client
        .resolve_ask(ResolveAskRequest {
            ask_id: ask_id.clone(),
            answer: answer.unwrap_or_default(),
            selected_option_id: option_id.unwrap_or_default(),
            cancelled: cancel,
            ..Default::default()
        })
        .await?;
    if options.json {
        print_json(&resolution)?;
    } else if cancel {
        println!("cancelled ask {ask_id}");
    } else {
        println!("resolved ask {ask_id}: {}", resolution_text(&resolution));
    }
    Ok(())
}

async fn handle_list_asks(client: &SoramuxClient, options: &GlobalOptions) -> anyhow::Result<()> {
    let response = client.list_pending_asks().await?;
    if options.json {
        print_json(&response)?;
        return Ok(());
    }
    if response.asks.is_empty() {
        println!("no pending asks");
        return Ok(());
    }
    let rows: Vec<[String; 4]> = response
        .asks
        .iter()
        .map(|ask| {
            [
                ask.ask_id.clone(),
                ask_kind_label(ask.kind.as_known()).to_owned(),
                ask.session_id.clone(),
                ask.question.clone(),
            ]
        })
        .collect();
    print_table(&["ASK", "KIND", "SESSION", "QUESTION"], &rows);
    Ok(())
}

fn ask_kind_label(kind: Option<soramux_sdk::v1::AskKind>) -> &'static str {
    match kind {
        Some(soramux_sdk::v1::AskKind::Question) => "question",
        Some(soramux_sdk::v1::AskKind::Permission) => "permission",
        Some(soramux_sdk::v1::AskKind::Elicitation) => "elicitation",
        Some(soramux_sdk::v1::AskKind::Secret) => "secret",
        _ => "unspecified",
    }
}

async fn handle_send(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: SendArgs,
) -> anyhow::Result<()> {
    let from_session = options.require_session()?.to_owned();
    let flags = match read_input_json(args.input_json.as_deref(), std::io::stdin())? {
        Some(value) => crate::cli::parse_send_input_json(value)?.merged(&args)?,
        None => crate::cli::SendInputJson::default().merged(&args)?,
    };
    let message = client
        .send_message(SendMessageRequest {
            from_session_id: from_session,
            to_session_id: flags.to_session_id,
            to_cluster_id: flags.to_cluster_id,
            body: flags.body,
            artifact_paths: flags.artifact_paths,
            ..Default::default()
        })
        .await?;
    if options.json {
        print_json(&message)?;
    } else {
        println!("{}", message.message_id);
    }
    Ok(())
}

async fn handle_list_messages(
    client: &SoramuxClient,
    options: &GlobalOptions,
    limit: u32,
) -> anyhow::Result<()> {
    let session = options.require_session()?.to_owned();
    let response = client
        .list_messages(ListMessagesRequest {
            session_id: session,
            limit,
            ..Default::default()
        })
        .await?;
    if options.json {
        print_json(&response)?;
        return Ok(());
    }
    if response.messages.is_empty() {
        println!("no messages");
        return Ok(());
    }
    for message in &response.messages {
        let from = if message.from_cluster_id.is_empty() {
            message.from_session_id.clone()
        } else {
            format!("{}:{}", message.from_cluster_id, message.from_session_id)
        };
        let to = if message.to_cluster_id.is_empty() {
            message.to_session_id.clone()
        } else {
            format!("{}:{}", message.to_cluster_id, message.to_session_id)
        };
        println!("[{}] {from} -> {to}: {}", message.unix_ms, message.body);
        if !message.artifact_paths.is_empty() {
            println!("  artifacts: {}", message.artifact_paths.join(", "));
        }
    }
    Ok(())
}

async fn handle_report(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: ReportArgs,
) -> anyhow::Result<()> {
    let session = options.require_session()?.to_owned();
    let flags = match read_input_json(args.input_json.as_deref(), std::io::stdin())? {
        Some(value) => crate::cli::parse_report_input_json(value)?.merged(&args)?,
        None => crate::cli::ReportInputJson::default().merged(&args)?,
    };
    let report = client
        .report_task_status(ReportTaskStatusRequest {
            session_id: session,
            state: flags.state.as_str().to_owned(),
            summary: flags.summary,
            artifact_paths: flags.artifact_paths,
            ..Default::default()
        })
        .await?;
    if options.json {
        print_json(&report)?;
    } else {
        println!("reported {} ({})", report.state, report.report_id);
    }
    Ok(())
}

async fn handle_delegate(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: DelegateArgs,
) -> anyhow::Result<()> {
    let parent = options.require_session()?.to_owned();
    let input = match read_input_json(args.input_json.as_deref(), std::io::stdin())? {
        Some(value) => Some(crate::cli::parse_delegate_input_json(value)?),
        None => None,
    };
    let flags = match input {
        Some(input) => input.merged(&args)?,
        None => DelegateInputJson::default().merged(&args)?,
    };
    if !flags.target_cluster_id.is_empty() {
        soramux_sdk::ClusterId::parse(&flags.target_cluster_id)
            .map_err(|error| SdkError::InvalidArgument(error.to_string()))?;
    }
    if !flags.provider_id.trim().is_empty() {
        soramux_core::agent::ProviderId::parse(flags.provider_id.trim())
            .map_err(|error| SdkError::InvalidArgument(error.to_string()))?;
    }
    let response = client
        .delegate_task(DelegateTaskRequest {
            parent_session_id: parent,
            target_cluster_id: flags.target_cluster_id,
            provider: flags.provider.unwrap_or_default().into(),
            provider_id: flags.provider_id,
            profile_id: flags.profile_id,
            runtime_kind: flags.runtime.unwrap_or_default().into(),
            project_id: flags.project_id,
            prompt: flags.prompt,
            create_worktree: flags.create_worktree,
            model_id: flags.model_id,
            reasoning_effort: flags.reasoning_effort,
            role: flags.role,
            isolation: flags.isolation.into(),
            mode: flags.mode.into(),
            timeout_ms: flags.timeout_ms,
            runtime_mode: flags.runtime_mode.into(),
            interaction_mode: flags.interaction_mode,
            title: flags.title,
            client_request_id: flags.client_request_id,
            ..Default::default()
        })
        .await?;
    print_delegated(options, &response)
}

fn runtime_mode_slug(mode: Option<soramux_sdk::v1::RuntimeMode>) -> &'static str {
    match mode {
        Some(soramux_sdk::v1::RuntimeMode::ApprovalRequired) => "approval-required",
        Some(soramux_sdk::v1::RuntimeMode::AutoAcceptEdits) => "auto-accept-edits",
        Some(soramux_sdk::v1::RuntimeMode::Auto) => "auto",
        Some(soramux_sdk::v1::RuntimeMode::FullAccess) => "full-access",
        _ => "inherit",
    }
}

fn work_state_slug(state: Option<soramux_sdk::v1::TaskWorkState>) -> &'static str {
    match state {
        Some(soramux_sdk::v1::TaskWorkState::Working) => "working",
        Some(soramux_sdk::v1::TaskWorkState::WaitingAsk) => "waiting_ask",
        Some(soramux_sdk::v1::TaskWorkState::WaitingForChildren) => "waiting_for_children",
        Some(soramux_sdk::v1::TaskWorkState::ResultAvailable) => "result_available",
        Some(soramux_sdk::v1::TaskWorkState::Failed) => "failed",
        Some(soramux_sdk::v1::TaskWorkState::Cancelled) => "cancelled",
        _ => "unspecified",
    }
}

fn isolation_slug(isolation: Option<soramux_sdk::v1::TaskIsolation>) -> &'static str {
    match isolation {
        Some(soramux_sdk::v1::TaskIsolation::Shared) => "shared",
        Some(soramux_sdk::v1::TaskIsolation::Worktree) => "worktree",
        _ => "unspecified",
    }
}

fn status_slug(status: Option<soramux_sdk::v1::SessionStatus>) -> &'static str {
    match status {
        Some(soramux_sdk::v1::SessionStatus::Starting) => "starting",
        Some(soramux_sdk::v1::SessionStatus::Idle) => "idle",
        Some(soramux_sdk::v1::SessionStatus::Running) => "running",
        Some(soramux_sdk::v1::SessionStatus::WaitingAsk) => "waiting_ask",
        Some(soramux_sdk::v1::SessionStatus::Stopped) => "stopped",
        Some(soramux_sdk::v1::SessionStatus::Failed) => "failed",
        Some(soramux_sdk::v1::SessionStatus::Completed) => "completed",
        _ => "unspecified",
    }
}

/// JSON-friendly delegated-task view with slug enums.
fn task_json(task: &soramux_sdk::v1::DelegatedTask) -> serde_json::Value {
    serde_json::json!({
        "task_id": task.task_id,
        "cluster_id": task.cluster_id,
        "parent_session_id": task.parent_session_id,
        "child_session_id": task.child_session_id,
        "client_request_id": task.client_request_id,
        "role": task.role,
        "title": task.title,
        "isolation": isolation_slug(task.isolation.as_known()),
        "work_state": work_state_slug(task.work_state.as_known()),
        "summary": task.summary,
        "artifact_paths": task.artifact_paths,
        "delivered": task.delivered,
        "provider_id": task.provider_id,
        "model_id": task.model_id,
        "reasoning_effort": task.reasoning_effort,
        "created_unix_ms": task.created_unix_ms,
        "updated_unix_ms": task.updated_unix_ms,
        "completed_unix_ms": task.completed_unix_ms,
    })
}

fn print_task(
    options: &GlobalOptions,
    task: &soramux_sdk::v1::DelegatedTask,
) -> anyhow::Result<()> {
    if options.json {
        return print_json(&task_json(task));
    }
    println!(
        "{} {} {}",
        task.task_id,
        work_state_slug(task.work_state.as_known()),
        empty_as(&task.title, "-")
    );
    if !task.summary.is_empty() {
        println!("  summary: {}", task.summary);
    }
    println!("  child:   {}", task.child_session_id);
    Ok(())
}

fn print_delegated(
    options: &GlobalOptions,
    response: &soramux_sdk::v1::DelegateTaskResponse,
) -> anyhow::Result<()> {
    if options.json {
        return print_json(&serde_json::json!({
            "task_id": response.task_id,
            "child_session_id": response.child_session_id,
            "target_cluster_id": response.target_cluster_id,
            "work_state": work_state_slug(response.work_state.as_known()),
            "summary": response.summary,
            "next_hint": response.next_hint,
        }));
    }
    println!(
        "{} {} {}",
        response.task_id,
        work_state_slug(response.work_state.as_known()),
        empty_as(&response.child_session_id, "-")
    );
    if !response.summary.is_empty() {
        println!("  summary: {}", response.summary);
    }
    if !response.next_hint.is_empty() {
        println!("  next:    {}", response.next_hint);
    }
    Ok(())
}

fn print_tasks(
    options: &GlobalOptions,
    tasks: &[soramux_sdk::v1::DelegatedTask],
) -> anyhow::Result<()> {
    if options.json {
        let values: Vec<serde_json::Value> = tasks.iter().map(task_json).collect();
        return print_json(&serde_json::json!({ "tasks": values }));
    }
    if tasks.is_empty() {
        println!("no subagents");
        return Ok(());
    }
    let rows: Vec<[String; 5]> = tasks
        .iter()
        .map(|task| {
            [
                task.task_id.clone(),
                work_state_slug(task.work_state.as_known()).to_owned(),
                empty_as(&task.role, "-").to_owned(),
                empty_as(&task.title, "-").to_owned(),
                task.child_session_id.clone(),
            ]
        })
        .collect();
    print_table(&["TASK", "STATE", "ROLE", "TITLE", "CHILD"], &rows);
    Ok(())
}

async fn handle_orchestrator(
    client: &SoramuxClient,
    options: &GlobalOptions,
    command: OrchestratorCommand,
) -> anyhow::Result<()> {
    match command {
        OrchestratorCommand::Capabilities(args) => {
            handle_orchestrator_capabilities(client, options, args).await
        }
        OrchestratorCommand::Session(command) => {
            handle_managed_session(client, options, command).await
        }
    }
}

async fn handle_orchestrator_capabilities(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: crate::cli::OrchestratorCapabilitiesArgs,
) -> anyhow::Result<()> {
    let response = client
        .get_orchestrator_capabilities(soramux_sdk::v1::GetOrchestratorCapabilitiesRequest {
            session_id: options.require_session()?.to_owned(),
            search: args.search,
            ..Default::default()
        })
        .await?;
    if options.json {
        let providers: Vec<serde_json::Value> = response
            .providers
            .iter()
            .map(|provider| {
                serde_json::json!({
                    "provider_id": provider.provider_id,
                    "display_name": provider.display_name,
                    "can_run_child_task": provider.can_run_child_task,
                    "profiles": provider.profiles.iter().map(|profile| serde_json::json!({
                        "profile_id": profile.profile_id,
                        "name": profile.name,
                        "short_badge": profile.short_badge,
                        "auth_ready": profile.auth_ready,
                    })).collect::<Vec<_>>(),
                    "models": provider.models.iter().map(|model| serde_json::json!({
                        "id": model.id,
                        "name": model.name,
                        "short_name": model.short_name,
                        "efforts": model.efforts,
                        "default_effort": model.default_effort,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        return print_json(&serde_json::json!({
            "caller_session_id": response.caller_session_id,
            "inherited_provider_id": response.inherited_provider_id,
            "inherited_profile_id": response.inherited_profile_id,
            "inherited_model_id": response.inherited_model_id,
            "inherited_reasoning_effort": response.inherited_reasoning_effort,
            "runtime_mode": runtime_mode_slug(response.runtime_mode.as_known()),
            "allowed_runtime_modes": response
                .allowed_runtime_modes
                .iter()
                .map(|mode| runtime_mode_slug(mode.as_known()))
                .collect::<Vec<_>>(),
            "max_depth": response.max_depth,
            "max_concurrent_children": response.max_concurrent_children,
            "caller_depth": response.caller_depth,
            "providers": providers,
        }));
    }
    println!(
        "runtime mode: {} (allowed: {})",
        runtime_mode_slug(response.runtime_mode.as_known()),
        response
            .allowed_runtime_modes
            .iter()
            .map(|mode| runtime_mode_slug(mode.as_known()))
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "depth: {}/{}  children: max {}",
        response.caller_depth, response.max_depth, response.max_concurrent_children
    );
    for provider in &response.providers {
        println!(
            "{} ({}){} — {} model(s)",
            provider.provider_id,
            empty_as(&provider.display_name, "-"),
            if provider.can_run_child_task {
                ""
            } else {
                " [no ACP]"
            },
            provider.models.len()
        );
        for profile in &provider.profiles {
            println!(
                "  [{}] {} {}",
                profile.short_badge,
                profile.name,
                if profile.auth_ready {
                    ""
                } else {
                    "(not authenticated)"
                }
            );
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "one match arm per managed-session subcommand"
)]
async fn handle_managed_session(
    client: &SoramuxClient,
    options: &GlobalOptions,
    command: ManagedSessionCommand,
) -> anyhow::Result<()> {
    match command {
        ManagedSessionCommand::Launch(args) => {
            let input = match read_input_json(args.input_json.as_deref(), std::io::stdin())? {
                Some(value) => Some(crate::cli::parse_session_launch_input_json(value)?),
                None => None,
            };
            let flags = match input {
                Some(input) => input.merged(&args)?,
                None => SessionLaunchInputJson::default().merged(&args)?,
            };
            let summary = client
                .launch_session(soramux_sdk::v1::LaunchSessionRequest {
                    caller_session_id: options.require_session()?.to_owned(),
                    project_id: flags.project_id,
                    provider_id: flags.provider_id,
                    profile_id: flags.profile_id,
                    model_id: flags.model_id,
                    reasoning_effort: flags.reasoning_effort,
                    runtime_mode: flags.runtime_mode.into(),
                    interaction_mode: flags.interaction_mode,
                    workspace_strategy: flags.workspace_strategy,
                    base_branch: flags.base_branch,
                    title: flags.title,
                    prompt: flags.prompt,
                    client_request_id: flags.client_request_id,
                    ..Default::default()
                })
                .await?;
            print_managed_summary(options, &summary)
        }
        ManagedSessionCommand::List(args) => {
            let response = client
                .list_managed_sessions(soramux_sdk::v1::ListManagedSessionsRequest {
                    caller_session_id: options.require_session()?.to_owned(),
                    project_id: args.project.unwrap_or_default(),
                    include_stopped: args.include_stopped,
                    include_subagents: args.include_subagents,
                    ..Default::default()
                })
                .await?;
            if options.json {
                let sessions: Vec<serde_json::Value> =
                    response.sessions.iter().map(managed_summary_json).collect();
                return print_json(&serde_json::json!({ "sessions": sessions }));
            }
            if response.sessions.is_empty() {
                println!("no managed sessions");
                return Ok(());
            }
            let rows: Vec<[String; 5]> = response
                .sessions
                .iter()
                .map(|session| {
                    [
                        session.session_id.clone(),
                        status_slug(session.status.as_known()).to_owned(),
                        runtime_mode_slug(session.runtime_mode.as_known()).to_owned(),
                        empty_as(&session.title, "-").to_owned(),
                        session.updated_unix_ms.to_string(),
                    ]
                })
                .collect();
            print_table(
                &["SESSION", "STATUS", "RUNTIME", "TITLE", "UPDATED_MS"],
                &rows,
            );
            Ok(())
        }
        ManagedSessionCommand::Read(args) => {
            let response = client
                .read_session(soramux_sdk::v1::ReadSessionRequest {
                    caller_session_id: options.require_session()?.to_owned(),
                    session_id: args.session_id,
                    max_transcript_chars: args.max_transcript_chars,
                    ..Default::default()
                })
                .await?;
            if options.json {
                let mut value = response
                    .session
                    .as_option()
                    .map_or_else(|| serde_json::json!({}), managed_summary_json);
                value["last_assistant_text"] =
                    serde_json::Value::String(response.last_assistant_text);
                value["transcript_len"] = response.transcript_len.into();
                value["subagents"] =
                    serde_json::Value::Array(response.subagents.iter().map(task_json).collect());
                return print_json(&value);
            }
            if let Some(session) = response.session.as_option() {
                println!("{} {}", session.session_id, empty_as(&session.title, "-"));
                println!("  status:   {}", status_slug(session.status.as_known()));
                println!(
                    "  runtime:  {}",
                    runtime_mode_slug(session.runtime_mode.as_known())
                );
                println!("  workdir:  {}", empty_as(&session.working_dir, "-"));
                println!("  branch:   {}", empty_as(&session.git_branch, "-"));
                println!("  subagents: {}", response.subagents.len());
                if !response.last_assistant_text.is_empty() {
                    println!("--- last assistant text ---");
                    println!("{}", response.last_assistant_text);
                }
            }
            Ok(())
        }
        ManagedSessionCommand::Send(args) => {
            let summary = client
                .send_to_session(soramux_sdk::v1::SendToSessionRequest {
                    caller_session_id: options.require_session()?.to_owned(),
                    session_id: args.session_id,
                    text: args.text,
                    ..Default::default()
                })
                .await?;
            print_managed_summary(options, &summary)
        }
        ManagedSessionCommand::Cancel(args) => {
            let summary = client
                .cancel_managed_session(soramux_sdk::v1::CancelManagedSessionRequest {
                    caller_session_id: options.require_session()?.to_owned(),
                    session_id: args.session_id,
                    stop: args.stop,
                    ..Default::default()
                })
                .await?;
            print_managed_summary(options, &summary)
        }
        ManagedSessionCommand::RuntimeMode(args) => {
            let runtime_mode = crate::cli::parse_runtime_mode_slug(&args.mode)
                .ok_or_else(|| anyhow::anyhow!("unknown runtime mode `{}`", args.mode))?;
            let session = client
                .set_session_runtime_mode(soramux_sdk::v1::SetSessionRuntimeModeRequest {
                    session_id: args.session_id,
                    runtime_mode: runtime_mode.into(),
                    ..Default::default()
                })
                .await?;
            if options.json {
                return print_json(&serde_json::json!({
                    "session_id": session.session_id,
                    "runtime_mode": runtime_mode_slug(session.runtime_mode.as_known()),
                }));
            }
            println!(
                "{} runtime mode: {}",
                session.session_id,
                runtime_mode_slug(session.runtime_mode.as_known())
            );
            Ok(())
        }
    }
}

fn managed_summary_json(summary: &soramux_sdk::v1::ManagedSessionSummary) -> serde_json::Value {
    serde_json::json!({
        "session_id": summary.session_id,
        "cluster_id": summary.cluster_id,
        "title": summary.title,
        "provider_id": summary.provider_id,
        "profile_id": summary.profile_id,
        "model_id": summary.model_id,
        "reasoning_effort": summary.reasoning_effort,
        "project_id": summary.project_id,
        "working_dir": summary.working_dir,
        "git_branch": summary.git_branch,
        "status": status_slug(summary.status.as_known()),
        "parent_session_id": summary.parent_session_id,
        "runtime_mode": runtime_mode_slug(summary.runtime_mode.as_known()),
        "created_unix_ms": summary.created_unix_ms,
        "updated_unix_ms": summary.updated_unix_ms,
        "launched_by_session_id": summary.launched_by_session_id,
    })
}

fn print_managed_summary(
    options: &GlobalOptions,
    summary: &soramux_sdk::v1::ManagedSessionSummary,
) -> anyhow::Result<()> {
    if options.json {
        return print_json(&managed_summary_json(summary));
    }
    println!(
        "{} {} {}",
        summary.session_id,
        status_slug(summary.status.as_known()),
        empty_as(&summary.title, "-")
    );
    println!(
        "  runtime: {}",
        runtime_mode_slug(summary.runtime_mode.as_known())
    );
    println!("  workdir: {}", empty_as(&summary.working_dir, "-"));
    Ok(())
}

async fn handle_worktree_analyze(
    client: &SoramuxClient,
    options: &GlobalOptions,
    project: &str,
    detailed: bool,
) -> anyhow::Result<()> {
    let response = client
        .analyze_worktrees(AnalyzeWorktreesRequest {
            project_id: project.to_owned(),
            ..Default::default()
        })
        .await?;
    if options.json {
        print_json(&response)?;
        return Ok(());
    }
    if response.worktrees.is_empty() {
        println!("no worktrees for project {project}");
        return Ok(());
    }
    if detailed {
        for worktree in &response.worktrees {
            println!("{}  {}", worktree.slug, worktree.path);
            println!(
                "  branch:   {}",
                empty_as(worktree.branch.as_str(), "(detached)")
            );
            println!(
                "  session:  {}",
                empty_as(worktree.bound_session_id.as_str(), "(orphaned)")
            );
            println!("  disk:     {}", format_bytes(worktree.disk_bytes));
            println!("  dirty:    {}", yes_no(worktree.is_dirty));
            println!("  unmerged: {}", worktree.unmerged_commits);
            if worktree.locked {
                println!(
                    "  locked:   {}",
                    empty_as(worktree.lock_reason.as_str(), "yes")
                );
            }
            println!();
        }
        println!(
            "total: {} across {} worktree(s); {} orphaned",
            format_bytes(response.total_disk_bytes),
            response.worktrees.len(),
            response.orphaned_count
        );
    } else {
        let rows: Vec<[String; 7]> = response
            .worktrees
            .iter()
            .map(|worktree| {
                [
                    worktree.slug.clone(),
                    empty_as(worktree.branch.as_str(), "(detached)").to_owned(),
                    empty_as(worktree.bound_session_id.as_str(), "(orphaned)").to_owned(),
                    format_bytes(worktree.disk_bytes),
                    yes_no(worktree.is_dirty).to_owned(),
                    worktree.unmerged_commits.to_string(),
                    yes_no(worktree.locked).to_owned(),
                ]
            })
            .collect();
        print_table(
            &[
                "SLUG", "BRANCH", "SESSION", "DISK", "DIRTY", "UNMERGED", "LOCKED",
            ],
            &rows,
        );
        println!(
            "\n{} across {} worktree(s); {} orphaned",
            format_bytes(response.total_disk_bytes),
            response.worktrees.len(),
            response.orphaned_count
        );
    }
    Ok(())
}

async fn handle_worktree_prune(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: PruneArgs,
) -> anyhow::Result<()> {
    let response = client
        .prune_worktrees(PruneWorktreesRequest {
            project_id: args.project,
            dry_run: args.dry_run || !args.apply,
            include_dirty: args.include_dirty,
            ..Default::default()
        })
        .await?;
    if options.json {
        print_json(&response)?;
        return Ok(());
    }
    let verb = if args.apply {
        "removed"
    } else {
        "would remove"
    };
    println!(
        "{verb} {} worktree(s), reclaiming {}",
        response.removed_paths.len(),
        format_bytes(response.reclaimed_bytes)
    );
    for path in &response.removed_paths {
        println!("  {path}");
    }
    Ok(())
}

async fn handle_worktree_lock(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: LockArgs,
) -> anyhow::Result<()> {
    let worktree = client
        .lock_worktree(LockWorktreeRequest {
            project_id: args.project,
            slug: args.slug.clone(),
            reason: args.reason.unwrap_or_default(),
            ..Default::default()
        })
        .await?;
    if options.json {
        print_json(&worktree)?;
    } else {
        println!("locked {} ({})", args.slug, worktree.path);
    }
    Ok(())
}

async fn handle_worktree_unlock(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: UnlockArgs,
) -> anyhow::Result<()> {
    let worktree = client
        .unlock_worktree(UnlockWorktreeRequest {
            project_id: args.project,
            slug: args.slug.clone(),
            ..Default::default()
        })
        .await?;
    if options.json {
        print_json(&worktree)?;
    } else {
        println!("unlocked {} ({})", args.slug, worktree.path);
    }
    Ok(())
}

fn print_json<T: Serialize>(value: &T) -> anyhow::Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(value).context("serializing JSON output")?
    );
    Ok(())
}

fn print_table<const N: usize>(header: &[&str; N], rows: &[[String; N]]) {
    let mut widths: [usize; N] = std::array::from_fn(|index| header[index].len());
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.len());
        }
    }
    print_row(header, &widths);
    for row in rows {
        print_row(row, &widths);
    }
}

fn print_row<const N: usize>(cells: &[impl AsRef<str>; N], widths: &[usize; N]) {
    let mut line = String::new();
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            line.push_str("  ");
        }
        if index + 1 == N {
            line.push_str(cell.as_ref());
        } else {
            let _ = write!(line, "{:<width$}", cell.as_ref(), width = widths[index]);
        }
    }
    println!("{line}");
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn empty_as<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
}

/// Builds the request used by the MCP `soramux_delegate_task` tool.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the field set of proto DelegateTaskRequest"
)]
pub fn delegate_request(
    parent_session_id: String,
    prompt: String,
    provider: Option<soramux_sdk::v1::AgentProvider>,
    provider_id: Option<String>,
    profile_id: Option<String>,
    runtime: Option<soramux_sdk::v1::RuntimeKind>,
    project_id: Option<String>,
    target_cluster_id: Option<String>,
    create_worktree: bool,
) -> DelegateTaskRequest {
    DelegateTaskRequest {
        parent_session_id,
        target_cluster_id: target_cluster_id.unwrap_or_default(),
        provider: provider.unwrap_or_default().into(),
        provider_id: provider_id.unwrap_or_default(),
        profile_id: profile_id.unwrap_or_default(),
        runtime_kind: runtime.unwrap_or_default().into(),
        project_id: project_id.unwrap_or_default(),
        prompt,
        create_worktree,
        ..Default::default()
    }
}

/// Builds the request used by `AskHuman` from the CLI or MCP server.
#[must_use]
pub fn ask_human_request(
    session_id: String,
    question: String,
    suggested_options: Vec<String>,
    blocking: bool,
) -> AskHumanRequest {
    AskHumanRequest {
        session_id,
        question,
        suggested_options,
        blocking,
        ..Default::default()
    }
}

/// Builds the request used by the MCP `soramux_send_message` tool.
#[must_use]
pub fn send_message_request(
    from_session_id: String,
    to_session_id: String,
    body: String,
    to_cluster_id: Option<String>,
    artifact_paths: Vec<String>,
) -> SendMessageRequest {
    SendMessageRequest {
        from_session_id,
        to_session_id,
        to_cluster_id: to_cluster_id.unwrap_or_default(),
        body,
        artifact_paths,
        ..Default::default()
    }
}

/// Builds the request used by the MCP `soramux_report_task_status` tool.
#[must_use]
pub fn report_status_request(
    session_id: String,
    state: &str,
    summary: String,
    artifact_paths: Vec<String>,
) -> ReportTaskStatusRequest {
    ReportTaskStatusRequest {
        session_id,
        state: state.to_owned(),
        summary,
        artifact_paths,
        ..Default::default()
    }
}

/// Builds the request used by the MCP `soramux_list_messages` tool.
#[must_use]
pub fn list_messages_request(session_id: String, limit: u32) -> ListMessagesRequest {
    ListMessagesRequest {
        session_id,
        limit,
        ..Default::default()
    }
}

/// Builds the request used by the MCP `soramux_worktree_analyze` / `_list` tools.
#[must_use]
pub fn analyze_worktrees_request(project_id: String) -> AnalyzeWorktreesRequest {
    AnalyzeWorktreesRequest {
        project_id,
        ..Default::default()
    }
}

/// Builds the request used by the MCP `soramux_worktree_prune` tool.
#[must_use]
pub fn prune_worktrees_request(
    project_id: String,
    dry_run: bool,
    include_dirty: bool,
) -> PruneWorktreesRequest {
    PruneWorktreesRequest {
        project_id,
        dry_run,
        include_dirty,
        ..Default::default()
    }
}

/// Builds the request used by the MCP `soramux_worktree_lock` tool.
#[must_use]
pub fn lock_worktree_request(
    project_id: String,
    slug: String,
    reason: Option<String>,
) -> LockWorktreeRequest {
    LockWorktreeRequest {
        project_id,
        slug,
        reason: reason.unwrap_or_default(),
        ..Default::default()
    }
}

/// Builds the request used by the MCP `soramux_worktree_unlock` tool.
#[must_use]
pub fn unlock_worktree_request(project_id: String, slug: String) -> UnlockWorktreeRequest {
    UnlockWorktreeRequest {
        project_id,
        slug,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soramux_sdk::v1::{AgentCapability, AgentProvider, EffortOption, ModelOption, RuntimeKind};

    #[test]
    fn delegate_request_maps_optional_fields() {
        let request = delegate_request(
            "parent".into(),
            "prompt".into(),
            Some(AgentProvider::Codex),
            Some("registry:goose".into()),
            Some("profile".into()),
            Some(RuntimeKind::Podman),
            Some("project".into()),
            Some("edge".into()),
            true,
        );
        assert_eq!(request.parent_session_id, "parent");
        assert_eq!(request.target_cluster_id, "edge");
        assert_eq!(request.provider, AgentProvider::Codex);
        assert_eq!(request.provider_id, "registry:goose");
        assert_eq!(request.profile_id, "profile");
        assert_eq!(request.runtime_kind, RuntimeKind::Podman);
        assert_eq!(request.project_id, "project");
        assert!(request.create_worktree);

        let defaults = delegate_request(
            "parent".into(),
            "prompt".into(),
            None,
            None,
            None,
            None,
            None,
            None,
            false,
        );
        assert_eq!(defaults.provider, AgentProvider::Unspecified);
        assert_eq!(defaults.provider_id, "");
        assert_eq!(defaults.runtime_kind, RuntimeKind::Unspecified);
        assert_eq!(defaults.target_cluster_id, "");
    }

    #[test]
    fn message_and_report_requests_are_wired() {
        let ask = ask_human_request("s".into(), "why?".into(), vec!["yes".into()], true);
        assert_eq!(ask.session_id, "s");
        assert_eq!(ask.question, "why?");
        assert_eq!(ask.suggested_options, ["yes"]);
        assert!(ask.blocking);

        let message = send_message_request(
            "from".into(),
            "to".into(),
            "body".into(),
            Some("edge".into()),
            vec!["a".into()],
        );
        assert_eq!(message.from_session_id, "from");
        assert_eq!(message.to_cluster_id, "edge");
        assert_eq!(message.artifact_paths, ["a"]);

        let report = report_status_request("s".into(), "done", "finished".into(), vec![]);
        assert_eq!(report.state, "done");
        assert_eq!(report.summary, "finished");

        let list = list_messages_request("s".into(), 3);
        assert_eq!(list.session_id, "s");
        assert_eq!(list.limit, 3);

        let prune = prune_worktrees_request("p".into(), true, false);
        assert!(prune.dry_run);
        assert!(!prune.include_dirty);

        let analyze = analyze_worktrees_request("p".into());
        assert_eq!(analyze.project_id, "p");

        let lock = lock_worktree_request("p".into(), "slug".into(), Some("why".into()));
        assert_eq!(lock.project_id, "p");
        assert_eq!(lock.slug, "slug");
        assert_eq!(lock.reason, "why");

        let unlock = unlock_worktree_request("p".into(), "slug".into());
        assert_eq!(unlock.project_id, "p");
        assert_eq!(unlock.slug, "slug");
    }

    #[test]
    fn capability_labels_are_stable() {
        assert_eq!(
            provider_label(Some(AgentProvider::ClaudeCode)),
            "claude-code"
        );
        assert_eq!(provider_label(Some(AgentProvider::Opencode)), "opencode");
        assert_eq!(
            provider_label(Some(AgentProvider::Unspecified)),
            "unspecified"
        );
        assert_eq!(source_label(Some(CapabilitySource::AcpLive)), "acp_live");
        assert_eq!(
            source_label(Some(CapabilitySource::LocalCache)),
            "local_cache"
        );
        assert_eq!(
            source_label(Some(CapabilitySource::Unspecified)),
            "unspecified"
        );
        assert_eq!(fetched_label(0), "never");
        assert_eq!(fetched_label(1_767_225_600_000), "2026-01-01T00:00:00Z");
    }

    #[test]
    fn fallback_efforts_use_agent_catalog() {
        let agent = AgentCapability {
            provider: AgentProvider::Codex.into(),
            models: vec![ModelOption {
                id: "gpt-5-codex".to_owned(),
                name: "GPT-5 Codex".to_owned(),
                ..Default::default()
            }],
            efforts: vec![EffortOption {
                id: "high".to_owned(),
                name: "High".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(agent.models[0].supported_efforts.len(), 0);
        assert_eq!(agent.efforts[0].id, "high");
    }
}
