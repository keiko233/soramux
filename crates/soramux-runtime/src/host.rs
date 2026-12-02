//! `HostDriver`: runs agents as local processes with a sanitized environment
//! (docs/architecture/runtime-isolation.md, Phase 1).
//!
//! Account isolation is computed beforehand ([`soramux_core::runtime::build_sanitized_env`]);
//! this driver always clears the daemon's ambient environment and applies exactly
//! [`SpawnSpec::env`], so host credentials never leak into agents or helpers.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use soramux_core::agent::DEFAULT_AGENTS;
use soramux_core::proto::{AgentTransport, DetectedAgent};
use soramux_core::runtime::{HelperOutput, RuntimeDriver, SpawnSpec};

use crate::RuntimeError;
use crate::pty::PtyHandle;

/// How long [`HostDriver::teardown`] waits for a killed process to be reaped.
const TEARDOWN_REAP_TIMEOUT: Duration = Duration::from_secs(5);

/// Phase 1 driver: local processes, sanitized env, no container.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostDriver;

/// A process with piped stdio. The pipes are `Option`s so callers can take ownership
/// (e.g. hand `stdin`/`stdout` to [`crate::acp::AcpSessionHandle::connect`]).
#[derive(Debug)]
pub struct PipedProcess {
    /// The child process (`kill_on_drop` is set).
    pub child: Child,
    /// Agent standard input.
    pub stdin: Option<ChildStdin>,
    /// Agent standard output.
    pub stdout: Option<ChildStdout>,
    /// Agent standard error (drain it, or the agent may block on a full pipe).
    pub stderr: Option<ChildStderr>,
}

/// Handle to a process started by [`HostDriver`].
#[derive(Debug)]
pub enum HostProcess {
    /// ACP agent with piped stdio.
    Acp(PipedProcess),
    /// TUI agent attached to a PTY.
    Pty(PtyHandle),
    /// Non-interactive helper command with piped stdio.
    Helper(PipedProcess),
}

impl HostProcess {
    /// OS process id, if still known.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        match self {
            Self::Acp(p) | Self::Helper(p) => p.child.id(),
            Self::Pty(p) => p.pid(),
        }
    }
}

/// Converts an exit status to a code, `-1` when terminated by a signal.
pub(crate) fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(-1)
}

impl HostDriver {
    /// Creates the driver.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    fn piped_command(spec: &SpawnSpec) -> Result<Command, RuntimeError> {
        let (program, args) = split_argv(spec)?;
        let mut cmd = Command::new(program);
        cmd.args(args)
            .env_clear()
            .envs(&spec.env)
            .current_dir(&spec.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        Ok(cmd)
    }

    fn spawn_piped(spec: &SpawnSpec) -> Result<PipedProcess, RuntimeError> {
        let mut child = Self::piped_command(spec)?
            .spawn()
            .map_err(|e| RuntimeError::io(format!("spawn `{}`", spec.argv.join(" ")), e))?;
        Ok(PipedProcess {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            child,
        })
    }

    /// Runs a helper to completion with a deadline and an output cap, capturing stdout and
    /// stderr separately (each capped at `max_output_bytes`; excess is discarded and
    /// `truncated` is set). Standard input is closed immediately.
    ///
    /// # Errors
    /// [`RuntimeError::Timeout`] if the deadline passes (the helper is killed), or spawn/I/O
    /// errors.
    pub async fn run_helper_bounded(
        &self,
        spec: SpawnSpec,
        timeout: Duration,
        max_output_bytes: usize,
    ) -> Result<HelperOutput, RuntimeError> {
        self.prepare_env(&spec).await?;
        let mut proc = Self::spawn_piped(&spec)?;
        drop(proc.stdin.take());
        let stdout = proc.stdout.take();
        let stderr = proc.stderr.take();

        let run = async {
            let (out, err, status) = tokio::join!(
                read_capped(stdout, max_output_bytes),
                read_capped(stderr, max_output_bytes),
                proc.child.wait(),
            );
            let status = status.map_err(|e| RuntimeError::io("wait helper", e))?;
            let (stdout, out_trunc) = out?;
            let (stderr, err_trunc) = err?;
            Ok::<_, RuntimeError>(HelperOutput {
                exit_code: exit_code(status),
                stdout,
                stderr,
                truncated: out_trunc || err_trunc,
            })
        };
        if let Ok(result) = Box::pin(tokio::time::timeout(timeout, run)).await {
            result
        } else {
            kill_and_reap(&mut proc.child).await?;
            Err(RuntimeError::Timeout(timeout))
        }
    }
}

fn split_argv(spec: &SpawnSpec) -> Result<(&String, &[String]), RuntimeError> {
    match spec.argv.split_first() {
        Some((program, args)) if !program.is_empty() => Ok((program, args)),
        _ => Err(RuntimeError::InvalidSpec(
            "argv must contain a non-empty program".to_owned(),
        )),
    }
}

/// Reads `reader` to EOF keeping at most `cap` bytes. Returns `(bytes, truncated)`.
pub(crate) async fn read_capped(
    reader: Option<impl AsyncRead + Unpin>,
    cap: usize,
) -> Result<(Vec<u8>, bool), RuntimeError> {
    let Some(mut reader) = reader else {
        return Ok((Vec::new(), false));
    };
    let mut out = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut buf)
            .await
            .map_err(|e| RuntimeError::io("read helper output", e))?;
        if n == 0 {
            return Ok((out, truncated));
        }
        let room = cap.saturating_sub(out.len());
        if n > room {
            truncated = true;
        }
        out.extend_from_slice(&buf[..n.min(room)]);
    }
}

pub(crate) async fn kill_and_reap(child: &mut Child) -> Result<(), RuntimeError> {
    if child
        .try_wait()
        .map_err(|e| RuntimeError::io("poll child", e))?
        .is_some()
    {
        return Ok(());
    }
    if let Err(e) = child.start_kill() {
        // The child may have exited between `try_wait` and `start_kill`.
        if child
            .try_wait()
            .map_err(|e| RuntimeError::io("poll child", e))?
            .is_none()
        {
            return Err(RuntimeError::io("kill child", e));
        }
    }
    match tokio::time::timeout(TEARDOWN_REAP_TIMEOUT, child.wait()).await {
        Ok(status) => status
            .map(|_| ())
            .map_err(|e| RuntimeError::io("reap child", e)),
        Err(_) => Err(RuntimeError::Timeout(TEARDOWN_REAP_TIMEOUT)),
    }
}

impl RuntimeDriver for HostDriver {
    type Process = HostProcess;
    type Error = RuntimeError;

    async fn prepare_env(&self, spec: &SpawnSpec) -> Result<(), RuntimeError> {
        split_argv(spec)?;
        match tokio::fs::metadata(&spec.cwd).await {
            Ok(meta) if meta.is_dir() => Ok(()),
            Ok(_) => Err(RuntimeError::InvalidSpec(format!(
                "cwd `{}` is not a directory",
                spec.cwd.display()
            ))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(RuntimeError::NotFound(spec.cwd.clone()))
            }
            Err(e) => Err(RuntimeError::io(
                format!("stat cwd `{}`", spec.cwd.display()),
                e,
            )),
        }
    }

    async fn spawn_agent(&self, spec: SpawnSpec) -> Result<HostProcess, RuntimeError> {
        self.prepare_env(&spec).await?;
        match spec.transport {
            AgentTransport::AGENT_TRANSPORT_ACP => Self::spawn_piped(&spec).map(HostProcess::Acp),
            AgentTransport::AGENT_TRANSPORT_PTY => PtyHandle::spawn(&spec).map(HostProcess::Pty),
            AgentTransport::AGENT_TRANSPORT_TERMINAL => Err(RuntimeError::Core(
                soramux_core::CoreError::TerminalModeUnsupported,
            )),
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED => Err(RuntimeError::InvalidSpec(
                "transport must be resolved (ACP or PTY) before spawn".to_owned(),
            )),
        }
    }

    async fn exec_helper(&self, spec: SpawnSpec) -> Result<HostProcess, RuntimeError> {
        self.prepare_env(&spec).await?;
        Self::spawn_piped(&spec).map(HostProcess::Helper)
    }

    async fn teardown(&self, process: HostProcess) -> Result<(), RuntimeError> {
        match process {
            HostProcess::Acp(mut p) | HostProcess::Helper(mut p) => {
                // Closing stdin first lets well-behaved ACP agents exit on their own.
                drop(p.stdin.take());
                kill_and_reap(&mut p.child).await
            }
            HostProcess::Pty(mut pty) => pty.kill().await,
        }
    }
}

/// Probes every built-in agent ([`DEFAULT_AGENTS`]) on the daemon's `PATH`. Nothing is
/// executed, downloaded or installed (docs/protocols/acp-integration.md §1.2).
#[must_use]
pub fn detect_agents() -> Vec<DetectedAgent> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let pathext = std::env::var_os("PATHEXT");
    detect_agents_in(&path, pathext.as_deref())
}

/// [`detect_agents`] against an explicit `PATH` (and Windows `PATHEXT`) value.
#[must_use]
pub fn detect_agents_in(path: &OsStr, pathext: Option<&OsStr>) -> Vec<DetectedAgent> {
    DEFAULT_AGENTS
        .iter()
        .map(|spec| {
            let found = |cmd: Option<&'static [&'static str]>| {
                cmd.and_then(|argv| argv.first())
                    .is_some_and(|program| find_on_path(program, path, pathext).is_some())
            };
            let acp_available = found(spec.acp_command);
            DetectedAgent {
                provider: spec.provider.into(),
                acp_available,
                pty_available: found(spec.tui_command),
                acp_command: if acp_available {
                    spec.acp_command.map_or_default(|c| c.join(" "))
                } else {
                    String::new()
                },
                ..Default::default()
            }
        })
        .collect()
}

/// Resolves `program` against a `PATH`-style list (honouring `PATHEXT` on Windows).
#[must_use]
pub fn find_on_path(program: &str, path: &OsStr, pathext: Option<&OsStr>) -> Option<PathBuf> {
    let exts: Vec<String> = if cfg!(windows) {
        let raw = pathext.map_or_else(
            || ".COM;.EXE;.BAT;.CMD".to_owned(),
            |p| p.to_string_lossy().into_owned(),
        );
        std::iter::once(String::new())
            .chain(raw.split(';').filter(|e| !e.is_empty()).map(str::to_owned))
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| {
            exts.iter()
                .map(move |ext| dir.join(format!("{program}{ext}")))
        })
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn spec(argv: &[&str], cwd: &Path) -> SpawnSpec {
        let mut env = BTreeMap::new();
        env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        SpawnSpec {
            argv: argv.iter().map(|s| (*s).to_owned()).collect(),
            cwd: cwd.to_path_buf(),
            env,
            transport: AgentTransport::AGENT_TRANSPORT_ACP,
            pty_size: (80, 24),
        }
    }

    #[tokio::test]
    async fn prepare_env_validates_cwd_and_argv() {
        let tmp = tempfile::tempdir().unwrap();
        let driver = HostDriver::new();
        assert!(
            driver
                .prepare_env(&spec(&["true"], tmp.path()))
                .await
                .is_ok()
        );
        assert!(matches!(
            driver.prepare_env(&spec(&[], tmp.path())).await,
            Err(RuntimeError::InvalidSpec(_))
        ));
        assert!(matches!(
            driver
                .prepare_env(&spec(&["true"], &tmp.path().join("missing")))
                .await,
            Err(RuntimeError::NotFound(_))
        ));
        let file = tmp.path().join("f");
        std::fs::write(&file, "").unwrap();
        assert!(matches!(
            driver.prepare_env(&spec(&["true"], &file)).await,
            Err(RuntimeError::InvalidSpec(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bounded_helper_caps_output_and_times_out() {
        let tmp = tempfile::tempdir().unwrap();
        let driver = HostDriver::new();
        let out = driver
            .run_helper_bounded(
                spec(
                    &["sh", "-c", "printf 0123456789; echo err >&2; exit 3"],
                    tmp.path(),
                ),
                Duration::from_secs(10),
                4,
            )
            .await
            .unwrap();
        assert_eq!(out.exit_code, 3);
        assert_eq!(out.stdout, b"0123");
        assert_eq!(out.stderr, b"err\n");
        assert!(out.truncated);

        let err = driver
            .run_helper_bounded(
                spec(&["sleep", "30"], tmp.path()),
                Duration::from_millis(200),
                1024,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::Timeout(_)), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn teardown_is_safe_after_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let driver = HostDriver::new();
        let proc = driver
            .spawn_agent(spec(&["sleep", "30"], tmp.path()))
            .await
            .unwrap();
        assert!(proc.pid().is_some());
        driver.teardown(proc).await.unwrap();

        let mut proc = driver
            .exec_helper(spec(&["true"], tmp.path()))
            .await
            .unwrap();
        if let HostProcess::Helper(p) = &mut proc {
            p.child.wait().await.unwrap();
        }
        driver.teardown(proc).await.unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn detects_agents_on_path_only() {
        use soramux_core::proto::AgentProvider as P;
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        for name in ["agy", "claude", "cursor-agent"] {
            let p = tmp.path().join(name);
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // Not executable: must not be detected.
        std::fs::write(tmp.path().join("codex"), "").unwrap();

        let detected = detect_agents_in(tmp.path().as_os_str(), None);
        let by = |p: soramux_core::proto::AgentProvider| {
            detected
                .iter()
                .find(|d| d.provider.as_known() == Some(p))
                .unwrap()
                .clone()
        };
        let agy = by(P::AGENT_PROVIDER_ANTIGRAVITY);
        assert!(agy.acp_available && agy.pty_available);
        assert_eq!(agy.acp_command, "agy acp");
        let claude = by(P::AGENT_PROVIDER_CLAUDE_CODE);
        assert!(!claude.acp_available && claude.pty_available);
        assert_eq!(claude.acp_command, "");
        let codex = by(P::AGENT_PROVIDER_CODEX);
        assert!(!codex.acp_available && !codex.pty_available);
        assert!(by(P::AGENT_PROVIDER_CURSOR).pty_available);
    }
}
