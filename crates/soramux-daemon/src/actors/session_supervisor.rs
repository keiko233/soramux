//! `SessionSupervisor` (`OneForOne`): validates and prepares new sessions, owns the
//! `session_id → SessionActor` map, and records `SESSION_STATUS_FAILED` when a session actor
//! dies without having reached a terminal status (docs/architecture/actor-supervision.md#failure-isolation).
//!
//! Agents are never restarted automatically.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::future::join_all;
use ractor::{Actor, ActorId, ActorProcessingErr, ActorRef, RpcReplyPort, SupervisionEvent};
use soramux_core::agent::{default_spec, is_valid_option_value, pty_model_effort_args};
use soramux_core::ids::SessionId;
use soramux_core::proto::{
    AccountProfile, AgentProvider, AgentTransport, CreateSessionRequest, EffortOption, ModelOption,
    Project, RuntimeKind, Session, SessionStatus,
};
use soramux_core::runtime::antigravity_isolation_args;
use soramux_core::storage::{AccountStore as _, ProjectStore as _, SessionStore as _};
use soramux_runtime::apple_container::AppleContainerDriver;
use soramux_runtime::wsl::WslDriver;

use crate::actors::account::AccountQuotaMsg;
use crate::actors::session::{
    AppleContainerLaunch, ContainerLaunch, PlatformLaunch, SessionActor, SessionArgs, SessionMsg,
    WslLaunch,
};
use crate::actors::worktree::WorktreeMsg;
use crate::actors::{is_terminal, status_of};
use crate::context::{CALL_TIMEOUT, SharedCtx, call, now_ms, reply};
use crate::error::{DaemonError, DaemonResult};

/// Directory (under the data dir) for sessions without a project.
pub const SCRATCH_DIR: &str = "scratch";

/// Live model / effort options observed from an ACP agent's `configOptions` handshake or update.
#[derive(Debug, Clone, Default)]
pub struct ObservedProviderCapabilities {
    /// Models reported by ACP `configOptions` (category `model`).
    pub models: Vec<ModelOption>,
    /// Current / default model id reported by ACP.
    pub default_model_id: String,
    /// Effort levels reported by ACP `configOptions` (category `thought_level`).
    pub efforts: Vec<EffortOption>,
    /// Current / default reasoning effort reported by ACP.
    pub default_reasoning_effort: String,
    /// Whether the agent advertised a selectable model or effort config option.
    pub supports_live_model_switch: bool,
}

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
    /// Cache live ACP-reported model/effort options for a built-in provider.
    RecordProviderCapabilities {
        /// Provider whose ACP session reported the options.
        provider: AgentProvider,
        /// Observed capabilities.
        capabilities: ObservedProviderCapabilities,
    },
    /// Snapshot of cached ACP-reported capabilities per provider.
    ObservedCapabilities {
        /// Reply port.
        reply: RpcReplyPort<HashMap<AgentProvider, ObservedProviderCapabilities>>,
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
    observed_capabilities: HashMap<AgentProvider, ObservedProviderCapabilities>,
    accepting: bool,
}

/// Resolves `(transport, argv)` for a new session (docs/protocols/acp-integration.md §1.2).
///
/// Container sessions (`in_container`) run the image's binaries, so host `PATH` detection is
/// skipped: the provider's ACP entrypoint is used when it has one, its TUI otherwise.
fn resolve_launch(
    provider: AgentProvider,
    requested: AgentTransport,
    custom_command: &str,
    profile_dir: &str,
    in_container: bool,
) -> DaemonResult<(AgentTransport, Vec<String>)> {
    if !custom_command.trim().is_empty() {
        // Custom commands are split on whitespace; quote-free paths/args only. Whether a custom
        // command speaks ACP cannot be detected, so UNSPECIFIED means the PTY fallback.
        let argv = custom_command
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let transport = match requested {
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED => AgentTransport::AGENT_TRANSPORT_PTY,
            other => other,
        };
        return Ok((transport, argv));
    }
    let spec = default_spec(provider).ok_or_else(|| {
        DaemonError::invalid("provider has no built-in launch spec; set custom_command")
    })?;
    let detected = if in_container {
        None
    } else {
        soramux_runtime::host::detect_agents()
            .into_iter()
            .find(|d| d.provider == provider)
    };
    let acp_ok = spec.acp_command.is_some()
        && (in_container || detected.as_ref().is_some_and(|d| d.acp_available));
    let pty_ok = spec.tui_command.is_some()
        && (in_container || detected.as_ref().is_some_and(|d| d.pty_available));
    let transport = match requested {
        AgentTransport::AGENT_TRANSPORT_ACP | AgentTransport::AGENT_TRANSPORT_UNSPECIFIED
            if acp_ok =>
        {
            AgentTransport::AGENT_TRANSPORT_ACP
        }
        AgentTransport::AGENT_TRANSPORT_ACP => {
            return Err(DaemonError::precondition(format!(
                "{}: ACP entrypoint `{}` is not installed",
                spec.display_name,
                spec.acp_command.map_or_default(|c| c.join(" "))
            )));
        }
        AgentTransport::AGENT_TRANSPORT_PTY if pty_ok => AgentTransport::AGENT_TRANSPORT_PTY,
        AgentTransport::AGENT_TRANSPORT_PTY => {
            return Err(DaemonError::precondition(format!(
                "{}: TUI `{}` is not installed",
                spec.display_name,
                spec.tui_command.map_or_default(|c| c.join(" "))
            )));
        }
        AgentTransport::AGENT_TRANSPORT_UNSPECIFIED if pty_ok => {
            AgentTransport::AGENT_TRANSPORT_PTY
        }
        AgentTransport::AGENT_TRANSPORT_UNSPECIFIED => {
            return Err(DaemonError::precondition(format!(
                "{} is not installed (neither its ACP entrypoint nor its TUI is on PATH)",
                spec.display_name
            )));
        }
    };
    let command = if transport == AgentTransport::AGENT_TRANSPORT_ACP {
        spec.acp_command
    } else {
        spec.tui_command
    };
    let mut argv: Vec<String> = command
        .unwrap_or_default()
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    if provider == AgentProvider::AGENT_PROVIDER_ANTIGRAVITY {
        argv.extend(antigravity_isolation_args(std::path::Path::new(
            profile_dir,
        )));
    }
    Ok((transport, argv))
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

/// Validates the request, creates the worktree if asked, and persists the `STARTING` session.
#[expect(
    clippy::too_many_lines,
    reason = "linear validation pipeline; splitting it hides the order of checks"
)]
async fn prepare(ctx: &SharedCtx, request: CreateSessionRequest) -> DaemonResult<SessionArgs> {
    let custom = request.custom_command.trim().to_owned();
    let provider = match request.provider.as_known() {
        None | Some(AgentProvider::AGENT_PROVIDER_UNSPECIFIED) if !custom.is_empty() => {
            AgentProvider::AGENT_PROVIDER_CUSTOM
        }
        None | Some(AgentProvider::AGENT_PROVIDER_UNSPECIFIED) => {
            return Err(DaemonError::invalid(
                "provider (or custom_command) is required",
            ));
        }
        Some(AgentProvider::AGENT_PROVIDER_CUSTOM) if custom.is_empty() => {
            return Err(DaemonError::invalid(
                "custom provider requires custom_command",
            ));
        }
        Some(p) => p,
    };
    let requested_transport = request
        .transport
        .as_known()
        .unwrap_or(AgentTransport::AGENT_TRANSPORT_UNSPECIFIED);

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
            Some(PlatformLaunch::Oci(
                resolve_container(ctx, runtime, &request.container_image)
                    .await?
                    .into(),
            ))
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

    let profile = resolve_profile(ctx, provider, &request.profile_id).await?;
    let launch_profile_dir = if launch.is_some() {
        soramux_runtime::oci::container_config_dir(provider).to_owned()
    } else {
        profile.isolated_config_dir.clone()
    };
    let (transport, mut argv) = resolve_launch(
        provider,
        requested_transport,
        &custom,
        &launch_profile_dir,
        launch.is_some(),
    )?;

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

    let session_id = SessionId::new().to_string();
    let title = if request.title.trim().is_empty() {
        format!("{provider:?} session")
            .trim_start_matches("AGENT_PROVIDER_")
            .to_lowercase()
    } else {
        request.title.trim().to_owned()
    };

    let (working_dir, git_branch, worktree_path) = if request.create_worktree {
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
        Some(PlatformLaunch::Oci(oci)) => Some(PlatformLaunch::Oci(
            container_launch(ctx, oci, project.as_ref(), worktree_path.is_some()).await?,
        )),
        Some(PlatformLaunch::AppleContainer(mut apple)) => {
            apple.common_git_dir = common_git_dir(project.as_ref(), worktree_path.is_some()).await;
            Some(PlatformLaunch::AppleContainer(apple))
        }
        other => other,
    };

    let now = now_ms();
    let session = Session {
        session_id: session_id.clone(),
        cluster_id: ctx.cluster.cluster_id.clone(),
        title,
        provider: provider.into(),
        profile_id: profile.profile_id.clone(),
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
        profile,
        project,
        initial_prompt: request.initial_prompt,
        inject_orchestrator_prompt: request.inject_orchestrator_prompt,
        mode_id: request.mode_id,
        model_id,
        reasoning_effort,
        launch,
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
    async fn create(
        &mut self,
        myself: &ActorRef<SessionSupervisorMsg>,
        request: CreateSessionRequest,
        port: RpcReplyPort<DaemonResult<Session>>,
    ) {
        if !self.accepting {
            reply(
                port,
                Err(DaemonError::unavailable("daemon is shutting down")),
            );
            return;
        }
        let args = match prepare(&self.ctx, request).await {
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

    async fn shutdown_all(&mut self) {
        self.accepting = false;
        let grace = self.ctx.tunables.shutdown_grace;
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
            observed_capabilities: HashMap::new(),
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
            SessionSupervisorMsg::RecordProviderCapabilities {
                provider,
                capabilities,
            } => {
                if provider != AgentProvider::AGENT_PROVIDER_CUSTOM
                    && provider != AgentProvider::AGENT_PROVIDER_UNSPECIFIED
                {
                    state.observed_capabilities.insert(provider, capabilities);
                }
            }
            SessionSupervisorMsg::ObservedCapabilities { reply: port } => {
                reply(port, state.observed_capabilities.clone());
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
        // OneForOne: a dead session never affects its siblings or this supervisor.
        match event {
            SupervisionEvent::ActorTerminated(cell, _, reason) => {
                state
                    .on_session_exit(
                        cell.get_id(),
                        reason.unwrap_or_else(|| "stopped".to_owned()),
                    )
                    .await;
            }
            SupervisionEvent::ActorFailed(cell, error) => {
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
        .list_sessions(false)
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
        session.updated_unix_ms = now;
        ctx.sqlite
            .upsert_session(&session, Some("daemon restarted"), Some(now))
            .await?;
    }
    Ok(count)
}
