//! `SessionSupervisor` (`OneForOne`): validates and prepares new sessions, owns the
//! `session_id → SessionActor` map, and records `SESSION_STATUS_FAILED` when a session actor
//! dies without having reached a terminal status (docs/architecture/actor-supervision.md#failure-isolation).
//!
//! Agents are never restarted automatically.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::future::join_all;
use ractor::{Actor, ActorId, ActorProcessingErr, ActorRef, RpcReplyPort, SupervisionEvent};
use soramux_core::agent::{
    AcpResolution, AcpTransportFlavor, AgentCatalog, AgentCatalogEntry, ProviderId,
    TERMINAL_PROVIDER_ID, builtin_provider_id, is_valid_option_value, pty_model_effort_args,
};
use soramux_core::ids::SessionId;
use soramux_core::orchestration::{DEFAULT_HOST_RUNTIME_MODE, resolve_runtime_mode};
use soramux_core::proto::{
    AccountProfile, AgentProvider, AgentTransport, CreateSessionRequest, Project, ResolutionSource,
    RuntimeKind, RuntimeMode, Session, SessionStatus, ToolIntegrationMode,
};
use soramux_core::runtime::antigravity_isolation_args;
use soramux_core::storage::{AccountStore as _, ProjectStore as _, SessionStore as _};
use soramux_runtime::apple_container::AppleContainerDriver;
use soramux_runtime::host::find_on_path;
use soramux_runtime::pty::{ShellSynthesisOptions, resolve_shell_argv};
use soramux_runtime::resolver::{ResolverEnv, is_container_runtime, resolve_acp_entrypoint};
use soramux_runtime::wsl::WslDriver;

use crate::actors::account::{
    AccountQuotaMsg, ProfileExecutable, apply_profile_launch, ensure_profile_enabled,
};
use crate::actors::operator_terminal::{
    DEFAULT_IDLE_TIMEOUT, OperatorTerminalActor, OperatorTerminalArgs, OperatorTerminalMsg,
    hydrate_and_spawn_pty,
};
use crate::actors::pty_io::PtyIoMsg;
use crate::actors::session::{
    AppleContainerLaunch, ContainerLaunch, LaunchEnv, PlatformLaunch, SessionActor, SessionArgs,
    SessionMsg, SessionPrimer, WslLaunch,
};
use crate::actors::worktree::WorktreeMsg;
use crate::actors::{is_terminal, status_of};
use crate::agent_config::ensure_isolated_npm_cache;
use crate::context::{CALL_TIMEOUT, SharedCtx, call, call_infallible, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Directory (under the data dir) for sessions without a project.
pub const SCRATCH_DIR: &str = "scratch";

/// Messages accepted by [`SessionSupervisor`].
#[derive(Debug)]
pub enum SessionSupervisorMsg {
    /// Validate, persist and start a session; replies once it is usable.
    Create {
        /// The request (boxed: it dwarfs the other variants).
        request: Box<CreateSessionRequest>,
        /// Reply with the started session.
        reply: RpcReplyPort<DaemonResult<Session>>,
    },
    /// Validate the delegation runtime-mode ceiling, persist and start a child session.
    CreateChild {
        /// The request (boxed: it dwarfs the other variants).
        request: Box<CreateSessionRequest>,
        /// Parent session whose runtime mode bounds this child.
        parent_session_id: String,
        /// Preallocated child session id (the task row exists before the child starts).
        child_session_id: String,
        /// Share the parent's working directory instead of deriving one from the request.
        shared_working_dir: Option<String>,
        /// Reply with the started session.
        reply: RpcReplyPort<DaemonResult<Session>>,
    },
    /// Stop a session.
    Stop {
        /// Session id.
        session_id: String,
        /// Kill without a graceful close.
        force_kill: bool,
        /// Remove the worktree when clean.
        cleanup_worktree: bool,
        /// Reply port.
        reply: RpcReplyPort<DaemonResult<()>>,
    },
    /// Resolve a live session actor.
    Lookup {
        /// Session id.
        session_id: String,
        /// Reply port.
        reply: RpcReplyPort<Option<ActorRef<SessionMsg>>>,
    },
    /// Number of live session actors.
    ActiveCount {
        /// Reply port.
        reply: RpcReplyPort<u32>,
    },
    /// Open (or reuse) the on-demand operator terminal PTY for `session_id` (ADR 0010 §5.3.3).
    /// Only for `AGENT_TRANSPORT_ACP` and `AGENT_TRANSPORT_PTY` sessions; never counted in
    /// `ActiveCount`.
    OpenOperatorTerminal {
        /// Session id.
        session_id: String,
        /// Reply with the terminal's `PtyIoActor`.
        reply: RpcReplyPort<DaemonResult<ActorRef<PtyIoMsg>>>,
    },
    /// Tear down any active `OperatorTerminalActor` bound to `session_id` (e.g. on
    /// `SwitchSessionAccount` or session removal).
    CloseOperatorTerminal {
        /// Session id.
        session_id: String,
    },
    /// Shutdown phase: reject new sessions, stop every session, wait for the actors.
    ShutdownAll {
        /// Reply port.
        reply: RpcReplyPort<()>,
    },
}

/// The session supervisor actor.
#[derive(Debug)]
pub struct SessionSupervisor;

/// Actor state.
#[derive(Debug)]
pub struct SupervisorState {
    ctx: SharedCtx,
    sessions: HashMap<String, ActorRef<SessionMsg>>,
    by_actor: HashMap<ActorId, String>,
    /// On-demand operator shells (at most one per session; not counted in `ActiveCount`).
    operator_terminals: HashMap<String, ActorRef<OperatorTerminalMsg>>,
    terminal_by_actor: HashMap<ActorId, String>,
    accepting: bool,
}

/// Resolved provider target derived from `CreateSessionRequest.provider_id` / `provider` /
/// `custom_command` (ADR 0010 §3.1, §5.2).
#[derive(Debug, Clone)]
struct ProviderTarget {
    provider: AgentProvider,
    provider_id: String,
    provider_slug: Option<String>,
    entry: Option<AgentCatalogEntry>,
}

/// Output of [`resolve_launch`] carrying transport, argv, and 6-layer environment inputs.
#[derive(Debug, Clone)]
struct ResolvedLaunch {
    transport: AgentTransport,
    argv: Vec<String>,
    launch_env: LaunchEnv,
    resolution_source: Option<ResolutionSource>,
    acp_flavor: AcpTransportFlavor,
    /// `true` when `argv[0]` is the provider's own CLI binary (TUI or a native `<cli> acp`
    /// entrypoint), so a profile `executable_path` may replace it. `false` for adapter
    /// launchers (`node <adapter>`, `npx`), custom commands, and shells.
    profile_executable: ProfileExecutable,
}

/// Resolves the provider target when `CreateSessionRequest.transport == AGENT_TRANSPORT_TERMINAL`.
/// Accepts `provider_id` `""` (with `UNSPECIFIED`/`CUSTOM` provider), `"terminal"`, or a
/// terminal-transport `custom:<slug>`; rejects all other ids (ADR 0010 §5.1–§5.2).
fn resolve_terminal_provider_target(
    catalog: &AgentCatalog,
    request: &CreateSessionRequest,
    raw_pid: &str,
) -> DaemonResult<ProviderTarget> {
    if raw_pid.is_empty() {
        return match request.provider.as_known() {
            None
            | Some(
                AgentProvider::AGENT_PROVIDER_UNSPECIFIED | AgentProvider::AGENT_PROVIDER_CUSTOM,
            ) => Ok(ProviderTarget {
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                provider_id: TERMINAL_PROVIDER_ID.to_owned(),
                provider_slug: None,
                entry: None,
            }),
            Some(other) => Err(DaemonError::invalid(format!(
                "provider {other:?} is not valid for AGENT_TRANSPORT_TERMINAL; use provider_id \"\", \"terminal\", or a terminal-transport custom:<slug>"
            ))),
        };
    }
    let parsed = ProviderId::parse(raw_pid)?;
    match parsed {
        ProviderId::Terminal => Ok(ProviderTarget {
            provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
            provider_id: TERMINAL_PROVIDER_ID.to_owned(),
            provider_slug: None,
            entry: None,
        }),
        ProviderId::Custom(_) => {
            let canonical = parsed.as_canonical();
            let entry = catalog.get(&canonical).cloned().ok_or_else(|| {
                DaemonError::not_found(format!(
                    "agent `{canonical}` is not registered in the agent catalog"
                ))
            })?;
            if entry.transport != AgentTransport::AGENT_TRANSPORT_TERMINAL {
                return Err(DaemonError::invalid(format!(
                    "agent `{canonical}` is not configured for Terminal transport"
                )));
            }
            Ok(ProviderTarget {
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                provider_id: canonical,
                provider_slug: Some(parsed.provider_slug()),
                entry: Some(entry),
            })
        }
        ProviderId::Builtin(_) | ProviderId::Registry(_) => Err(DaemonError::invalid(format!(
            "provider_id `{raw_pid}` is not valid for AGENT_TRANSPORT_TERMINAL; use \"\", \"terminal\", or a terminal-transport custom:<slug>"
        ))),
    }
}

/// Resolves the canonical provider target, giving `CreateSessionRequest.provider_id` strict
/// precedence over `provider` (ADR 0010 §3.1, §5.1, §5.2).
fn resolve_provider_target(
    catalog: &AgentCatalog,
    request: &CreateSessionRequest,
    requested_transport: AgentTransport,
    custom_command: &str,
) -> DaemonResult<ProviderTarget> {
    let raw_pid = request.provider_id.trim();

    if requested_transport == AgentTransport::AGENT_TRANSPORT_TERMINAL {
        return resolve_terminal_provider_target(catalog, request, raw_pid);
    }

    if !raw_pid.is_empty() {
        let parsed = ProviderId::parse(raw_pid)?;
        if parsed.is_terminal() {
            if requested_transport == AgentTransport::AGENT_TRANSPORT_UNSPECIFIED {
                return Ok(ProviderTarget {
                    provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                    provider_id: TERMINAL_PROVIDER_ID.to_owned(),
                    provider_slug: None,
                    entry: None,
                });
            }
            return Err(DaemonError::invalid(format!(
                "provider_id `terminal` requires AGENT_TRANSPORT_TERMINAL or AGENT_TRANSPORT_UNSPECIFIED, not {requested_transport:?}"
            )));
        }
        let canonical = parsed.as_canonical();
        let entry = catalog.get(&canonical).cloned().ok_or_else(|| {
            DaemonError::not_found(format!(
                "agent `{canonical}` is not registered in the agent catalog"
            ))
        })?;
        if entry.transport == AgentTransport::AGENT_TRANSPORT_TERMINAL
            && requested_transport != AgentTransport::AGENT_TRANSPORT_UNSPECIFIED
        {
            return Err(DaemonError::invalid(format!(
                "custom agent `{canonical}` uses Terminal transport, not {requested_transport:?}"
            )));
        }
        let provider_slug = (!parsed.is_builtin()).then(|| parsed.provider_slug());
        return Ok(ProviderTarget {
            provider: parsed.agent_provider(),
            provider_id: canonical,
            provider_slug,
            entry: Some(entry),
        });
    }

    let provider = match request.provider.as_known() {
        None | Some(AgentProvider::AGENT_PROVIDER_UNSPECIFIED) if !custom_command.is_empty() => {
            AgentProvider::AGENT_PROVIDER_CUSTOM
        }
        None | Some(AgentProvider::AGENT_PROVIDER_UNSPECIFIED) => {
            return Err(DaemonError::invalid(
                "provider (or provider_id / custom_command) is required",
            ));
        }
        Some(AgentProvider::AGENT_PROVIDER_CUSTOM) if custom_command.is_empty() => {
            return Err(DaemonError::invalid(
                "custom provider requires provider_id or custom_command",
            ));
        }
        Some(p) => p,
    };
    let canonical = builtin_provider_id(provider).unwrap_or_default().to_owned();
    let entry = (!canonical.is_empty())
        .then(|| catalog.get(&canonical).cloned())
        .flatten();
    Ok(ProviderTarget {
        provider,
        provider_id: canonical,
        provider_slug: None,
        entry,
    })
}

fn is_terminal_target(target: &ProviderTarget, requested: AgentTransport) -> bool {
    requested == AgentTransport::AGENT_TRANSPORT_TERMINAL
        || target.provider_id == TERMINAL_PROVIDER_ID
        || target
            .entry
            .as_ref()
            .is_some_and(|e| e.transport == AgentTransport::AGENT_TRANSPORT_TERMINAL)
}

#[expect(
    clippy::too_many_arguments,
    reason = "pure helper taking explicit shell_env/is_windows inputs for deterministic unit testing"
)]
fn resolve_terminal_launch(
    catalog: &AgentCatalog,
    target: &ProviderTarget,
    custom_command: &str,
    effective_provider: AgentProvider,
    profile_bound: bool,
    runtime: RuntimeKind,
    shell_env: Option<&str>,
    is_windows: bool,
) -> ResolvedLaunch {
    let in_container = is_container_runtime(runtime);
    let host_node_bin_dir = (!in_container)
        .then(|| catalog.acp.node_bin_dir.clone())
        .flatten();
    let explicit_argv: Option<Vec<String>> = if custom_command.trim().is_empty() {
        target
            .entry
            .as_ref()
            .and_then(|e| e.override_command.clone())
            .filter(|cmd| cmd.first().is_some_and(|p| !p.is_empty()))
    } else {
        Some(
            custom_command
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
        )
    };
    let argv = resolve_shell_argv(
        explicit_argv.as_deref(),
        ShellSynthesisOptions {
            shell_env: (!in_container).then_some(shell_env).flatten(),
            is_windows: !in_container && is_windows,
            profile_bound,
            source_rc_files: catalog.acp.source_rc_files,
        },
    );
    // Apply custom-agent per-slug XDG isolation only when the effective provider is CUSTOM; when
    // bound to a built-in profile (e.g. codex/claude_code), leave provider_slug empty so
    // build_sanitized_env applies that provider's isolation (CODEX_HOME / CLAUDE_CONFIG_DIR).
    let (provider_slug, config_dir_env) =
        if effective_provider == AgentProvider::AGENT_PROVIDER_CUSTOM {
            (
                target.provider_slug.clone(),
                target.entry.as_ref().and_then(|e| e.config_dir_env.clone()),
            )
        } else {
            (None, None)
        };
    ResolvedLaunch {
        transport: AgentTransport::AGENT_TRANSPORT_TERMINAL,
        argv,
        launch_env: LaunchEnv {
            runner_env: BTreeMap::new(),
            override_env: target
                .entry
                .as_ref()
                .map_or_default(|e| e.override_env.clone()),
            node_bin_dir: host_node_bin_dir,
            soramux_bin_dir: None,
            provider_slug,
            config_dir_env,
        },
        resolution_source: None,
        acp_flavor: AcpTransportFlavor::NativeAcp,
        profile_executable: ProfileExecutable::Ignored,
    }
}

fn find_tui_binary(
    entry: &AgentCatalogEntry,
    node_bin_dir: Option<&Path>,
    resolver_env: &ResolverEnv,
) -> bool {
    let Some(program) = entry
        .tui_command
        .as_deref()
        .and_then(|cmd| cmd.first())
        .filter(|p| !p.is_empty())
    else {
        return false;
    };
    let search_path = match node_bin_dir.filter(|d| !d.as_os_str().is_empty()) {
        Some(dir) => {
            let mut dirs = vec![dir.to_path_buf()];
            dirs.extend(std::env::split_paths(&resolver_env.path));
            std::env::join_paths(dirs).unwrap_or_else(|_| resolver_env.path.clone())
        }
        None => resolver_env.path.clone(),
    };
    find_on_path(program, &search_path, resolver_env.pathext.as_deref()).is_some()
}

/// Resolves `(transport, argv, launch_env)` for a new session using the four-tier runtime resolver
/// on `catalog` (ADR 0010 §3.2, §3.3.5, §5.1, §5.2).
#[expect(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    reason = "implements the full transport matrix (UNSPECIFIED, ACP, PTY, TERMINAL) with remediation hints"
)]
fn resolve_launch(
    catalog: &AgentCatalog,
    target: &ProviderTarget,
    requested: AgentTransport,
    custom_command: &str,
    profile_dir: Option<&str>,
    effective_provider: AgentProvider,
    runtime: RuntimeKind,
    resolver_env: &ResolverEnv,
    shell_env: Option<&str>,
) -> DaemonResult<ResolvedLaunch> {
    if is_terminal_target(target, requested) {
        return Ok(resolve_terminal_launch(
            catalog,
            target,
            custom_command,
            effective_provider,
            profile_dir.is_some(),
            runtime,
            shell_env,
            resolver_env.is_windows,
        ));
    }

    let in_container = is_container_runtime(runtime);
    let host_node_bin_dir = (!in_container)
        .then(|| catalog.acp.node_bin_dir.clone())
        .flatten();

    // Legacy ad-hoc `custom_command` (when `provider_id` did not select a catalog entry or the
    // caller explicitly passed a raw command override without `provider_id`).
    // Milestone 2 (ADR 0010 §5.2): UNSPECIFIED without an ACP custom entry fails closed.
    if !custom_command.trim().is_empty() && target.provider_slug.is_none() {
        let argv = custom_command
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let transport = match requested {
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED => {
                return Err(DaemonError::precondition(
                    "specify AGENT_TRANSPORT_ACP or AGENT_TRANSPORT_TERMINAL for custom commands",
                ));
            }
            other => other,
        };
        return Ok(ResolvedLaunch {
            transport,
            argv,
            launch_env: LaunchEnv {
                node_bin_dir: host_node_bin_dir,
                ..LaunchEnv::default()
            },
            resolution_source: None,
            acp_flavor: AcpTransportFlavor::NativeAcp,
            profile_executable: ProfileExecutable::Ignored,
        });
    }

    let entry = target.entry.as_ref().ok_or_else(|| {
        DaemonError::invalid(
            "provider has no catalog launch spec; set provider_id or custom_command",
        )
    })?;

    let resolution = resolve_acp_entrypoint(entry, &catalog.acp, runtime, resolver_env);
    let pty_ok = entry.tui_command.as_ref().is_some_and(|c| !c.is_empty())
        && (in_container
            || find_tui_binary(entry, catalog.acp.node_bin_dir.as_deref(), resolver_env));

    let pty_launch = |argv: Vec<String>| ResolvedLaunch {
        transport: AgentTransport::AGENT_TRANSPORT_PTY,
        argv,
        launch_env: LaunchEnv {
            runner_env: BTreeMap::new(),
            override_env: entry.override_env.clone(),
            node_bin_dir: host_node_bin_dir.clone(),
            soramux_bin_dir: None,
            provider_slug: target.provider_slug.clone(),
            config_dir_env: entry.config_dir_env.clone(),
        },
        resolution_source: None,
        acp_flavor: AcpTransportFlavor::NativeAcp,
        profile_executable: ProfileExecutable::Replaces,
    };

    let mut resolved = match (requested, resolution) {
        (
            AgentTransport::AGENT_TRANSPORT_ACP | AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            AcpResolution::Resolved(ep),
        ) => {
            let source = ep.source;
            let launch_env = LaunchEnv {
                runner_env: ep.env,
                override_env: ep.override_env,
                node_bin_dir: if in_container { None } else { ep.node_bin_dir },
                soramux_bin_dir: None,
                provider_slug: target.provider_slug.clone(),
                config_dir_env: ep.config_dir_env,
            };
            ResolvedLaunch {
                transport: AgentTransport::AGENT_TRANSPORT_ACP,
                argv: ep.argv,
                launch_env,
                resolution_source: Some(source),
                acp_flavor: ep.flavor,
                // Native `<cli> acp` and direct CLI bridges (`codex` / `claude`) run the
                // provider's own binary; adapter launchers (`node codex-acp`, `npx …`) keep theirs.
                profile_executable: if matches!(
                    source,
                    ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH
                        | ResolutionSource::RESOLUTION_SOURCE_DIRECT_CLI
                ) {
                    ProfileExecutable::Replaces
                } else {
                    ProfileExecutable::Ignored
                },
            }
        }
        (
            AgentTransport::AGENT_TRANSPORT_ACP,
            AcpResolution::Unavailable {
                install_hint,
                runner_available,
            },
        ) => {
            return Err(DaemonError::precondition(format!(
                "{}: ACP entrypoint unavailable (runner_available={runner_available}); {install_hint}",
                entry.display_name
            )));
        }
        (AgentTransport::AGENT_TRANSPORT_PTY, _) if pty_ok => {
            let argv = entry.tui_command.clone().unwrap_or_default();
            pty_launch(argv)
        }
        (AgentTransport::AGENT_TRANSPORT_PTY, _) => {
            return Err(DaemonError::precondition(format!(
                "{}: TUI `{}` is not installed",
                entry.display_name,
                entry
                    .tui_command
                    .as_deref()
                    .map_or_else(String::new, |c| c.join(" "))
            )));
        }
        (
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            AcpResolution::Unavailable {
                install_hint,
                runner_available,
            },
        ) => {
            if catalog.acp.allow_pty_fallback && pty_ok {
                let argv = entry.tui_command.clone().unwrap_or_default();
                pty_launch(argv)
            } else {
                return Err(DaemonError::precondition(format!(
                    "{}: ACP entrypoint unavailable (runner_available={runner_available}); {install_hint}",
                    entry.display_name
                )));
            }
        }
        (AgentTransport::AGENT_TRANSPORT_TERMINAL, _) => {
            unreachable!("terminal targets are handled above")
        }
    };

    if target.provider == AgentProvider::AGENT_PROVIDER_ANTIGRAVITY
        && let Some(dir) = profile_dir
    {
        resolved
            .argv
            .extend(antigravity_isolation_args(Path::new(dir)));
    }
    Ok(resolved)
}

async fn resolve_profile(
    ctx: &SharedCtx,
    provider: AgentProvider,
    profile_id: &str,
) -> DaemonResult<AccountProfile> {
    if profile_id.is_empty() {
        let accounts = ctx.accounts()?;
        return call(
            &accounts,
            |r| AccountQuotaMsg::DefaultProfile { provider, reply: r },
            Some(CALL_TIMEOUT),
        )
        .await;
    }
    let profile = ctx
        .sqlite
        .get_profile(profile_id)
        .await?
        .ok_or_else(|| DaemonError::not_found(format!("profile `{profile_id}` not found")))?;
    if profile.provider != provider && profile.provider != AgentProvider::AGENT_PROVIDER_CUSTOM {
        return Err(DaemonError::invalid(format!(
            "profile `{profile_id}` belongs to provider {}, not {provider:?}",
            profile.provider
        )));
    }
    Ok(profile)
}

/// Walks the parent chain from `session_id` to the top-level session (`0` at top level).
async fn session_depth(ctx: &SharedCtx, session_id: &str) -> DaemonResult<u32> {
    let mut depth = 0u32;
    let mut current = session_id.to_owned();
    let mut seen = std::collections::HashSet::new();
    while !current.is_empty() {
        if !seen.insert(current.clone()) {
            return Err(DaemonError::precondition(
                "delegation parent chain contains a cycle",
            ));
        }
        let Some(session) = ctx.sqlite.get_session(&current).await? else {
            return Err(DaemonError::not_found(format!(
                "parent session `{current}` not found"
            )));
        };
        current = session.parent_session_id;
        if !current.is_empty() {
            depth = depth.saturating_add(1);
        }
    }
    Ok(depth)
}

/// Validates the request, creates the worktree if asked, and persists the `STARTING` session.
#[expect(
    clippy::too_many_lines,
    reason = "linear validation pipeline; splitting it hides the order of checks"
)]
async fn prepare(
    ctx: &SharedCtx,
    request: CreateSessionRequest,
    reserved_session_id: Option<String>,
    shared_working_dir: Option<String>,
) -> DaemonResult<SessionArgs> {
    let runtime_mode = resolve_runtime_mode(
        request
            .runtime_mode
            .as_known()
            .unwrap_or(RuntimeMode::RUNTIME_MODE_UNSPECIFIED),
        DEFAULT_HOST_RUNTIME_MODE,
    );
    let custom = request.custom_command.trim().to_owned();
    let requested_transport = request
        .transport
        .as_known()
        .unwrap_or(AgentTransport::AGENT_TRANSPORT_UNSPECIFIED);

    let catalog = ctx.catalog();
    let target = resolve_provider_target(&catalog, &request, requested_transport, &custom)?;
    let is_terminal = is_terminal_target(&target, requested_transport);
    if is_terminal
        && (!request.initial_prompt.trim().is_empty()
            || request.inject_orchestrator_prompt
            || !request.initial_attachment_ids.is_empty()
            || !request.initial_resource_paths.is_empty())
    {
        return Err(DaemonError::invalid(
            "initial_prompt, inject_orchestrator_prompt, and initial attachments are not allowed for Terminal sessions",
        ));
    }

    let project: Option<Project> = if request.project_id.is_empty() {
        None
    } else {
        Some(
            ctx.sqlite
                .get_project(&request.project_id)
                .await?
                .ok_or_else(|| {
                    DaemonError::not_found(format!("project `{}` not found", request.project_id))
                })?,
        )
    };
    let runtime = match request.runtime_kind.as_known() {
        None | Some(RuntimeKind::RUNTIME_KIND_UNSPECIFIED) => project
            .as_ref()
            .and_then(|p| p.default_runtime.as_known())
            .filter(|k| *k != RuntimeKind::RUNTIME_KIND_UNSPECIFIED)
            .unwrap_or(RuntimeKind::RUNTIME_KIND_HOST),
        Some(kind) => kind,
    };
    let launch = match runtime {
        RuntimeKind::RUNTIME_KIND_HOST => None,
        RuntimeKind::RUNTIME_KIND_PODMAN | RuntimeKind::RUNTIME_KIND_DOCKER => {
            Some(PlatformLaunch::Oci(Box::new(
                resolve_container(ctx, runtime, &request.container_image)
                    .await?
                    .into(),
            )))
        }
        RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER => Some(PlatformLaunch::AppleContainer(
            Box::new(resolve_apple_container(ctx, &request.container_image).await?),
        )),
        RuntimeKind::RUNTIME_KIND_WSL => Some(PlatformLaunch::Wsl(resolve_wsl(runtime).await?)),
        other => {
            return Err(DaemonError::precondition(format!(
                "runtime {other:?} is not available (supported: HOST, PODMAN, DOCKER, APPLE_CONTAINER, WSL)"
            )));
        }
    };
    if request.create_worktree && project.is_none() {
        return Err(DaemonError::invalid("create_worktree requires project_id"));
    }
    if !request.parent_session_id.is_empty()
        && ctx
            .sqlite
            .get_session(&request.parent_session_id)
            .await?
            .is_none()
    {
        return Err(DaemonError::not_found(format!(
            "parent session `{}` not found",
            request.parent_session_id
        )));
    }

    let model_id = request.model_id.trim().to_owned();
    let reasoning_effort = request.reasoning_effort.trim().to_owned();
    if !is_valid_option_value(&model_id) {
        return Err(DaemonError::invalid(
            "model_id must not start with '-' or contain control characters",
        ));
    }
    if !is_valid_option_value(&reasoning_effort) {
        return Err(DaemonError::invalid(
            "reasoning_effort must not start with '-' or contain control characters",
        ));
    }

    let (profile, provider) = if is_terminal {
        if request.profile_id.trim().is_empty() {
            (None, AgentProvider::AGENT_PROVIDER_CUSTOM)
        } else {
            let prof = ctx
                .sqlite
                .get_profile(&request.profile_id)
                .await?
                .ok_or_else(|| {
                    DaemonError::not_found(format!("profile `{}` not found", request.profile_id))
                })?;
            let prof_provider = prof
                .provider
                .as_known()
                .unwrap_or(AgentProvider::AGENT_PROVIDER_CUSTOM);
            (Some(prof), prof_provider)
        }
    } else {
        let prof = resolve_profile(ctx, target.provider, &request.profile_id).await?;
        (Some(prof), target.provider)
    };
    if let Some(profile) = &profile {
        ensure_profile_enabled(profile)?;
    }
    let launch_profile_dir = profile.as_ref().map(|p| {
        if launch.is_some() {
            soramux_runtime::oci::container_config_dir(provider).to_owned()
        } else {
            p.isolated_config_dir.clone()
        }
    });
    let resolver_env = ResolverEnv::from_system(ctx.data_dir.clone())
        .with_verified_tier2(catalog.verified_tier2_binaries.clone());
    let shell_env = if cfg!(windows) {
        std::env::var("COMSPEC").ok()
    } else {
        std::env::var("SHELL").ok()
    };
    let resolved = resolve_launch(
        &catalog,
        &target,
        requested_transport,
        &custom,
        launch_profile_dir.as_deref(),
        provider,
        runtime,
        &resolver_env,
        shell_env.as_deref(),
    )?;
    if resolved.resolution_source == Some(ResolutionSource::RESOLUTION_SOURCE_RUNNER)
        && resolved
            .launch_env
            .runner_env
            .contains_key("npm_config_userconfig")
    {
        let data_dir = ctx.data_dir.clone();
        let npm_registry = catalog.acp.npm_registry.clone();
        tokio::task::spawn_blocking(move || {
            ensure_isolated_npm_cache(&data_dir, npm_registry.as_deref())
        })
        .await
        .map_err(|e| DaemonError::Internal(format!("prepare npm cache dir: {e}")))?
        .map_err(|e| DaemonError::Internal(format!("prepare npm cache dir: {e}")))?;
    }
    let transport = resolved.transport;
    let mut argv = resolved.argv;
    let mut launch_env = resolved.launch_env;

    // For PTY sessions on built-in providers where soramux builds argv, map model/effort to
    // provider CLI flags. Custom commands and unsupported options are ignored with a warning.
    // ACP sessions apply model/effort natively via `session/set_config_option` after handshake.
    let (initial_session_model, initial_session_effort) =
        if transport == AgentTransport::AGENT_TRANSPORT_PTY {
            if custom.is_empty() {
                let mapped = pty_model_effort_args(provider, &model_id, &reasoning_effort);
                argv.extend(mapped.args);
                if !model_id.is_empty() && !mapped.model_applied {
                    tracing::warn!(
                        ?provider,
                        %model_id,
                        "provider PTY launch does not map model_id to CLI flags; ignoring"
                    );
                }
                if !reasoning_effort.is_empty() && !mapped.effort_applied {
                    tracing::warn!(
                        ?provider,
                        %reasoning_effort,
                        "provider PTY launch does not map reasoning_effort to CLI flags; ignoring"
                    );
                }
                (
                    if mapped.model_applied {
                        model_id.clone()
                    } else {
                        String::new()
                    },
                    if mapped.effort_applied {
                        reasoning_effort.clone()
                    } else {
                        String::new()
                    },
                )
            } else {
                if !model_id.is_empty() || !reasoning_effort.is_empty() {
                    tracing::warn!(
                        %model_id,
                        %reasoning_effort,
                        "ignoring model_id/reasoning_effort for custom PTY command"
                    );
                }
                (String::new(), String::new())
            }
        } else {
            (String::new(), String::new())
        };
    let mut base_argv = argv;
    let profile_executable = resolved.profile_executable;
    apply_profile_launch(profile.as_ref(), &mut base_argv, profile_executable)?;
    let argv = base_argv.clone();

    let session_id = reserved_session_id.unwrap_or_else(|| SessionId::new().to_string());
    let title = if request.title.trim().is_empty() {
        if (transport == AgentTransport::AGENT_TRANSPORT_TERMINAL
            || provider == AgentProvider::AGENT_PROVIDER_CUSTOM)
            && !target.provider_id.is_empty()
        {
            format!("{} session", target.provider_id)
        } else {
            format!("{provider:?} session")
                .trim_start_matches("AGENT_PROVIDER_")
                .to_lowercase()
        }
    } else {
        request.title.trim().to_owned()
    };

    let (working_dir, git_branch, worktree_path) = if let Some(shared) = shared_working_dir {
        (shared, String::new(), None)
    } else if request.create_worktree {
        let worktrees = ctx.worktrees()?;
        let record = call(
            &worktrees,
            |r| WorktreeMsg::Create {
                project_id: request.project_id.clone(),
                session_id: session_id.clone(),
                title: title.clone(),
                branch_name: Some(request.branch_name.clone()).filter(|b| !b.is_empty()),
                reply: r,
            },
            Some(CALL_TIMEOUT),
        )
        .await?;
        (record.path.clone(), record.branch, Some(record.path))
    } else if let Some(project) = &project {
        (project.repo_root.clone(), String::new(), None)
    } else {
        let dir: PathBuf = ctx.data_dir.join(SCRATCH_DIR).join(&session_id);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| DaemonError::Internal(format!("create scratch dir: {e}")))?;
        (dir.to_string_lossy().into_owned(), String::new(), None)
    };

    let launch = match launch {
        Some(PlatformLaunch::Oci(oci)) => Some(PlatformLaunch::Oci(Box::new(
            container_launch(ctx, *oci, project.as_ref(), worktree_path.is_some()).await?,
        ))),
        Some(PlatformLaunch::AppleContainer(mut apple)) => {
            apple.common_git_dir = common_git_dir(project.as_ref(), worktree_path.is_some()).await;
            Some(PlatformLaunch::AppleContainer(apple))
        }
        other => other,
    };

    let now = now_ms();

    // ADR 0015 §3.2: resolve the tool-integration plan from the full precedence fact set,
    // materializing managed profile skills under the per-profile lock when needed.
    let requested_mode = request
        .tool_integration_mode
        .as_known()
        .unwrap_or(ToolIntegrationMode::TOOL_INTEGRATION_MODE_UNSPECIFIED);
    let parent_depth = if request.parent_session_id.is_empty() {
        0
    } else {
        session_depth(ctx, &request.parent_session_id)
            .await
            .map_or(1, |depth| depth.saturating_add(1))
    };
    let integration = crate::integration::prepare_session_integration(
        ctx,
        profile.as_ref(),
        &target.provider_id,
        catalog.get(target.provider_id.as_str()),
        requested_mode,
        transport,
        runtime,
        runtime_mode,
        &request.parent_session_id,
        parent_depth,
    )
    .await?;
    let plan = integration.plan.clone();
    // Skills materialization can change coverage; ensure the CLI shim exists for `uses_cli`.
    let soramux_bin_dir = crate::integration::ensure_soramux_bin_dir(ctx, &plan, runtime).await?;
    if matches!(
        transport,
        AgentTransport::AGENT_TRANSPORT_ACP | AgentTransport::AGENT_TRANSPORT_PTY
    ) {
        launch_env.soramux_bin_dir = soramux_bin_dir;
    }
    let prime = plan
        .uses_primer
        .then(|| {
            soramux_core::prompt::render_mode_aware_prompt(
                &soramux_core::prompt::PromptRenderSpec {
                    ctx: soramux_core::prompt::OrchestratorPromptContext {
                        session_id: &session_id,
                        cluster_id: &ctx.cluster.cluster_id,
                        project_name: project.as_ref().map_or("(none)", |p| p.name.as_str()),
                        repo_root: project
                            .as_ref()
                            .map_or(working_dir.as_str(), |p| p.repo_root.as_str()),
                        worktree_path: &working_dir,
                        git_branch: &git_branch,
                        parent_session_id: Some(request.parent_session_id.as_str())
                            .filter(|id| !id.is_empty()),
                        task_prompt: if request.initial_prompt.trim().is_empty() {
                            "(await instructions)"
                        } else {
                            request.initial_prompt.trim()
                        },
                    },
                    mode: plan.effective_mode,
                    mcp_surface: plan.mcp_surface,
                    tier: if request.parent_session_id.is_empty() {
                        soramux_core::prompt::PromptTier::Full
                    } else {
                        soramux_core::prompt::PromptTier::Worker
                    },
                    caller_depth: parent_depth,
                    supports_reactive_wakeup: transport == AgentTransport::AGENT_TRANSPORT_ACP,
                },
            )
        })
        .flatten();
    let session = Session {
        session_id: session_id.clone(),
        cluster_id: ctx.cluster.cluster_id.clone(),
        title,
        provider: provider.into(),
        provider_id: target.provider_id,
        profile_id: profile
            .as_ref()
            .map_or_else(String::new, |p| p.profile_id.clone()),
        runtime_kind: runtime.into(),
        project_id: request.project_id.clone(),
        working_dir,
        git_branch,
        is_worktree: worktree_path.is_some(),
        status: SessionStatus::SESSION_STATUS_STARTING.into(),
        parent_session_id: request.parent_session_id.clone(),
        created_unix_ms: now,
        updated_unix_ms: now,
        transport: transport.into(),
        model_id: initial_session_model,
        reasoning_effort: initial_session_effort,
        runtime_mode: runtime_mode.into(),
        tool_integration_mode: requested_mode.into(),
        effective_tool_integration_mode: plan.effective_mode.into(),
        integration_warnings: plan.warnings.clone(),
        ..Default::default()
    };
    ctx.sqlite.upsert_session(&session, None, None).await?;
    if !session.project_id.is_empty() {
        ctx.sqlite
            .touch_project_last_used(&session.project_id, now)
            .await?;
    }
    if let Some(path) = worktree_path {
        let worktrees = ctx.worktrees()?;
        call(
            &worktrees,
            |r| WorktreeMsg::Bind {
                path,
                session_id: session_id.clone(),
                reply: r,
            },
            Some(CALL_TIMEOUT),
        )
        .await?;
    }
    ctx.publish(session.clone().into());

    Ok(SessionArgs {
        ctx: Arc::clone(ctx),
        session,
        argv,
        base_argv,
        profile_executable,
        acp_flavor: resolved.acp_flavor,
        launch_env,
        profile,
        project,
        initial_prompt: request.initial_prompt,
        inject_orchestrator_prompt: request.inject_orchestrator_prompt,
        mode_id: request.mode_id,
        model_id,
        reasoning_effort,
        initial_attachment_ids: request.initial_attachment_ids,
        initial_resource_paths: request.initial_resource_paths,
        launch,
        integration: plan,
        caller_depth: parent_depth,
        primer: SessionPrimer { prompt: prime },
    })
}

/// Validates an Apple Container request before any session record is created.
async fn resolve_apple_container(
    ctx: &SharedCtx,
    requested_image: &str,
) -> DaemonResult<AppleContainerLaunch> {
    if !cfg!(target_os = "macos") {
        return Err(DaemonError::precondition(
            "Apple Container sessions require macOS 26 or later on Apple Silicon",
        ));
    }
    if AppleContainerDriver::detect().await.is_none() {
        return Err(DaemonError::precondition(
            "the Apple `container` CLI is not installed or not responding (`container --version`)",
        ));
    }
    let image = Some(requested_image.trim().to_owned())
        .filter(|i| !i.is_empty())
        .or_else(|| ctx.oci.default_image.clone())
        .ok_or_else(|| {
            DaemonError::invalid(
                "container_image is required for Apple Container sessions (or set SORAMUX_OCI_IMAGE)",
            )
        })?;
    Ok(AppleContainerLaunch {
        image,
        common_git_dir: None,
    })
}

/// Validates a WSL request before any session record is created.
async fn resolve_wsl(_runtime: RuntimeKind) -> DaemonResult<WslLaunch> {
    if !cfg!(target_os = "windows") {
        return Err(DaemonError::precondition(
            "WSL sessions require Windows 11 with WSL2 enabled",
        ));
    }
    if WslDriver::detect().await.is_none() {
        return Err(DaemonError::precondition(
            "WSL2 is not available (`wsl.exe --status` failed)",
        ));
    }
    Ok(WslLaunch {
        config: soramux_runtime::wsl::WslConfig::default(),
    })
}

/// Validates a Podman/Docker request: Unix host, reachable engine, image present locally.
async fn resolve_container(
    ctx: &SharedCtx,
    runtime: RuntimeKind,
    requested_image: &str,
) -> DaemonResult<(soramux_runtime::oci::OciEngine, String)> {
    if !cfg!(unix) {
        return Err(DaemonError::precondition(
            "container sessions need a Unix host (the agent proxy is a Unix socket)",
        ));
    }
    let image = Some(requested_image.trim().to_owned())
        .filter(|i| !i.is_empty())
        .or_else(|| ctx.oci.default_image.clone())
        .ok_or_else(|| {
            DaemonError::invalid(
                "container_image is required for container sessions (or set SORAMUX_OCI_IMAGE)",
            )
        })?;
    let engine = ctx.oci_engine(runtime).await?;
    if !engine.has_image(&image).await? {
        return Err(DaemonError::precondition(format!(
            "image `{image}` is not present on the {} engine; pull it first",
            engine.kind().as_str()
        )));
    }
    Ok((engine, image))
}

/// Mount inputs for a container session: common git dir (worktree sessions) and caches.
async fn container_launch(
    ctx: &SharedCtx,
    oci: ContainerLaunch,
    project: Option<&Project>,
    is_worktree: bool,
) -> DaemonResult<ContainerLaunch> {
    let mut launch = oci;
    launch.common_git_dir = common_git_dir(project, is_worktree).await;
    let mut caches = soramux_runtime::oci::OciCacheMounts::default();
    if project.is_some_and(|p| p.share_rust_build_cache)
        && let Some(dir) = &ctx.oci.sccache_dir
    {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| DaemonError::Internal(format!("create sccache dir: {e}")))?;
        caches.sccache_dir = Some(dir.clone());
    }
    if let Some(dir) = &ctx.oci.pnpm_store_dir
        && tokio::fs::metadata(dir).await.is_ok_and(|m| m.is_dir())
    {
        caches.pnpm_store_dir = Some(dir.clone());
    }
    launch.caches = caches;
    Ok(launch)
}

/// `<repo_root>/.git` when the session runs in a linked worktree.
async fn common_git_dir(project: Option<&Project>, is_worktree: bool) -> Option<PathBuf> {
    let project = project.filter(|_| is_worktree)?;
    let git = PathBuf::from(&project.repo_root).join(".git");
    tokio::fs::metadata(&git)
        .await
        .is_ok_and(|m| m.is_dir())
        .then_some(git)
}

/// Marks a session that has no live actor as terminal (persist + publish).
async fn mark_terminal(ctx: &SharedCtx, mut session: Session, status: SessionStatus, reason: &str) {
    let now = now_ms();
    session.status = status.into();
    session.container_id.clear();
    session.updated_unix_ms = now;
    if let Err(error) = ctx
        .sqlite
        .upsert_session(&session, Some(reason), Some(now))
        .await
    {
        tracing::error!(session_id = %session.session_id, %error, "failed to persist terminal session status");
    }
    ctx.publish(session.into());
}

impl SupervisorState {
    async fn create_child(
        &mut self,
        myself: &ActorRef<SessionSupervisorMsg>,
        request: CreateSessionRequest,
        parent_session_id: String,
        child_session_id: String,
        shared_working_dir: Option<String>,
        port: RpcReplyPort<DaemonResult<Session>>,
    ) {
        let parent = match self.ctx.sqlite.get_session(&parent_session_id).await {
            Ok(Some(parent)) => parent,
            Ok(None) => {
                reply(
                    port,
                    Err(DaemonError::not_found(format!(
                        "parent session `{parent_session_id}` not found"
                    ))),
                );
                return;
            }
            Err(error) => {
                reply(port, Err(error.into()));
                return;
            }
        };
        let parent_mode = resolve_runtime_mode(
            parent
                .runtime_mode
                .as_known()
                .unwrap_or(RuntimeMode::RUNTIME_MODE_UNSPECIFIED),
            DEFAULT_HOST_RUNTIME_MODE,
        );
        let requested = request
            .runtime_mode
            .as_known()
            .unwrap_or(RuntimeMode::RUNTIME_MODE_UNSPECIFIED);
        let Some(resolved) =
            soramux_core::orchestration::resolve_child_runtime_mode(requested, parent_mode)
        else {
            reply(
                port,
                Err(DaemonError::PermissionDenied(format!(
                    "child runtime mode `{}` exceeds the parent session ceiling `{}`",
                    soramux_core::orchestration::runtime_mode_slug(requested),
                    soramux_core::orchestration::runtime_mode_slug(parent_mode)
                ))),
            );
            return;
        };
        let mut request = request;
        request.runtime_mode = resolved.into();
        self.create_with(
            myself,
            request,
            Some(child_session_id),
            shared_working_dir,
            port,
        )
        .await;
    }

    async fn create(
        &mut self,
        myself: &ActorRef<SessionSupervisorMsg>,
        request: CreateSessionRequest,
        port: RpcReplyPort<DaemonResult<Session>>,
    ) {
        self.create_with(myself, request, None, None, port).await;
    }

    async fn create_with(
        &mut self,
        myself: &ActorRef<SessionSupervisorMsg>,
        request: CreateSessionRequest,
        reserved_session_id: Option<String>,
        shared_working_dir: Option<String>,
        port: RpcReplyPort<DaemonResult<Session>>,
    ) {
        if !self.accepting {
            reply(
                port,
                Err(DaemonError::unavailable("daemon is shutting down")),
            );
            return;
        }
        let args = match prepare(&self.ctx, request, reserved_session_id, shared_working_dir).await
        {
            Ok(args) => args,
            Err(error) => {
                reply(port, Err(error));
                return;
            }
        };
        let session = args.session.clone();
        let spawned = Actor::spawn_linked(None, SessionActor, args, myself.get_cell()).await;
        let actor = match spawned {
            Ok((actor, _join)) => actor,
            Err(error) => {
                mark_terminal(
                    &self.ctx,
                    session,
                    SessionStatus::SESSION_STATUS_FAILED,
                    "session actor failed to spawn",
                )
                .await;
                reply(
                    port,
                    Err(DaemonError::Internal(format!(
                        "spawn SessionActor: {error}"
                    ))),
                );
                return;
            }
        };
        self.by_actor
            .insert(actor.get_id(), session.session_id.clone());
        self.sessions
            .insert(session.session_id.clone(), actor.clone());
        tracing::info!(session_id = %session.session_id, transport = %session.transport, "session created");

        // Agent start-up (spawn + ACP handshake) must not block the supervisor's mailbox.
        let timeout = self.ctx.tunables.agent_start_timeout + Duration::from_secs(15);
        tokio::spawn(async move {
            let started = call(&actor, |r| SessionMsg::Start { reply: r }, Some(timeout)).await;
            reply(port, started);
        });
    }

    async fn stop(
        &mut self,
        session_id: String,
        force_kill: bool,
        cleanup_worktree: bool,
        port: RpcReplyPort<DaemonResult<()>>,
    ) {
        // ADR 0010 §5.3.3: always tear down any OperatorTerminalActor BEFORE stopping the
        // session (which may remove its worktree) AND BEFORE the terminal-status early return.
        self.stop_operator_terminal(&session_id).await;
        if let Some(actor) = self.sessions.get(&session_id).cloned() {
            let timeout = self.ctx.tunables.shutdown_grace + Duration::from_secs(15);
            tokio::spawn(async move {
                let stopped = call(
                    &actor,
                    |r| SessionMsg::Stop {
                        force_kill,
                        cleanup_worktree,
                        reason: None,
                        reply: r,
                    },
                    Some(timeout),
                )
                .await;
                reply(port, stopped);
            });
            return;
        }
        let result = match self.ctx.sqlite.get_session(&session_id).await {
            Ok(None) => Err(DaemonError::not_found(format!(
                "session `{session_id}` not found"
            ))),
            Ok(Some(session)) if is_terminal(&session) => Ok(()),
            Ok(Some(session)) => {
                mark_terminal(
                    &self.ctx,
                    session,
                    SessionStatus::SESSION_STATUS_STOPPED,
                    "stopped without a running agent",
                )
                .await;
                Ok(())
            }
            Err(e) => Err(e.into()),
        };
        reply(port, result);
    }

    async fn hydrate_session_for_terminal(
        &self,
        session_id: &str,
    ) -> DaemonResult<(Session, bool)> {
        if let Some(actor) = self.sessions.get(session_id).cloned()
            && let Ok(session) = call_infallible(
                &actor,
                |r| SessionMsg::Snapshot { reply: r },
                Some(Duration::from_secs(5)),
            )
            .await
        {
            return Ok((session, true));
        }
        self.ctx
            .sqlite
            .get_session(session_id)
            .await?
            .map(|session| (session, false))
            .ok_or_else(|| DaemonError::not_found(format!("session `{session_id}` not found")))
    }

    async fn open_operator_terminal(
        &mut self,
        myself: &ActorRef<SessionSupervisorMsg>,
        session_id: String,
        port: RpcReplyPort<DaemonResult<ActorRef<PtyIoMsg>>>,
    ) {
        if !self.accepting {
            reply(
                port,
                Err(DaemonError::unavailable("daemon is shutting down")),
            );
            return;
        }
        if let Some(existing) = self.operator_terminals.get(&session_id).cloned() {
            if let Ok(Some(io)) = call_infallible(
                &existing,
                |r| OperatorTerminalMsg::PtyChannel { reply: r },
                Some(Duration::from_secs(5)),
            )
            .await
            {
                reply(port, Ok(io));
                return;
            }
            self.operator_terminals.remove(&session_id);
            self.terminal_by_actor.remove(&existing.get_id());
        }

        let (session, is_live) = match self.hydrate_session_for_terminal(&session_id).await {
            Ok(pair) => pair,
            Err(error) => {
                reply(port, Err(error));
                return;
            }
        };
        if session.transport == AgentTransport::AGENT_TRANSPORT_TERMINAL {
            reply(
                port,
                Err(DaemonError::precondition(
                    "standalone terminal sessions use their own PTY channel",
                )),
            );
            return;
        }

        let source_rc_files = self.ctx.catalog().acp.source_rc_files;
        let pty = match hydrate_and_spawn_pty(&self.ctx, &session, is_live, source_rc_files).await {
            Ok(pty) => pty,
            Err(error) => {
                reply(port, Err(error));
                return;
            }
        };

        let spawned = Actor::spawn_linked(
            None,
            OperatorTerminalActor,
            OperatorTerminalArgs {
                ctx: Arc::clone(&self.ctx),
                session_id: session_id.clone(),
                pty,
                idle_timeout: DEFAULT_IDLE_TIMEOUT,
            },
            myself.get_cell(),
        )
        .await;
        let actor = match spawned {
            Ok((actor, _join)) => actor,
            Err(error) => {
                reply(
                    port,
                    Err(DaemonError::Internal(format!(
                        "spawn OperatorTerminalActor: {error}"
                    ))),
                );
                return;
            }
        };
        match call_infallible(
            &actor,
            |r| OperatorTerminalMsg::PtyChannel { reply: r },
            Some(Duration::from_secs(5)),
        )
        .await
        {
            Ok(Some(io)) => {
                self.terminal_by_actor
                    .insert(actor.get_id(), session_id.clone());
                self.operator_terminals.insert(session_id, actor);
                reply(port, Ok(io));
            }
            Ok(None) => {
                actor.stop(None);
                reply(
                    port,
                    Err(DaemonError::unavailable(
                        "operator terminal shell exited immediately",
                    )),
                );
            }
            Err(error) => {
                actor.stop(None);
                reply(port, Err(error));
            }
        }
    }

    async fn stop_operator_terminal(&mut self, session_id: &str) {
        let Some(actor) = self.operator_terminals.remove(session_id) else {
            return;
        };
        self.terminal_by_actor.remove(&actor.get_id());
        let grace = self.ctx.tunables.shutdown_grace;
        let _ = call_infallible(
            &actor,
            |r| OperatorTerminalMsg::Stop { reply: r },
            Some(grace),
        )
        .await;
        let _ = actor.stop_and_wait(None, Some(grace)).await;
    }

    fn on_terminal_exit(&mut self, id: ActorId) -> bool {
        let Some(session_id) = self.terminal_by_actor.remove(&id) else {
            return false;
        };
        if self
            .operator_terminals
            .get(&session_id)
            .is_some_and(|actor| actor.get_id() == id)
        {
            self.operator_terminals.remove(&session_id);
        }
        true
    }

    async fn shutdown_all(&mut self) {
        self.accepting = false;
        let grace = self.ctx.tunables.shutdown_grace;
        let terminals: Vec<_> = self
            .operator_terminals
            .drain()
            .map(|(_, actor)| actor)
            .collect();
        self.terminal_by_actor.clear();
        let terminal_stops = terminals.iter().map(|actor| {
            call_infallible(
                actor,
                |r| OperatorTerminalMsg::Stop { reply: r },
                Some(grace),
            )
        });
        for result in join_all(terminal_stops).await {
            if let Err(error) = result {
                tracing::debug!(%error, "operator terminal did not stop cleanly");
            }
        }
        for actor in terminals {
            if let Err(error) = actor.stop_and_wait(None, Some(grace)).await {
                tracing::debug!(%error, "operator terminal actor did not terminate in time");
            }
        }

        let actors: Vec<_> = self.sessions.values().cloned().collect();
        let stops = actors.iter().map(|actor| {
            call(
                actor,
                |r| SessionMsg::Stop {
                    force_kill: true,
                    cleanup_worktree: false,
                    reason: Some("daemon shutdown".to_owned()),
                    reply: r,
                },
                Some(grace),
            )
        });
        for result in join_all(stops).await {
            if let Err(error) = result {
                tracing::warn!(%error, "session did not stop cleanly");
            }
        }
        for actor in actors {
            if let Err(error) = actor.stop_and_wait(None, Some(grace)).await {
                tracing::warn!(%error, "session actor did not terminate in time");
            }
        }
    }

    async fn on_session_exit(&mut self, id: ActorId, reason: String) {
        let Some(session_id) = self.by_actor.remove(&id) else {
            return;
        };
        self.sessions.remove(&session_id);
        match self.ctx.sqlite.get_session(&session_id).await {
            Ok(Some(session)) if !is_terminal(&session) => {
                let (status, why) = if self.accepting {
                    tracing::error!(%session_id, %reason, "session actor terminated unexpectedly");
                    (
                        SessionStatus::SESSION_STATUS_FAILED,
                        format!("session actor terminated unexpectedly: {reason}"),
                    )
                } else {
                    (
                        SessionStatus::SESSION_STATUS_STOPPED,
                        "daemon shutdown".to_owned(),
                    )
                };
                mark_terminal(&self.ctx, session, status, &why).await;
            }
            Ok(_) => {}
            Err(error) => {
                tracing::error!(%session_id, %error, "cannot read session after actor exit");
            }
        }
    }
}

impl Actor for SessionSupervisor {
    type Msg = SessionSupervisorMsg;
    type State = SupervisorState;
    type Arguments = SharedCtx;

    fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        ctx: SharedCtx,
    ) -> impl Future<Output = Result<Self::State, ActorProcessingErr>> + Send {
        std::future::ready(Ok(SupervisorState {
            ctx,
            sessions: HashMap::new(),
            by_actor: HashMap::new(),
            operator_terminals: HashMap::new(),
            terminal_by_actor: HashMap::new(),
            accepting: true,
        }))
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            SessionSupervisorMsg::Create {
                request,
                reply: port,
            } => {
                state.create(&myself, *request, port).await;
            }
            SessionSupervisorMsg::CreateChild {
                request,
                parent_session_id,
                child_session_id,
                shared_working_dir,
                reply: port,
            } => {
                state
                    .create_child(
                        &myself,
                        *request,
                        parent_session_id,
                        child_session_id,
                        shared_working_dir,
                        port,
                    )
                    .await;
            }
            SessionSupervisorMsg::Stop {
                session_id,
                force_kill,
                cleanup_worktree,
                reply: port,
            } => {
                state
                    .stop(session_id, force_kill, cleanup_worktree, port)
                    .await;
            }
            SessionSupervisorMsg::Lookup {
                session_id,
                reply: port,
            } => {
                reply(port, state.sessions.get(&session_id).cloned());
            }
            SessionSupervisorMsg::ActiveCount { reply: port } => {
                reply(
                    port,
                    u32::try_from(state.sessions.len()).unwrap_or(u32::MAX),
                );
            }
            SessionSupervisorMsg::OpenOperatorTerminal {
                session_id,
                reply: port,
            } => {
                state
                    .open_operator_terminal(&myself, session_id, port)
                    .await;
            }
            SessionSupervisorMsg::CloseOperatorTerminal { session_id } => {
                state.stop_operator_terminal(&session_id).await;
            }
            SessionSupervisorMsg::ShutdownAll { reply: port } => {
                state.shutdown_all().await;
                reply(port, ());
            }
        }
        Ok(())
    }

    async fn handle_supervisor_evt(
        &self,
        _myself: ActorRef<Self::Msg>,
        event: SupervisionEvent,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        // OneForOne: a dead session or operator terminal never affects siblings or this supervisor.
        match event {
            SupervisionEvent::ActorTerminated(cell, _, reason)
                if !state.on_terminal_exit(cell.get_id()) =>
            {
                state
                    .on_session_exit(
                        cell.get_id(),
                        reason.unwrap_or_else(|| "stopped".to_owned()),
                    )
                    .await;
            }
            SupervisionEvent::ActorFailed(cell, error)
                if !state.on_terminal_exit(cell.get_id()) =>
            {
                state
                    .on_session_exit(cell.get_id(), error.to_string())
                    .await;
            }
            _ => {}
        }
        Ok(())
    }
}

/// Startup recovery: sessions left non-terminal by a previous daemon run lost their agents
/// (processes are killed with the daemon), so they are recorded as stopped.
///
/// # Errors
/// Storage failures.
pub async fn recover_stale_sessions(ctx: &SharedCtx) -> DaemonResult<usize> {
    let stale: Vec<Session> = ctx
        .sqlite
        .list_sessions(false, true)
        .await?
        .into_iter()
        .filter(|s| !is_terminal(s))
        .collect();
    let count = stale.len();
    for session in stale {
        tracing::info!(session_id = %session.session_id, status = ?status_of(&session), "recovering stale session");
        let now = now_ms();
        let mut session = session;
        session.status = SessionStatus::SESSION_STATUS_STOPPED.into();
        session.container_id.clear();
        session.updated_unix_ms = now;
        ctx.sqlite
            .upsert_session(&session, Some("daemon restarted"), Some(now))
            .await?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;
    #[cfg(unix)]
    use crate::agent_config::{
        AgentsTomlConfig, build_agent_catalog_for_target, parse_agents_toml,
    };
    #[cfg(unix)]
    use soramux_core::agent::{
        AdapterDistributionKind, InstalledAdapterRecord, PINNED_CLAUDE_ADAPTER_VERSION,
        PINNED_CODEX_ADAPTER_VERSION,
    };

    #[cfg(unix)]
    fn make_fake_bin(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "covers the entire ADR 0010 Milestone 2 transport matrix, provider_id precedence, and 6-layer env assembly"
    )]
    fn milestone2_matrix_provider_id_precedence_and_runner_resolution() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();

        // Install fake node, npx, and cursor-agent (TUI only, unverified ACP).
        make_fake_bin(&bin_dir, "node");
        make_fake_bin(&bin_dir, "npx");
        make_fake_bin(&bin_dir, "cursor-agent");

        let toml_cfg = parse_agents_toml(
            r#"
[acp]
allow_pty_fallback = true
auto_runner_fallback = true
node_bin_dir = "/custom/node/bin"

[providers.claude_code]
env = { CUSTOM_CLAUDE_VAR = "yes" }

[custom_agents.my-acp]
display_name = "My Custom ACP"
transport = "acp"
command = ["/opt/my-acp", "--acp"]
env = { MY_VAR = "val" }
config_dir_env = "MY_ACP_HOME"

[custom_agents.my-term]
display_name = "My Shell"
transport = "terminal"
command = ["/bin/sh"]
"#,
        )
        .unwrap();

        // Also include an installed registry agent.
        let tools_dir = data_dir.join("tools/goose/1.0.0/linux-x86_64");
        std::fs::create_dir_all(&tools_dir).unwrap();
        make_fake_bin(&tools_dir, "goose");
        let installed = vec![InstalledAdapterRecord {
            agent_id: "goose".to_owned(),
            provider_id: "registry:goose".to_owned(),
            display_name: "Goose".to_owned(),
            version: "1.0.0".to_owned(),
            distribution_kind: AdapterDistributionKind::Binary,
            target: "linux-x86_64".to_owned(),
            entry_rel_path: "goose/1.0.0/linux-x86_64/goose".to_owned(),
            args: vec!["acp".to_owned()],
            env: BTreeMap::new(),
            sha256: Some("deadbeef".to_owned()),
            installed_unix_ms: 100,
        }];
        let catalog = build_agent_catalog_for_target(
            1,
            &toml_cfg,
            &[],
            &installed,
            &BTreeMap::new(),
            "linux-x86_64",
        );
        let env = ResolverEnv::with_path(bin_dir.as_os_str(), None, data_dir.clone());

        // 1. provider_id takes precedence over provider enum.
        let req = CreateSessionRequest {
            provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
            provider_id: "claude_code".to_owned(),
            transport: AgentTransport::AGENT_TRANSPORT_UNSPECIFIED.into(),
            ..Default::default()
        };
        let target = resolve_provider_target(
            &catalog,
            &req,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
        )
        .unwrap();
        assert_eq!(target.provider, AgentProvider::AGENT_PROVIDER_CLAUDE_CODE);
        assert_eq!(target.provider_id, "claude_code");
        let launch = resolve_launch(
            &catalog,
            &target,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
            Some("/profiles/p1"),
            target.provider,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(launch.transport, AgentTransport::AGENT_TRANSPORT_ACP);
        assert_eq!(
            launch.resolution_source,
            Some(ResolutionSource::RESOLUTION_SOURCE_RUNNER)
        );
        assert!(
            launch
                .argv
                .iter()
                .any(|a| a.contains(PINNED_CLAUDE_ADAPTER_VERSION))
        );
        assert_eq!(
            launch
                .launch_env
                .override_env
                .get("CUSTOM_CLAUDE_VAR")
                .map(String::as_str),
            Some("yes")
        );
        assert_eq!(
            launch.launch_env.node_bin_dir,
            Some(PathBuf::from("/custom/node/bin"))
        );

        // 2. Codex Tier 4 runner injects NO_BROWSER=1 and pinned version.
        let codex_req = CreateSessionRequest {
            provider_id: "codex".to_owned(),
            ..Default::default()
        };
        let codex_target = resolve_provider_target(
            &catalog,
            &codex_req,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
        )
        .unwrap();
        let codex_launch = resolve_launch(
            &catalog,
            &codex_target,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
            Some("/profiles/p2"),
            codex_target.provider,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(codex_launch.transport, AgentTransport::AGENT_TRANSPORT_ACP);
        assert!(
            codex_launch
                .argv
                .iter()
                .any(|a| a.contains(PINNED_CODEX_ADAPTER_VERSION))
        );
        assert_eq!(
            codex_launch
                .launch_env
                .runner_env
                .get("NO_BROWSER")
                .map(String::as_str),
            Some("1")
        );

        // 3. custom:* resolves to AGENT_PROVIDER_CUSTOM with provider_slug + config_dir_env.
        let custom_req = CreateSessionRequest {
            provider_id: "custom:my-acp".to_owned(),
            ..Default::default()
        };
        let custom_target = resolve_provider_target(
            &catalog,
            &custom_req,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
        )
        .unwrap();
        assert_eq!(custom_target.provider, AgentProvider::AGENT_PROVIDER_CUSTOM);
        assert_eq!(
            custom_target.provider_slug.as_deref(),
            Some("custom-my-acp")
        );
        let custom_launch = resolve_launch(
            &catalog,
            &custom_target,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
            Some("/profiles/custom"),
            custom_target.provider,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(custom_launch.transport, AgentTransport::AGENT_TRANSPORT_ACP);
        assert_eq!(custom_launch.argv, vec!["/opt/my-acp", "--acp"]);
        assert_eq!(
            custom_launch.launch_env.config_dir_env.as_deref(),
            Some("MY_ACP_HOME")
        );
        assert_eq!(
            custom_launch.launch_env.provider_slug.as_deref(),
            Some("custom-my-acp")
        );

        // 4. registry:* resolves from Tier 3 tool cache.
        let reg_req = CreateSessionRequest {
            provider_id: "registry:goose".to_owned(),
            ..Default::default()
        };
        let reg_target = resolve_provider_target(
            &catalog,
            &reg_req,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
        )
        .unwrap();
        assert_eq!(reg_target.provider, AgentProvider::AGENT_PROVIDER_CUSTOM);
        assert_eq!(reg_target.provider_slug.as_deref(), Some("registry-goose"));
        let reg_launch = resolve_launch(
            &catalog,
            &reg_target,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
            Some("/profiles/custom"),
            reg_target.provider,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(reg_launch.transport, AgentTransport::AGENT_TRANSPORT_ACP);
        assert_eq!(
            reg_launch.resolution_source,
            Some(ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE)
        );

        // 5. Cursor with unverified ACP falls back to PTY when allow_pty_fallback = true.
        let cursor_req = CreateSessionRequest {
            provider: AgentProvider::AGENT_PROVIDER_CURSOR.into(),
            ..Default::default()
        };
        let cursor_target = resolve_provider_target(
            &catalog,
            &cursor_req,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
        )
        .unwrap();
        let cursor_launch = resolve_launch(
            &catalog,
            &cursor_target,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
            Some("/profiles/cursor"),
            cursor_target.provider,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(cursor_launch.transport, AgentTransport::AGENT_TRANSPORT_PTY);

        // 6. Explicit ACP on unavailable agent returns FAILED_PRECONDITION with remediation hints.
        let err = resolve_launch(
            &catalog,
            &cursor_target,
            AgentTransport::AGENT_TRANSPORT_ACP,
            "",
            Some("/profiles/cursor"),
            cursor_target.provider,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap_err();
        assert!(matches!(err, DaemonError::FailedPrecondition(_)), "{err}");
        assert!(err.to_string().contains("runner_available="), "{err}");

        // 7. Standalone Terminal transport accepts "", "terminal", and terminal-transport
        // custom:<slug>; rejects built-ins, registry:*, and ACP custom:<slug>.
        let term_empty_target = resolve_provider_target(
            &catalog,
            &CreateSessionRequest::default(),
            AgentTransport::AGENT_TRANSPORT_TERMINAL,
            "",
        )
        .unwrap();
        assert_eq!(term_empty_target.provider_id, "terminal");
        let term_profileless = resolve_launch(
            &catalog,
            &term_empty_target,
            AgentTransport::AGENT_TRANSPORT_TERMINAL,
            "",
            None,
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(
            term_profileless.transport,
            AgentTransport::AGENT_TRANSPORT_TERMINAL
        );
        assert_eq!(term_profileless.argv, vec!["/bin/bash"]);

        let term_profile_bound = resolve_launch(
            &catalog,
            &term_empty_target,
            AgentTransport::AGENT_TRANSPORT_TERMINAL,
            "",
            Some("/profiles/codex"),
            AgentProvider::AGENT_PROVIDER_CODEX,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(
            term_profile_bound.argv,
            vec!["/bin/bash", "--norc", "--noprofile"]
        );
        assert_eq!(term_profile_bound.launch_env.provider_slug, None);

        let term_pid_target = resolve_provider_target(
            &catalog,
            &CreateSessionRequest {
                provider_id: "terminal".to_owned(),
                ..Default::default()
            },
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
        )
        .unwrap();
        assert_eq!(term_pid_target.provider_id, "terminal");
        let term_unspec = resolve_launch(
            &catalog,
            &term_pid_target,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
            None,
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(
            term_unspec.transport,
            AgentTransport::AGENT_TRANSPORT_TERMINAL
        );

        let custom_term_target = resolve_provider_target(
            &catalog,
            &CreateSessionRequest {
                provider_id: "custom:my-term".to_owned(),
                ..Default::default()
            },
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
        )
        .unwrap();
        assert_eq!(custom_term_target.provider_id, "custom:my-term");
        let custom_term_launch = resolve_launch(
            &catalog,
            &custom_term_target,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
            Some("/profiles/custom"),
            AgentProvider::AGENT_PROVIDER_CUSTOM,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(
            custom_term_launch.transport,
            AgentTransport::AGENT_TRANSPORT_TERMINAL
        );
        assert_eq!(custom_term_launch.argv, vec!["/bin/sh"]);
        assert_eq!(
            custom_term_launch.launch_env.provider_slug.as_deref(),
            Some("custom-my-term")
        );

        for bad_pid in ["claude_code", "registry:goose", "custom:my-acp"] {
            assert!(
                matches!(
                    resolve_provider_target(
                        &catalog,
                        &CreateSessionRequest {
                            provider_id: bad_pid.to_owned(),
                            ..Default::default()
                        },
                        AgentTransport::AGENT_TRANSPORT_TERMINAL,
                        "",
                    ),
                    Err(DaemonError::InvalidArgument(_))
                ),
                "expected {bad_pid} to be rejected for AGENT_TRANSPORT_TERMINAL"
            );
        }
        assert!(matches!(
            resolve_provider_target(
                &catalog,
                &CreateSessionRequest {
                    provider: AgentProvider::AGENT_PROVIDER_CODEX.into(),
                    ..Default::default()
                },
                AgentTransport::AGENT_TRANSPORT_TERMINAL,
                "",
            ),
            Err(DaemonError::InvalidArgument(_))
        ));

        // 8. Milestone 2: ad-hoc custom_command + UNSPECIFIED without an ACP custom entry fails
        // with FAILED_PRECONDITION; explicit ACP/PTY/TERMINAL succeed.
        let legacy_req = CreateSessionRequest {
            custom_command: "/bin/sh -i".to_owned(),
            ..Default::default()
        };
        let legacy_target = resolve_provider_target(
            &catalog,
            &legacy_req,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "/bin/sh -i",
        )
        .unwrap();
        assert_eq!(legacy_target.provider_id, "");
        let legacy_err = resolve_launch(
            &catalog,
            &legacy_target,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "/bin/sh -i",
            Some("/profiles/c"),
            legacy_target.provider,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap_err();
        assert!(
            matches!(legacy_err, DaemonError::FailedPrecondition(_)),
            "{legacy_err}"
        );
        assert!(
            legacy_err
                .to_string()
                .contains("specify AGENT_TRANSPORT_ACP or AGENT_TRANSPORT_TERMINAL"),
            "{legacy_err}"
        );
        let legacy_pty = resolve_launch(
            &catalog,
            &legacy_target,
            AgentTransport::AGENT_TRANSPORT_PTY,
            "/bin/sh -i",
            Some("/profiles/c"),
            legacy_target.provider,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(legacy_pty.transport, AgentTransport::AGENT_TRANSPORT_PTY);
        assert_eq!(legacy_pty.argv, vec!["/bin/sh", "-i"]);
        let legacy_acp = resolve_launch(
            &catalog,
            &legacy_target,
            AgentTransport::AGENT_TRANSPORT_ACP,
            "/opt/my-acp --acp",
            Some("/profiles/c"),
            legacy_target.provider,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(legacy_acp.transport, AgentTransport::AGENT_TRANSPORT_ACP);
        assert_eq!(legacy_acp.argv, vec!["/opt/my-acp", "--acp"]);

        // 9. Milestone 2 default (`allow_pty_fallback = false`): Cursor UNSPECIFIED fails with
        // remediation hint, while explicit AGENT_TRANSPORT_PTY still works (deprecated opt-in).
        let default_toml = AgentsTomlConfig::default();
        assert!(!default_toml.acp.allow_pty_fallback);
        let strict_catalog = build_agent_catalog_for_target(
            2,
            &default_toml,
            &[],
            &[],
            &BTreeMap::new(),
            "linux-x86_64",
        );
        let strict_target = resolve_provider_target(
            &strict_catalog,
            &cursor_req,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
        )
        .unwrap();
        let strict_err = resolve_launch(
            &strict_catalog,
            &strict_target,
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED,
            "",
            Some("/profiles/cursor"),
            strict_target.provider,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap_err();
        assert!(
            matches!(strict_err, DaemonError::FailedPrecondition(_)),
            "{strict_err}"
        );
        assert!(strict_err.to_string().contains("runner_available="));
        let explicit_pty = resolve_launch(
            &strict_catalog,
            &strict_target,
            AgentTransport::AGENT_TRANSPORT_PTY,
            "",
            Some("/profiles/cursor"),
            strict_target.provider,
            RuntimeKind::RUNTIME_KIND_HOST,
            &env,
            Some("/bin/bash"),
        )
        .unwrap();
        assert_eq!(explicit_pty.transport, AgentTransport::AGENT_TRANSPORT_PTY);
        assert_eq!(explicit_pty.argv, vec!["cursor-agent"]);
    }
}

#[cfg(test)]
mod terminal_tests {
    use super::*;
    use crate::test_support::test_ctx;

    #[tokio::test]
    async fn recover_stale_sessions_and_mark_terminal_clear_container_id() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(tmp.path()).await;

        let stale_id = SessionId::new().to_string();
        let stale = Session {
            session_id: stale_id.clone(),
            cluster_id: "local".to_owned(),
            title: "oci-stale".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            provider_id: "claude_code".to_owned(),
            runtime_kind: RuntimeKind::RUNTIME_KIND_PODMAN.into(),
            container_id: "container-stale-123".to_owned(),
            working_dir: tmp.path().to_string_lossy().into_owned(),
            status: SessionStatus::SESSION_STATUS_IDLE.into(),
            transport: AgentTransport::AGENT_TRANSPORT_ACP.into(),
            created_unix_ms: 10,
            updated_unix_ms: 10,
            ..Default::default()
        };
        ctx.sqlite.upsert_session(&stale, None, None).await.unwrap();
        assert_eq!(
            ctx.sqlite
                .get_session(&stale_id)
                .await
                .unwrap()
                .unwrap()
                .container_id,
            "container-stale-123"
        );

        let recovered = recover_stale_sessions(&ctx).await.unwrap();
        assert_eq!(recovered, 1);
        let after = ctx.sqlite.get_session(&stale_id).await.unwrap().unwrap();
        assert_eq!(after.status, SessionStatus::SESSION_STATUS_STOPPED);
        assert_eq!(after.container_id, "");

        let active_id = SessionId::new().to_string();
        let active = Session {
            session_id: active_id.clone(),
            container_id: "container-active-456".to_owned(),
            status: SessionStatus::SESSION_STATUS_RUNNING.into(),
            ..stale
        };
        ctx.sqlite
            .upsert_session(&active, None, None)
            .await
            .unwrap();
        mark_terminal(
            &ctx,
            active,
            SessionStatus::SESSION_STATUS_FAILED,
            "simulated crash",
        )
        .await;
        let failed = ctx.sqlite.get_session(&active_id).await.unwrap().unwrap();
        assert_eq!(failed.status, SessionStatus::SESSION_STATUS_FAILED);
        assert_eq!(failed.container_id, "");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn operator_terminal_idle_timeout_stops_unattached_shell() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = test_ctx(tmp.path()).await;
        let mut env = BTreeMap::new();
        env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        env.insert("TERM".to_owned(), "dumb".to_owned());
        let pty = soramux_runtime::pty::spawn_interactive(
            soramux_runtime::pty::InteractiveExecTarget::Host {
                cwd: PathBuf::from(tmp.path()),
            },
            vec!["/bin/sh".to_owned()],
            env,
            tmp.path(),
            soramux_core::runtime::PtySize::default(),
        )
        .await
        .unwrap();

        let (actor, join) = Actor::spawn(
            None,
            OperatorTerminalActor,
            OperatorTerminalArgs {
                ctx,
                session_id: SessionId::new().to_string(),
                pty,
                idle_timeout: Duration::from_millis(150),
            },
        )
        .await
        .unwrap();

        let io = call_infallible(
            &actor,
            |r| OperatorTerminalMsg::PtyChannel { reply: r },
            Some(Duration::from_secs(2)),
        )
        .await
        .unwrap();
        assert!(io.is_some());

        // With zero attached clients, the actor must stop itself after idle_timeout.
        tokio::time::timeout(Duration::from_secs(5), join)
            .await
            .expect("operator terminal did not stop after idle timeout")
            .unwrap();
    }
}
