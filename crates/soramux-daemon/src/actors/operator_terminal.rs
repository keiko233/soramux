//! `OperatorTerminalActor`: on-demand interactive operator shell PTY for a session
//! (docs/architecture/acp-provider-resolution-and-terminal-mode.md §5.3.3–§5.3.4,
//! docs/architecture/actor-supervision.md).
//!
//! Decoupled from [`SessionActor`](crate::actors::session::SessionActor) so an operator shell
//! works on live, `FAILED`, and `STOPPED` host sessions (including after daemon restarts) and
//! a shell exit never affects the session's agent channel. At most one actor exists per session;
//! it is owned by [`SessionSupervisor`](crate::actors::session_supervisor::SessionSupervisor)
//! and is **not** counted in `SessionSupervisorMsg::ActiveCount`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ractor::{Actor, ActorProcessingErr, ActorRef, RpcReplyPort};
use soramux_core::agent::ProviderId;
use soramux_core::proto::{AccountProfile, AgentProvider, PtyKind, RuntimeKind, Session};
use soramux_core::runtime::{AccountEnvSpec, EMPTY_ENV, PtySize, build_sanitized_env};
use soramux_runtime::oci::{
    CONTAINER_ENV_PASSTHROUGH, CONTAINER_HOME, CONTAINER_WORKSPACE, container_config_dir,
};
use soramux_runtime::pty::{
    InteractiveExecTarget, PtyHandle, ShellSynthesisOptions, spawn_interactive,
    synthesize_default_shell,
};
use soramux_runtime::wsl::windows_to_wsl_path;
use tokio::task::AbortHandle;

use crate::actors::account::AccountQuotaMsg;
use crate::actors::pty_io::{PtyIoActor, PtyIoArgs, PtyIoMsg, PtyOwner};
use crate::context::{CALL_TIMEOUT, SharedCtx, call, call_infallible, reply};
use crate::error::{DaemonError, DaemonResult};

/// Default idle timeout before an unattached operator shell is torn down (ADR 0010 §5.3.3).
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_mins(10);
/// Default initial PTY dimensions `(cols, rows)`.
const DEFAULT_PTY_SIZE: PtySize = PtySize {
    cols: 120,
    rows: 40,
};
/// Bounded wait for the shell process to be reaped on teardown.
const PTY_KILL_TIMEOUT: Duration = Duration::from_secs(10);

/// Messages accepted by [`OperatorTerminalActor`].
#[derive(Debug)]
pub enum OperatorTerminalMsg {
    /// Returns the underlying `PtyIoActor` if the shell is still alive.
    PtyChannel {
        /// Reply port.
        reply: RpcReplyPort<Option<ActorRef<PtyIoMsg>>>,
    },
    /// Notification from `PtyIoActor` when the number of attached WebSocket clients changes.
    ClientsChanged {
        /// Current number of attached clients.
        count: usize,
    },
    /// Notification from `PtyIoActor` when the shell process exits.
    ShellExited {
        /// Exit code (`-1` when killed by a signal).
        exit_code: i32,
    },
    /// Internal: idle timeout elapsed with zero attached clients.
    IdleTimeout {
        /// Generation when the timer was scheduled (guards against ABA races).
        generation: u64,
    },
    /// Graceful teardown: kills the shell and stops the actor.
    Stop {
        /// Reply port.
        reply: RpcReplyPort<()>,
    },
}

/// Start-up arguments for [`OperatorTerminalActor`].
#[derive(Debug)]
pub struct OperatorTerminalArgs {
    /// Daemon context.
    pub ctx: SharedCtx,
    /// Owning session id.
    pub session_id: String,
    /// Spawned interactive shell PTY handle.
    pub pty: PtyHandle,
    /// Idle timeout with zero attached clients before automatic teardown.
    pub idle_timeout: Duration,
}

/// The on-demand operator terminal actor.
#[derive(Debug)]
pub struct OperatorTerminalActor;

/// Actor state.
pub struct OperatorTerminalState {
    session_id: String,
    pty_io: Option<ActorRef<PtyIoMsg>>,
    clients: usize,
    idle_timeout: Duration,
    idle_generation: u64,
    idle_timer: Option<AbortHandle>,
}

impl std::fmt::Debug for OperatorTerminalState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperatorTerminalState")
            .field("session_id", &self.session_id)
            .field("clients", &self.clients)
            .field("alive", &self.pty_io.is_some())
            .finish_non_exhaustive()
    }
}

impl OperatorTerminalState {
    fn cancel_idle_timer(&mut self) {
        if let Some(timer) = self.idle_timer.take() {
            timer.abort();
        }
    }

    fn schedule_idle_timer(&mut self, myself: &ActorRef<OperatorTerminalMsg>) {
        self.cancel_idle_timer();
        let generation = self.idle_generation;
        self.idle_timer = Some(
            myself
                .send_after(self.idle_timeout, move || {
                    OperatorTerminalMsg::IdleTimeout { generation }
                })
                .abort_handle(),
        );
    }

    async fn kill_and_stop_pty(&mut self) {
        if let Some(io) = self.pty_io.take() {
            if let Err(error) =
                call_infallible(&io, |r| PtyIoMsg::Kill { reply: r }, Some(PTY_KILL_TIMEOUT)).await
            {
                tracing::debug!(session_id = %self.session_id, %error, "operator terminal PTY kill failed");
            }
            io.stop(None);
        }
    }
}

impl Actor for OperatorTerminalActor {
    type Msg = OperatorTerminalMsg;
    type State = OperatorTerminalState;
    type Arguments = OperatorTerminalArgs;

    async fn pre_start(
        &self,
        myself: ActorRef<Self::Msg>,
        args: OperatorTerminalArgs,
    ) -> Result<Self::State, ActorProcessingErr> {
        let (io, _join) = Actor::spawn_linked(
            None,
            PtyIoActor,
            PtyIoArgs {
                ctx: Arc::clone(&args.ctx),
                session_id: args.session_id.clone(),
                kind: PtyKind::PTY_KIND_TERMINAL,
                pty: args.pty,
                owner: PtyOwner::Terminal(myself.clone()),
            },
            myself.get_cell(),
        )
        .await?;
        let mut state = OperatorTerminalState {
            session_id: args.session_id,
            pty_io: Some(io),
            clients: 0,
            idle_timeout: args.idle_timeout,
            idle_generation: 0,
            idle_timer: None,
        };
        state.schedule_idle_timer(&myself);
        Ok(state)
    }

    async fn post_stop(
        &self,
        _myself: ActorRef<Self::Msg>,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        state.cancel_idle_timer();
        state.kill_and_stop_pty().await;
        Ok(())
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            OperatorTerminalMsg::PtyChannel { reply: port } => {
                reply(port, state.pty_io.clone());
            }
            OperatorTerminalMsg::ClientsChanged { count } => {
                state.clients = count;
                state.idle_generation = state.idle_generation.wrapping_add(1);
                if count == 0 {
                    state.schedule_idle_timer(&myself);
                } else {
                    state.cancel_idle_timer();
                }
            }
            OperatorTerminalMsg::ShellExited { exit_code } => {
                tracing::debug!(
                    session_id = %state.session_id,
                    exit_code,
                    "operator terminal shell exited"
                );
                state.cancel_idle_timer();
                if let Some(io) = state.pty_io.take() {
                    io.stop(None);
                }
                myself.stop(None);
            }
            OperatorTerminalMsg::IdleTimeout { generation } => {
                if generation == state.idle_generation && state.clients == 0 {
                    tracing::info!(
                        session_id = %state.session_id,
                        "operator terminal idle timeout elapsed; stopping shell"
                    );
                    state.idle_timer = None;
                    state.kill_and_stop_pty().await;
                    myself.stop(None);
                }
            }
            OperatorTerminalMsg::Stop { reply: port } => {
                state.cancel_idle_timer();
                state.kill_and_stop_pty().await;
                reply(port, ());
                myself.stop(None);
            }
        }
        Ok(())
    }
}

/// Prepared interactive shell launch parameters for an operator terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorShellPlan {
    /// Synthesized shell argv.
    pub argv: Vec<String>,
    /// Sanitized environment (`soramux_env: None`; never carries `SORAMUX_SESSION_TOKEN`).
    pub env: BTreeMap<String, String>,
    /// Target working directory (host `working_dir` for Host/WSL, `/workspace` for containers).
    pub cwd: PathBuf,
}

fn build_operator_env(
    provider: AgentProvider,
    isolated_config_dir: Option<&Path>,
    extra_env: &BTreeMap<String, String>,
    provider_slug: Option<&str>,
    is_macos: bool,
    host_env: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    build_sanitized_env(
        &AccountEnvSpec {
            provider,
            isolated_config_dir,
            runner_env: &EMPTY_ENV,
            override_env: &EMPTY_ENV,
            extra_env,
            soramux_env: None,
            node_bin_dir: None,
            soramux_bin_dir: None,
            provider_slug,
            config_dir_env: None,
            is_macos,
        },
        host_env,
    )
}

/// Computes the environment, shell argv, and cwd for an operator terminal hydrated from a
/// stored [`Session`] row and optional [`AccountProfile`] (ADR 0010 §5.3.3–§5.3.4).
///
/// # Errors
/// [`DaemonError::FailedPrecondition`] for unsupported runtimes or untranslatable WSL paths.
pub fn build_operator_terminal_plan(
    session: &Session,
    profile: Option<&AccountProfile>,
    runtime_kind: RuntimeKind,
    source_rc_files: bool,
    host_env: impl Fn(&str) -> Option<String>,
    is_macos: bool,
    is_windows: bool,
) -> DaemonResult<OperatorShellPlan> {
    let provider = profile
        .and_then(|p| p.provider.as_known())
        .or_else(|| session.provider.as_known())
        .unwrap_or(AgentProvider::AGENT_PROVIDER_CUSTOM);
    let provider_slug = if session.provider_id.is_empty() {
        None
    } else {
        ProviderId::parse(&session.provider_id)
            .ok()
            .filter(|id| id.is_registry() || id.is_custom())
            .map(|id| id.provider_slug())
    };
    let extra_env: BTreeMap<String, String> = profile.map_or_default(|p| {
        p.extra_env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    });
    let profile_bound = profile.is_some();
    let passthrough = |key: &str| {
        CONTAINER_ENV_PASSTHROUGH
            .contains(&key)
            .then(|| host_env(key))
            .flatten()
    };

    let (mut env, argv, cwd) = match runtime_kind {
        RuntimeKind::RUNTIME_KIND_HOST | RuntimeKind::RUNTIME_KIND_UNSPECIFIED => {
            let env = build_operator_env(
                provider,
                profile.map(|p| Path::new(&p.isolated_config_dir)),
                &extra_env,
                provider_slug.as_deref(),
                is_macos,
                &host_env,
            );
            let shell_env = if is_windows {
                host_env("COMSPEC")
            } else {
                host_env("SHELL")
            };
            let argv = synthesize_default_shell(ShellSynthesisOptions {
                shell_env: shell_env.as_deref(),
                is_windows,
                profile_bound,
                source_rc_files,
            });
            (env, argv, PathBuf::from(&session.working_dir))
        }
        RuntimeKind::RUNTIME_KIND_PODMAN
        | RuntimeKind::RUNTIME_KIND_DOCKER
        | RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER => {
            let mut env = build_operator_env(
                provider,
                profile.map(|_| Path::new(container_config_dir(provider))),
                &extra_env,
                provider_slug.as_deref(),
                false,
                passthrough,
            );
            env.insert("HOME".to_owned(), CONTAINER_HOME.to_owned());
            let argv = synthesize_default_shell(ShellSynthesisOptions {
                shell_env: None,
                is_windows: false,
                profile_bound,
                source_rc_files,
            });
            (env, argv, PathBuf::from(CONTAINER_WORKSPACE))
        }
        RuntimeKind::RUNTIME_KIND_WSL => {
            let wsl_profile = profile
                .map(|p| windows_to_wsl_path(&p.isolated_config_dir))
                .transpose()
                .map_err(|error| DaemonError::precondition(error.to_string()))?;
            let env = build_operator_env(
                provider,
                wsl_profile.as_deref().map(Path::new),
                &extra_env,
                provider_slug.as_deref(),
                false,
                passthrough,
            );
            let argv = synthesize_default_shell(ShellSynthesisOptions {
                shell_env: None,
                is_windows: false,
                profile_bound,
                source_rc_files,
            });
            (env, argv, PathBuf::from(&session.working_dir))
        }
        other => {
            return Err(DaemonError::precondition(format!(
                "runtime {other:?} does not support operator terminals"
            )));
        }
    };
    // Defense-in-depth (ADR 0010 §5.3.4): never expose a session token in an operator shell.
    env.remove("SORAMUX_SESSION_TOKEN");
    Ok(OperatorShellPlan { argv, env, cwd })
}

/// Hydrates runtime target, profile, and environment from `session` and spawns an interactive
/// shell PTY (ADR 0010 §5.3.3).
///
/// # Errors
/// [`DaemonError::FailedPrecondition`] if a non-host session has no live runtime/container, if
/// the working directory or profile is missing, or if the runtime is unavailable.
pub async fn hydrate_and_spawn_pty(
    ctx: &SharedCtx,
    session: &Session,
    live_session: bool,
    source_rc_files: bool,
) -> DaemonResult<PtyHandle> {
    let runtime_kind = session
        .runtime_kind
        .as_known()
        .filter(|k| *k != RuntimeKind::RUNTIME_KIND_UNSPECIFIED)
        .unwrap_or(RuntimeKind::RUNTIME_KIND_HOST);

    let target = match runtime_kind {
        RuntimeKind::RUNTIME_KIND_HOST => {
            let dir = PathBuf::from(&session.working_dir);
            match tokio::fs::metadata(&dir).await {
                Ok(meta) if meta.is_dir() => InteractiveExecTarget::Host { cwd: dir },
                _ => {
                    return Err(DaemonError::precondition(format!(
                        "working directory `{}` does not exist",
                        session.working_dir
                    )));
                }
            }
        }
        RuntimeKind::RUNTIME_KIND_PODMAN | RuntimeKind::RUNTIME_KIND_DOCKER => {
            if !live_session || session.container_id.is_empty() {
                return Err(DaemonError::precondition(
                    "runtime released; open a standalone Terminal session for this project",
                ));
            }
            let engine = ctx.oci_engine(runtime_kind).await?;
            InteractiveExecTarget::Oci {
                engine,
                container_id: session.container_id.clone(),
            }
        }
        RuntimeKind::RUNTIME_KIND_APPLE_CONTAINER => {
            if !live_session || session.container_id.is_empty() {
                return Err(DaemonError::precondition(
                    "runtime released; open a standalone Terminal session for this project",
                ));
            }
            InteractiveExecTarget::Apple {
                container_name: session.container_id.clone(),
            }
        }
        RuntimeKind::RUNTIME_KIND_WSL => {
            if !live_session {
                return Err(DaemonError::precondition(
                    "runtime released; open a standalone Terminal session for this project",
                ));
            }
            InteractiveExecTarget::Wsl { distro: None }
        }
        other => {
            return Err(DaemonError::precondition(format!(
                "runtime {other:?} does not support operator terminals"
            )));
        }
    };

    let profile = if session.profile_id.is_empty() {
        None
    } else {
        let accounts = ctx.accounts()?;
        let found = call(
            &accounts,
            |r| AccountQuotaMsg::GetProfile {
                profile_id: session.profile_id.clone(),
                reply: r,
            },
            Some(CALL_TIMEOUT),
        )
        .await?;
        Some(found.ok_or_else(|| {
            DaemonError::precondition(format!(
                "profile `{}` for session `{}` not found",
                session.profile_id, session.session_id
            ))
        })?)
    };

    let plan = build_operator_terminal_plan(
        session,
        profile.as_ref(),
        runtime_kind,
        source_rc_files,
        |key| std::env::var(key).ok(),
        cfg!(target_os = "macos"),
        cfg!(target_os = "windows"),
    )?;
    spawn_interactive(target, plan.argv, plan.env, &plan.cwd, DEFAULT_PTY_SIZE)
        .await
        .map_err(DaemonError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_session(runtime: RuntimeKind, working_dir: &str) -> Session {
        Session {
            session_id: "sess-1".to_owned(),
            provider: AgentProvider::AGENT_PROVIDER_CLAUDE_CODE.into(),
            provider_id: "claude_code".to_owned(),
            profile_id: "prof-1".to_owned(),
            runtime_kind: runtime.into(),
            working_dir: working_dir.to_owned(),
            ..Default::default()
        }
    }

    fn sample_profile(provider: AgentProvider, dir: &str) -> AccountProfile {
        let mut profile = AccountProfile {
            profile_id: "prof-1".to_owned(),
            provider: provider.into(),
            isolated_config_dir: dir.to_owned(),
            ..Default::default()
        };
        profile
            .extra_env
            .insert("CUSTOM_FLAG".to_owned(), "yes".to_owned());
        profile
            .extra_env
            .insert("SORAMUX_SESSION_TOKEN".to_owned(), "must-strip".to_owned());
        profile
    }

    #[test]
    fn host_operator_shell_uses_profile_isolation_rc_skip_and_no_session_token() {
        let session = sample_session(RuntimeKind::RUNTIME_KIND_HOST, "/tmp/worktree");
        let profile = sample_profile(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            "/data/profiles/p1",
        );
        let plan = build_operator_terminal_plan(
            &session,
            Some(&profile),
            RuntimeKind::RUNTIME_KIND_HOST,
            false,
            |k| match k {
                "SHELL" => Some("/bin/bash".to_owned()),
                "PATH" => Some("/usr/bin:/bin".to_owned()),
                "TERM" => Some("xterm-256color".to_owned()),
                "ANTHROPIC_API_KEY" => Some("host-secret-must-not-leak".to_owned()),
                _ => None,
            },
            false,
            false,
        )
        .unwrap();

        assert_eq!(plan.cwd, PathBuf::from("/tmp/worktree"));
        assert_eq!(plan.argv, vec!["/bin/bash", "--norc", "--noprofile"]);
        assert_eq!(
            plan.env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some("/data/profiles/p1")
        );
        assert_eq!(plan.env.get("CUSTOM_FLAG").map(String::as_str), Some("yes"));
        assert!(!plan.env.contains_key("ANTHROPIC_API_KEY"));
        assert!(!plan.env.contains_key("SORAMUX_SESSION_TOKEN"));
        assert!(!plan.env.contains_key("SORAMUX_SOCKET"));
    }

    #[test]
    fn container_operator_shell_uses_workspace_container_config_dir_and_passthrough_only() {
        let session = sample_session(RuntimeKind::RUNTIME_KIND_PODMAN, "/host/worktree");
        let profile = sample_profile(AgentProvider::AGENT_PROVIDER_CODEX, "/host/profiles/p1");
        let plan = build_operator_terminal_plan(
            &session,
            Some(&profile),
            RuntimeKind::RUNTIME_KIND_PODMAN,
            false,
            |k| match k {
                "SHELL" => Some("/opt/homebrew/bin/zsh".to_owned()),
                "PATH" => Some("/host/only/bin".to_owned()),
                "HOME" => Some("/Users/host".to_owned()),
                "TERM" => Some("xterm-256color".to_owned()),
                "LANG" => Some("en_US.UTF-8".to_owned()),
                _ => None,
            },
            true,
            false,
        )
        .unwrap();

        assert_eq!(plan.cwd, PathBuf::from(CONTAINER_WORKSPACE));
        assert_eq!(plan.argv, vec!["sh"]);
        assert_eq!(
            plan.env.get("HOME").map(String::as_str),
            Some(CONTAINER_HOME)
        );
        assert_eq!(
            plan.env.get("CODEX_HOME").map(String::as_str),
            Some("/home/agent/.codex")
        );
        assert_eq!(
            plan.env.get("TERM").map(String::as_str),
            Some("xterm-256color")
        );
        assert_eq!(
            plan.env.get("LANG").map(String::as_str),
            Some("en_US.UTF-8")
        );
        assert!(
            !plan.env.contains_key("PATH"),
            "host PATH must not leak into container shells"
        );
        assert!(!plan.env.contains_key("SORAMUX_SESSION_TOKEN"));
        assert!(!plan.env.contains_key("CLAUDE_SECURESTORAGE_CONFIG_DIR"));
    }

    #[test]
    fn custom_provider_operator_shell_isolates_per_agent_slug_xdg() {
        let mut session = sample_session(RuntimeKind::RUNTIME_KIND_HOST, "/tmp/worktree");
        session.provider = AgentProvider::AGENT_PROVIDER_CUSTOM.into();
        session.provider_id = "custom:my-agent".to_owned();
        let profile = sample_profile(AgentProvider::AGENT_PROVIDER_CUSTOM, "/data/profiles/c1");
        let plan = build_operator_terminal_plan(
            &session,
            Some(&profile),
            RuntimeKind::RUNTIME_KIND_HOST,
            false,
            |k| (k == "SHELL").then(|| "/bin/zsh".to_owned()),
            false,
            false,
        )
        .unwrap();

        assert_eq!(plan.argv, vec!["/bin/zsh", "-f"]);
        assert_eq!(
            plan.env.get("XDG_CONFIG_HOME").map(String::as_str),
            Some("/data/profiles/c1/agents/custom-my-agent")
        );
    }

    #[test]
    fn wsl_operator_shell_translates_profile_path_and_skips_host_env() {
        let session = sample_session(RuntimeKind::RUNTIME_KIND_WSL, r"C:\Users\alice\repo");
        let profile = sample_profile(
            AgentProvider::AGENT_PROVIDER_CLAUDE_CODE,
            r"C:\Users\alice\soramux\profiles\p1",
        );
        let plan = build_operator_terminal_plan(
            &session,
            Some(&profile),
            RuntimeKind::RUNTIME_KIND_WSL,
            false,
            |k| match k {
                "COMSPEC" => Some(r"C:\Windows\System32\cmd.exe".to_owned()),
                "TERM" => Some("xterm-256color".to_owned()),
                "PATH" => Some(r"C:\Windows".to_owned()),
                _ => None,
            },
            false,
            true,
        )
        .unwrap();

        assert_eq!(plan.cwd, PathBuf::from(r"C:\Users\alice\repo"));
        assert_eq!(plan.argv, vec!["sh"]);
        assert_eq!(
            plan.env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some("/mnt/c/Users/alice/soramux/profiles/p1")
        );
        assert!(!plan.env.contains_key("PATH"));
        assert!(!plan.env.contains_key("SORAMUX_SESSION_TOKEN"));
    }
}
