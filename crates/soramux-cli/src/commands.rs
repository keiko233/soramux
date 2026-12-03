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
    AskArgs, AskCommand, CapabilitiesArgs, ClusterCommand, Command, DelegateArgs, GlobalOptions,
    LockArgs, MsgCommand, PairArgs, PruneArgs, ReportArgs, SendArgs, TaskCommand, UnlockArgs,
    WorktreeCommand,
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
        Command::Delegate(args) => handle_delegate(client, options, args).await,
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
        | Command::Mcp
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
    }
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

    let question = args.question.or(args.question_flag).ok_or_else(|| {
        SdkError::InvalidArgument("missing question for `soramux ask`".to_owned())
    })?;
    let session = options.require_session()?.to_owned();
    let request = AskHumanRequest {
        session_id: session,
        question,
        suggested_options: args.options,
        blocking: args.blocking,
        ..Default::default()
    };

    if args.blocking {
        let (ask, resolution) = ask_and_wait(client, request).await?;
        if options.json {
            print_json(&serde_json::json!({
                "ask": ask,
                "resolution": resolution,
            }))?;
        } else {
            println!("{}", resolution_text(&resolution));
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
        _ => "unspecified",
    }
}

async fn handle_send(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: SendArgs,
) -> anyhow::Result<()> {
    let from_session = options.require_session()?.to_owned();
    let to_session = args.recipient().map(str::to_owned).ok_or_else(|| {
        SdkError::InvalidArgument("missing recipient for `soramux msg send`".to_owned())
    })?;
    let body = args.message_body().map(str::to_owned).ok_or_else(|| {
        SdkError::InvalidArgument("missing body for `soramux msg send`".to_owned())
    })?;
    let message = client
        .send_message(SendMessageRequest {
            from_session_id: from_session,
            to_session_id: to_session,
            to_cluster_id: args.to_cluster.unwrap_or_default(),
            body,
            artifact_paths: args.artifacts,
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
    let state = args.task_state().ok_or_else(|| {
        SdkError::InvalidArgument("missing state for `soramux task report`".to_owned())
    })?;
    let summary = args.task_summary().ok_or_else(|| {
        SdkError::InvalidArgument("missing summary for `soramux task report`".to_owned())
    })?;
    let report = client
        .report_task_status(ReportTaskStatusRequest {
            session_id: session,
            state: state.as_str().to_owned(),
            summary: summary.to_owned(),
            artifact_paths: args.artifacts,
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
    let prompt = args.task_prompt().map(str::to_owned).ok_or_else(|| {
        SdkError::InvalidArgument("missing prompt for `soramux delegate`".to_owned())
    })?;
    let target = args.target_cluster.unwrap_or_default();
    if !target.is_empty() {
        soramux_sdk::ClusterId::parse(&target)
            .map_err(|error| SdkError::InvalidArgument(error.to_string()))?;
    }
    let provider_id = args.provider_id.unwrap_or_default();
    if !provider_id.trim().is_empty() {
        soramux_core::agent::ProviderId::parse(provider_id.trim())
            .map_err(|error| SdkError::InvalidArgument(error.to_string()))?;
    }
    let response = client
        .delegate_task(DelegateTaskRequest {
            parent_session_id: parent,
            target_cluster_id: target,
            provider: args
                .provider
                .map_or_else(Default::default, |p| p.to_proto().into()),
            provider_id,
            profile_id: args.profile.unwrap_or_default(),
            runtime_kind: args
                .runtime
                .map_or_else(Default::default, |r| r.to_proto().into()),
            project_id: args.project.unwrap_or_default(),
            prompt,
            create_worktree: args.worktree,
            ..Default::default()
        })
        .await?;
    if options.json {
        print_json(&response)?;
    } else {
        println!("{}", response.child_session_id);
    }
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
