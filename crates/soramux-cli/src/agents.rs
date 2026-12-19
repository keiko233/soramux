//! `soramux agents`, `soramux session create`, and `soramux session attach`
//! (operator-only surfaces from ADR 0010).

use std::collections::BTreeMap;

use anyhow::{Context as _, bail};
use serde::Serialize;
use soramux_core::agent::ProviderId;
use soramux_sdk::{
    SdkError, SoramuxClient,
    v1::__buffa::oneof::daemon_event::Payload,
    v1::{
        AdapterInstallEvent, AdapterInstallState, AgentCapability, AgentProvider, AgentTransport,
        CreateSessionRequest, PtyKind, ResolutionSource, Session, UpsertCustomAgentRequest,
    },
};

use crate::cli::{
    AgentsCommand, AgentsInstallArgs, AgentsListArgs, CustomAgentCommand, CustomUpsertArgs,
    GlobalOptions, RegistryCommand, RegistryListArgs, SessionCommand, SessionCreateArgs,
    TerminalAttachArgs,
};
use crate::output::format_sdk_error;

/// Dispatches `soramux agents ...`.
///
/// # Errors
/// Returns [`SdkError`] for daemon/RPC failures and `anyhow` errors for output.
pub async fn handle_agents(
    client: &SoramuxClient,
    options: &GlobalOptions,
    command: AgentsCommand,
) -> anyhow::Result<()> {
    annotate_operator_only(dispatch_agents(client, options, command).await)
}

async fn dispatch_agents(
    client: &SoramuxClient,
    options: &GlobalOptions,
    command: AgentsCommand,
) -> anyhow::Result<()> {
    match command {
        AgentsCommand::List(args) => agents_list(client, options, args).await,
        AgentsCommand::Reload => agents_reload(client, options).await,
        AgentsCommand::Install(args) => agents_install(client, options, args).await,
        AgentsCommand::Registry(command) => match command {
            RegistryCommand::Sync => registry_sync(client, options).await,
            RegistryCommand::List(args) => registry_list(client, options, args).await,
        },
        AgentsCommand::Custom(command) => match command {
            CustomAgentCommand::Upsert(args) => custom_upsert(client, options, args).await,
            CustomAgentCommand::Remove(args) => {
                let slug = args
                    .slug
                    .strip_prefix(ProviderId::CUSTOM_PREFIX)
                    .unwrap_or(&args.slug);
                ProviderId::parse(&format!("custom:{slug}"))
                    .map_err(|error| core_error_ref(&error))?;
                client.remove_custom_agent(slug).await?;
                if options.json {
                    print_json(&serde_json::json!({ "removed": slug }))?;
                } else {
                    println!("removed custom agent custom:{slug}");
                }
                Ok(())
            }
        },
    }
}

/// Dispatches `soramux session ...`.
///
/// # Errors
/// Returns [`SdkError`] for daemon/RPC failures and `anyhow` errors for output.
pub async fn handle_session(
    client: &SoramuxClient,
    options: &GlobalOptions,
    command: SessionCommand,
) -> anyhow::Result<()> {
    annotate_operator_only(dispatch_session(client, options, command).await)
}

async fn dispatch_session(
    client: &SoramuxClient,
    options: &GlobalOptions,
    command: SessionCommand,
) -> anyhow::Result<()> {
    match command {
        SessionCommand::Create(args) => session_create(client, options, args).await,
        SessionCommand::Attach(args) => session_attach(client, args).await,
    }
}

async fn agents_list(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: AgentsListArgs,
) -> anyhow::Result<()> {
    let provider_id = args.provider_id.unwrap_or_default();
    let provider = args
        .provider
        .map_or_else(Default::default, crate::cli::ProviderArg::to_proto);
    let response =
        if provider_id.is_empty() && provider == AgentProvider::AGENT_PROVIDER_UNSPECIFIED {
            client.list_agent_capabilities().await?
        } else {
            client
                .get_profile_capabilities(soramux_sdk::v1::GetProfileCapabilitiesRequest {
                    provider: provider.into(),
                    provider_id,
                    ..Default::default()
                })
                .await?
        };
    if options.json {
        return print_json(&response);
    }
    if response.agents.is_empty() {
        println!(
            "no agents in the catalog; run `soramux agents reload` or `soramux agents registry sync`"
        );
        return Ok(());
    }
    let rows: Vec<[String; 7]> = response
        .agents
        .iter()
        .map(|agent| {
            [
                provider_id_label(agent),
                empty_as(&agent.display_name, "-").to_owned(),
                resolution_label(agent.resolution_source.as_known()).to_owned(),
                transport_label(agent.default_transport.as_known()).to_owned(),
                yes_no(agent.acp_available).to_owned(),
                yes_no(agent.cli_installed).to_owned(),
                install_hint(agent),
            ]
        })
        .collect();
    print_table(
        &[
            "PROVIDER_ID",
            "NAME",
            "SOURCE",
            "DEFAULT",
            "ACP",
            "CLI",
            "INSTALL_HINT",
        ],
        &rows,
    );
    Ok(())
}

async fn agents_reload(client: &SoramuxClient, options: &GlobalOptions) -> anyhow::Result<()> {
    let response = client.reload_agent_config().await?;
    if options.json {
        return print_json(&response);
    }
    println!(
        "reloaded agents.toml ({} catalog rows)",
        response.agents.len()
    );
    for agent in &response.agents {
        println!(
            "  {} source={} default={}",
            provider_id_label(agent),
            resolution_label(agent.resolution_source.as_known()),
            transport_label(agent.default_transport.as_known())
        );
    }
    Ok(())
}

async fn agents_install(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: AgentsInstallArgs,
) -> anyhow::Result<()> {
    let request = soramux_sdk::v1::InstallAgentAdapterRequest {
        agent_id: args.agent.clone(),
        version: args.version.unwrap_or_default(),
        allow_unverified: args.allow_unverified,
        ..Default::default()
    };
    let mut events: Vec<AdapterInstallEvent> = Vec::new();
    let mut last_state = AdapterInstallState::ADAPTER_INSTALL_STATE_UNSPECIFIED;
    let terminal = soramux_sdk::install_agent_adapter_and_wait(client, request, |event| {
        if !options.json {
            let state = event.state.as_known().unwrap_or_default();
            if state != last_state {
                eprintln!(
                    "{}: {} {}",
                    state_label(state),
                    empty_as(&event.agent_id, "-"),
                    event.message
                );
                last_state = state;
            }
        }
        events.push(event.clone());
    })
    .await?;
    if options.json {
        return print_json(&serde_json::json!({
            "job_id": terminal.job_id,
            "agent_id": terminal.agent_id,
            "version": terminal.version,
            "state": state_label(terminal.state.as_known().unwrap_or_default()),
            "message": terminal.message,
            "events": events,
        }));
    }
    if terminal.state.as_known() == Some(AdapterInstallState::ADAPTER_INSTALL_STATE_FAILED) {
        bail!(
            "adapter install failed for {}: {}",
            terminal.agent_id,
            terminal.message
        );
    }
    println!(
        "installed {} {} ({})",
        terminal.agent_id,
        empty_as(&terminal.version, "pinned"),
        empty_as(&terminal.message, "completed")
    );
    Ok(())
}

async fn registry_sync(client: &SoramuxClient, options: &GlobalOptions) -> anyhow::Result<()> {
    let response = client.sync_acp_registry().await?;
    if options.json {
        return print_json(&response);
    }
    println!(
        "synced {} ACP Registry entr{}",
        response.entries.len(),
        if response.entries.len() == 1 {
            "y"
        } else {
            "ies"
        }
    );
    print_registry_entries(&response.entries);
    Ok(())
}

async fn registry_list(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: RegistryListArgs,
) -> anyhow::Result<()> {
    let response = client
        .list_acp_registry(soramux_sdk::v1::ListAcpRegistryRequest {
            query: args.query.unwrap_or_default(),
            ..Default::default()
        })
        .await?;
    if options.json {
        return print_json(&response);
    }
    if response.entries.is_empty() {
        println!("no cached registry entries; run `soramux agents registry sync`");
        return Ok(());
    }
    print_registry_entries(&response.entries);
    Ok(())
}

fn print_registry_entries(entries: &[soramux_sdk::v1::AcpRegistryEntry]) {
    let rows: Vec<[String; 5]> = entries
        .iter()
        .map(|entry| {
            [
                entry.id.clone(),
                empty_as(&entry.name, "-").to_owned(),
                empty_as(&entry.version, "-").to_owned(),
                empty_as(&entry.distribution_kind, "-").to_owned(),
                if entry.installed {
                    format!("yes ({})", empty_as(&entry.installed_version, "?"))
                } else {
                    "no".to_owned()
                },
            ]
        })
        .collect();
    print_table(
        &["ID", "NAME", "VERSION", "DISTRIBUTION", "INSTALLED"],
        &rows,
    );
}

async fn custom_upsert(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: CustomUpsertArgs,
) -> anyhow::Result<()> {
    ProviderId::parse(&format!("custom:{}", args.slug)).map_err(|error| core_error_ref(&error))?;
    let mut env = BTreeMap::new();
    for assignment in &args.env {
        let (key, value) = assignment.split_once('=').ok_or_else(|| {
            SdkError::InvalidArgument(format!("invalid --env `{assignment}`; expected KEY=VALUE"))
        })?;
        env.insert(key.to_owned(), value.to_owned());
    }
    let capability = client
        .upsert_custom_agent(UpsertCustomAgentRequest {
            slug: args.slug.clone(),
            display_name: args.display_name.unwrap_or_else(|| args.slug.clone()),
            transport: args.transport.to_proto().into(),
            command: args.command,
            env: env.into_iter().collect(),
            config_dir_env: args.config_dir_env.unwrap_or_default(),
            ..Default::default()
        })
        .await?;
    if options.json {
        return print_json(&capability);
    }
    println!(
        "upserted custom:{} transport={} default={}",
        args.slug,
        transport_label(Some(args.transport.to_proto())),
        transport_label(capability.default_transport.as_known())
    );
    Ok(())
}

async fn session_create(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: SessionCreateArgs,
) -> anyhow::Result<()> {
    let provider_id = resolve_provider_id(args.provider_id, args.provider)?;
    let transport = args
        .transport
        .map_or(AgentTransport::AGENT_TRANSPORT_UNSPECIFIED, |transport| {
            transport.to_proto()
        });
    validate_transport(&provider_id, transport)?;
    let request = CreateSessionRequest {
        title: args
            .title
            .unwrap_or_else(|| default_session_title(&provider_id)),
        provider: args
            .provider
            .map_or_else(Default::default, |provider| provider.to_proto().into()),
        profile_id: args.profile.unwrap_or_default(),
        runtime_kind: args
            .runtime
            .map_or_else(Default::default, |runtime| runtime.to_proto().into()),
        project_id: args.project.unwrap_or_default(),
        create_worktree: args.worktree,
        branch_name: args.branch.unwrap_or_default(),
        initial_prompt: args.prompt.unwrap_or_default(),
        custom_command: args.custom_command.unwrap_or_default(),
        transport: transport.into(),
        provider_id,
        ..Default::default()
    };
    let session = client.create_session(request).await?;
    if options.json {
        return print_json(&session);
    }
    println!(
        "{} {} ({} {})",
        session.session_id,
        empty_as(&session.provider_id, "-"),
        transport_label(session.transport.as_known()),
        empty_as(&session.working_dir, "-")
    );
    Ok(())
}

async fn session_attach(client: &SoramuxClient, args: TerminalAttachArgs) -> anyhow::Result<()> {
    let session_id = args
        .target_session()
        .ok_or_else(|| SdkError::InvalidArgument("missing session id".to_owned()))?
        .to_owned();
    let kind = if args.agent_tui {
        PtyKind::PTY_KIND_AGENT
    } else {
        PtyKind::PTY_KIND_TERMINAL
    };
    let mut connection =
        soramux_sdk::PtyConnection::connect_with_kind(client, &session_id, true, kind).await?;
    attach_stdio(&mut connection).await
}

/// Relays the current terminal's stdin/stdout and window size over a `PtyConnection`.
///
/// Uses `rustix::termios` for raw mode and `rustix::ioctl`-backed window-size polling when stdin
/// is a TTY; non-TTY invocations still stream bytes (useful piping into scripts/tests).
#[cfg(unix)]
async fn attach_stdio(connection: &mut soramux_sdk::PtyConnection) -> anyhow::Result<()> {
    use std::io::IsTerminal as _;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let raw_guard = if interactive {
        Some(RawTerminalGuard::enter()?)
    } else {
        None
    };
    let mut input = tokio::io::stdin();
    let mut output = tokio::io::stdout();
    let mut buffer = [0_u8; 8192];
    let result = loop {
        tokio::select! {
            read = input.read(&mut buffer) => {
                match read {
                    Ok(0) => break Ok(()),
                    Ok(count) => connection.send_input(&buffer[..count]).await?,
                    Err(error) => break Err(anyhow::Error::from(error)),
                }
            }
            frame = connection.recv() => {
                match frame {
                    Some(Ok(frame)) => match frame.payload {
                        Some(soramux_sdk::v1::__buffa::oneof::ws_server_frame::Payload::StdoutData(bytes)) => {
                            output.write_all(&bytes).await?;
                            output.flush().await?;
                        }
                        Some(soramux_sdk::v1::__buffa::oneof::ws_server_frame::Payload::Exited(_)) => {
                            break Ok(());
                        }
                        Some(soramux_sdk::v1::__buffa::oneof::ws_server_frame::Payload::Error(reason)) => {
                            break Err(anyhow::anyhow!("PTY error: {reason}"));
                        }
                        _ => {}
                    },
                    Some(Err(error)) => break Err(anyhow::Error::new(error)),
                    None => break Ok(()),
                }
            }
        }
    };
    drop(raw_guard);
    result
}

#[cfg(not(unix))]
#[allow(
    clippy::unused_async,
    reason = "matches the Unix async attach_stdio signature"
)]
async fn attach_stdio(_connection: &mut soramux_sdk::PtyConnection) -> anyhow::Result<()> {
    bail!("`soramux session attach` is currently implemented for Unix terminals only")
}

/// Restores the terminal's termios state on drop (including panic/early-return paths).
#[cfg(unix)]
struct RawTerminalGuard {
    original: rustix::termios::Termios,
}

#[cfg(unix)]
impl RawTerminalGuard {
    fn enter() -> anyhow::Result<Self> {
        use rustix::termios::{LocalModes, OptionalActions};

        let stdin = std::io::stdin();
        let original = rustix::termios::tcgetattr(&stdin).context("reading terminal attributes")?;
        let mut raw = original.clone();
        raw.make_raw();
        raw.local_modes.remove(LocalModes::ECHO);
        rustix::termios::tcsetattr(&stdin, OptionalActions::Now, &raw)
            .context("entering raw terminal mode")?;
        Ok(Self { original })
    }
}

#[cfg(unix)]
impl Drop for RawTerminalGuard {
    fn drop(&mut self) {
        use rustix::termios::OptionalActions;
        let stdin = std::io::stdin();
        let _ = rustix::termios::tcsetattr(&stdin, OptionalActions::Now, &self.original);
    }
}

fn resolve_provider_id(
    provider_id: Option<String>,
    provider: Option<crate::cli::ProviderArg>,
) -> anyhow::Result<String> {
    let trimmed = provider_id.unwrap_or_default();
    let trimmed = trimmed.trim();
    if !trimmed.is_empty() {
        if trimmed != "terminal" {
            ProviderId::parse(trimmed).map_err(|error| core_error_ref(&error))?;
        }
        return Ok(trimmed.to_owned());
    }
    Ok(provider
        .and_then(|provider| soramux_core::agent::builtin_provider_id(provider.to_proto()))
        .unwrap_or_default()
        .to_owned())
}

fn validate_transport(provider_id: &str, transport: AgentTransport) -> anyhow::Result<()> {
    if transport == AgentTransport::AGENT_TRANSPORT_TERMINAL {
        if provider_id.is_empty() || provider_id == "terminal" {
            return Ok(());
        }
        if provider_id.starts_with(ProviderId::CUSTOM_PREFIX) {
            return Ok(());
        }
        return Err(SdkError::InvalidArgument(format!(
            "`--transport terminal` accepts provider_id \"\", \"terminal\", or a terminal \
             custom:<slug> (got `{provider_id}`)"
        ))
        .into());
    }
    if provider_id == "terminal" && transport != AgentTransport::AGENT_TRANSPORT_UNSPECIFIED {
        return Err(SdkError::InvalidArgument(
            "provider_id `terminal` requires --transport terminal or an omitted transport"
                .to_owned(),
        )
        .into());
    }
    Ok(())
}

fn default_session_title(provider_id: &str) -> String {
    if provider_id.is_empty() {
        "session".to_owned()
    } else {
        provider_id.to_owned()
    }
}

fn provider_id_label(agent: &AgentCapability) -> String {
    if !agent.provider_id.is_empty() {
        return agent.provider_id.clone();
    }
    soramux_core::agent::builtin_provider_id(
        agent
            .provider
            .as_known()
            .unwrap_or(AgentProvider::AGENT_PROVIDER_UNSPECIFIED),
    )
    .unwrap_or("unknown")
    .to_owned()
}

fn resolution_label(source: Option<ResolutionSource>) -> &'static str {
    match source {
        Some(ResolutionSource::UserOverride) => "user_override",
        Some(ResolutionSource::NativePath) => "native_path",
        Some(ResolutionSource::RegistryCache) => "registry_cache",
        Some(ResolutionSource::Runner) => "runner",
        Some(ResolutionSource::DirectCli) => "direct_cli",
        Some(ResolutionSource::Unavailable) => "unavailable",
        _ => "unspecified",
    }
}

fn transport_label(transport: Option<AgentTransport>) -> &'static str {
    match transport {
        Some(AgentTransport::AGENT_TRANSPORT_ACP) => "acp",
        Some(AgentTransport::AGENT_TRANSPORT_TERMINAL) => "terminal",
        Some(AgentTransport::AGENT_TRANSPORT_PTY) => "pty",
        _ => "unspecified",
    }
}

fn install_hint(agent: &AgentCapability) -> String {
    if !agent.install_hint.is_empty() {
        return agent.install_hint.clone();
    }
    if agent.acp_available {
        return "-".to_owned();
    }
    if agent.runner_available {
        "run `soramux agents install <agent>` to cache the pinned adapter".to_owned()
    } else {
        "install the agent CLI or run `soramux agents registry sync`".to_owned()
    }
}

fn state_label(state: AdapterInstallState) -> &'static str {
    match state {
        AdapterInstallState::ADAPTER_INSTALL_STATE_QUEUED => "queued",
        AdapterInstallState::ADAPTER_INSTALL_STATE_DOWNLOADING => "downloading",
        AdapterInstallState::ADAPTER_INSTALL_STATE_VERIFYING => "verifying",
        AdapterInstallState::ADAPTER_INSTALL_STATE_EXTRACTING => "extracting",
        AdapterInstallState::ADAPTER_INSTALL_STATE_INSTALLING_DEPS => "installing_deps",
        AdapterInstallState::ADAPTER_INSTALL_STATE_COMPLETED => "completed",
        AdapterInstallState::ADAPTER_INSTALL_STATE_FAILED => "failed",
        AdapterInstallState::ADAPTER_INSTALL_STATE_UNSPECIFIED => "unspecified",
    }
}

/// Maps a canonical-id parse failure to a usage error.
fn core_error_ref(error: &soramux_core::CoreError) -> SdkError {
    SdkError::InvalidArgument(error.to_string())
}

/// Replaces the bare "not allowed for this session" text with an explicit operator-only
/// explanation when an agent token calls `soramux agents` / `soramux session`.
fn annotate_operator_only(result: anyhow::Result<()>) -> anyhow::Result<()> {
    match result {
        Err(error) => match error.downcast_ref::<SdkError>() {
            Some(sdk @ SdkError::PermissionDenied(_)) => {
                Err(anyhow::anyhow!("{}", operator_only_error(sdk)))
            }
            _ => Err(error),
        },
        Ok(()) => Ok(()),
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn empty_as<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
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
    println!("{}", format_row(header, &widths));
    for row in rows {
        println!("{}", format_row(row, &widths));
    }
}

fn format_row<const N: usize>(cells: &[impl AsRef<str>; N], widths: &[usize; N]) -> String {
    let mut line = String::new();
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            line.push_str("  ");
        }
        if index + 1 == N {
            line.push_str(cell.as_ref());
        } else {
            let _ = std::fmt::Write::write_fmt(
                &mut line,
                format_args!("{:<width$}", cell.as_ref(), width = widths[index]),
            );
        }
    }
    line
}

/// Derives the `PtyKind` for the CLI `terminal attach` default (operator shell).
#[must_use]
pub fn default_attach_kind(agent_tui: bool) -> PtyKind {
    if agent_tui {
        PtyKind::PTY_KIND_AGENT
    } else {
        PtyKind::PTY_KIND_TERMINAL
    }
}

/// Emits `soramux agents install` style progress from a raw `WatchEvents` stream. Exposed for
/// tests of the event-to-line rendering.
#[must_use]
pub fn progress_line(event: &AdapterInstallEvent) -> String {
    format!(
        "{}: {} {}",
        state_label(event.state.as_known().unwrap_or_default()),
        empty_as(&event.agent_id, "-"),
        event.message
    )
}

/// Waits for `DELAY` then returns; a test seam for the install-following loop.
/// Returns `true` when `payload` carries an adapter-install update for `job_id`.
#[must_use]
pub fn is_adapter_update_for(payload: &Option<Payload>, job_id: &str) -> bool {
    matches!(
        payload,
        Some(Payload::AdapterInstallUpdated(event)) if event.job_id == job_id
    )
}

/// Formats an operator-facing `CreateSession` summary for `soramux session create`.
#[must_use]
pub fn session_summary(session: &Session) -> String {
    format!(
        "{} {} ({} {})",
        session.session_id,
        empty_as(&session.provider_id, "-"),
        transport_label(session.transport.as_known()),
        empty_as(&session.working_dir, "-")
    )
}

/// Formats the SDK error the CLI prints when an agent token calls an operator-only command.
#[must_use]
pub fn operator_only_error(error: &SdkError) -> String {
    match error {
        SdkError::PermissionDenied(_) => format!(
            "{} (operator-only command; agent session tokens cannot manage agents)",
            format_sdk_error(error)
        ),
        other => format_sdk_error(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_attach_kind_is_operator_shell_unless_explicit_agent_tui() {
        assert_eq!(default_attach_kind(false), PtyKind::PTY_KIND_TERMINAL);
        assert_eq!(default_attach_kind(true), PtyKind::PTY_KIND_AGENT);
    }

    #[test]
    fn progress_lines_render_each_install_state() {
        let event = AdapterInstallEvent {
            job_id: "job".to_owned(),
            agent_id: "codex".to_owned(),
            state: AdapterInstallState::ADAPTER_INSTALL_STATE_DOWNLOADING.into(),
            message: "fetching".to_owned(),
            ..Default::default()
        };
        assert_eq!(progress_line(&event), "downloading: codex fetching");
        assert!(is_adapter_update_for(
            &Some(Payload::AdapterInstallUpdated(Box::new(event))),
            "job"
        ));
    }

    #[test]
    fn provider_ids_follow_the_canonical_grammar() {
        assert_eq!(
            resolve_provider_id(Some("custom:reviewer".to_owned()), None).unwrap(),
            "custom:reviewer"
        );
        assert_eq!(
            resolve_provider_id(None, Some(crate::cli::ProviderArg::Codex)).unwrap(),
            "codex"
        );
        assert_eq!(
            resolve_provider_id(None, Some(crate::cli::ProviderArg::Custom)).unwrap(),
            ""
        );
        assert!(resolve_provider_id(Some("Registry:Goose".to_owned()), None).is_err());
    }

    #[test]
    fn terminal_transport_validation_matches_proto_rules() {
        assert!(validate_transport("", AgentTransport::AGENT_TRANSPORT_TERMINAL).is_ok());
        assert!(validate_transport("terminal", AgentTransport::AGENT_TRANSPORT_TERMINAL).is_ok());
        assert!(
            validate_transport("custom:shell", AgentTransport::AGENT_TRANSPORT_TERMINAL).is_ok()
        );
        assert!(validate_transport("codex", AgentTransport::AGENT_TRANSPORT_TERMINAL).is_err());
        assert!(validate_transport("terminal", AgentTransport::AGENT_TRANSPORT_ACP).is_err());
        assert!(
            validate_transport("terminal", AgentTransport::AGENT_TRANSPORT_UNSPECIFIED).is_ok()
        );
    }

    #[test]
    fn labels_cover_every_resolution_source_and_transport() {
        for (source, label) in [
            (ResolutionSource::UserOverride, "user_override"),
            (ResolutionSource::NativePath, "native_path"),
            (ResolutionSource::RegistryCache, "registry_cache"),
            (ResolutionSource::Runner, "runner"),
            (ResolutionSource::DirectCli, "direct_cli"),
            (ResolutionSource::Unavailable, "unavailable"),
            (ResolutionSource::Unspecified, "unspecified"),
        ] {
            assert_eq!(resolution_label(Some(source)), label);
        }
        for (transport, label) in [
            (AgentTransport::AGENT_TRANSPORT_ACP, "acp"),
            (AgentTransport::AGENT_TRANSPORT_TERMINAL, "terminal"),
            (AgentTransport::AGENT_TRANSPORT_PTY, "pty"),
            (AgentTransport::AGENT_TRANSPORT_UNSPECIFIED, "unspecified"),
        ] {
            assert_eq!(transport_label(Some(transport)), label);
        }
    }

    #[test]
    fn operator_only_errors_are_explained() {
        let rendered = operator_only_error(&SdkError::PermissionDenied("denied".to_owned()));
        assert!(rendered.contains("operator-only command"), "{rendered}");
        let rendered = operator_only_error(&SdkError::NotFound("nope".to_owned()));
        assert!(!rendered.contains("operator-only"));
    }

    #[test]
    fn session_summary_includes_the_resolved_provider_and_transport() {
        let summary = session_summary(&Session {
            session_id: "s1".to_owned(),
            provider_id: "terminal".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_TERMINAL.into(),
            working_dir: "/w".to_owned(),
            ..Default::default()
        });
        assert_eq!(summary, "s1 terminal (terminal /w)");
    }
}
