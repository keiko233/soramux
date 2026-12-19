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

use soramux_core::agent::{AcpResolution, AgentCatalog, AgentCatalogEntry};
use soramux_core::proto::{
    AgentProvider, AgentTransport, DetectedAgent, ResolutionSource, RuntimeKind,
};
use soramux_core::runtime::{HelperOutput, RuntimeDriver, SpawnSpec};

use crate::RuntimeError;
use crate::pty::PtyHandle;
use crate::resolver::{
    ResolverEnv, is_container_runtime, is_runner_available, resolve_acp_entrypoint,
    resolve_cli_binary,
};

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
            AgentTransport::AGENT_TRANSPORT_PTY | AgentTransport::AGENT_TRANSPORT_TERMINAL => {
                PtyHandle::spawn(&spec).map(HostProcess::Pty)
            }
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED => Err(RuntimeError::InvalidSpec(
                "transport must be resolved (ACP, PTY, or TERMINAL) before spawn".to_owned(),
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

/// Probes every built-in agent in [`AgentCatalog::builtin_default`] against the daemon's `PATH`.
/// Nothing is executed, downloaded, or installed (docs/protocols/acp-integration.md §1.2, ADR 0010).
#[must_use]
pub fn detect_agents() -> Vec<DetectedAgent> {
    let env = ResolverEnv::from_system(PathBuf::new());
    detect_agents_with_catalog(
        &AgentCatalog::builtin_default(),
        RuntimeKind::RUNTIME_KIND_HOST,
        &env,
    )
}

/// [`detect_agents`] against an explicit `PATH` (and Windows `PATHEXT`) value using
/// [`AgentCatalog::builtin_default`].
#[must_use]
pub fn detect_agents_in(path: &OsStr, pathext: Option<&OsStr>) -> Vec<DetectedAgent> {
    let env = ResolverEnv::with_path(path, pathext.map(OsStr::to_os_string), PathBuf::new());
    detect_agents_with_catalog(
        &AgentCatalog::builtin_default(),
        RuntimeKind::RUNTIME_KIND_HOST,
        &env,
    )
}

/// Catalog-driven, stat-only agent detection returning one [`DetectedAgent`] per catalog entry
/// with ADR 0010 fields `6..=13` populated (zero subprocesses, zero network I/O).
#[must_use]
pub fn detect_agents_with_catalog(
    catalog: &AgentCatalog,
    runtime_kind: RuntimeKind,
    env: &ResolverEnv,
) -> Vec<DetectedAgent> {
    detect_agents_and_resolutions(catalog, runtime_kind, env)
        .into_iter()
        .map(|(detected, _)| detected)
        .collect()
}

/// Catalog-driven, stat-only agent detection returning each entry's [`DetectedAgent`] together
/// with its [`AcpResolution`] so callers (e.g. `CapabilityRegistryActor`) can compute host
/// fingerprints and probe plans in one pass without redundant `stat` calls.
#[must_use]
pub fn detect_agents_and_resolutions(
    catalog: &AgentCatalog,
    runtime_kind: RuntimeKind,
    env: &ResolverEnv,
) -> Vec<(DetectedAgent, AcpResolution)> {
    let effective_env = if catalog.verified_tier2_binaries.is_empty() {
        env.clone()
    } else {
        let mut merged = catalog.verified_tier2_binaries.clone();
        for (k, v) in &env.verified_tier2_binaries {
            merged.insert(k.clone(), v.clone());
        }
        env.clone().with_verified_tier2(merged)
    };

    catalog
        .entries
        .values()
        .map(|entry| detect_single_entry(entry, catalog, runtime_kind, &effective_env))
        .collect()
}

fn detect_single_entry(
    entry: &AgentCatalogEntry,
    catalog: &AgentCatalog,
    runtime_kind: RuntimeKind,
    env: &ResolverEnv,
) -> (DetectedAgent, AcpResolution) {
    let resolution = resolve_acp_entrypoint(entry, &catalog.acp, runtime_kind, env);
    let container = is_container_runtime(runtime_kind);
    let cli_installed = !container && resolve_cli_binary(entry, &catalog.acp, env).is_some();
    let is_terminal_entry = entry.transport == AgentTransport::AGENT_TRANSPORT_TERMINAL;
    let pty_available = !is_terminal_entry && cli_installed;

    let (acp_available, acp_command, resolution_source, runner_available, install_hint) =
        match &resolution {
            AcpResolution::Resolved(ep) => {
                let display_cmd = match ep.source {
                    ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH => {
                        if let Some(native) = &entry.native_acp_command {
                            native.join(" ")
                        } else if entry.provider == AgentProvider::AGENT_PROVIDER_CURSOR
                            || entry.provider_id == "cursor"
                        {
                            "cursor-agent acp".to_owned()
                        } else {
                            ep.argv.join(" ")
                        }
                    }
                    ResolutionSource::RESOLUTION_SOURCE_DIRECT_CLI => match ep.flavor {
                        soramux_core::agent::AcpTransportFlavor::CodexAppServer => {
                            format!("{} app-server --listen stdio://", ep.argv[0])
                        }
                        soramux_core::agent::AcpTransportFlavor::ClaudeStreamJson => {
                            format!("{} (stream-json)", ep.argv[0])
                        }
                        soramux_core::agent::AcpTransportFlavor::NativeAcp => ep.argv.join(" "),
                    },
                    _ => ep.argv.join(" "),
                };
                let runner_avail = !container
                    && (ep.source == ResolutionSource::RESOLUTION_SOURCE_RUNNER
                        || is_runner_available(entry, &catalog.acp, env));
                let hint = if ep.source == ResolutionSource::RESOLUTION_SOURCE_RUNNER {
                    format!(
                        "Install {} via InstallAgentAdapter for offline startup and capability probing",
                        ep.adapter_identity
                    )
                } else {
                    String::new()
                };
                (true, display_cmd, ep.source, runner_avail, hint)
            }
            AcpResolution::Unavailable {
                install_hint,
                runner_available,
            } => (
                false,
                String::new(),
                ResolutionSource::RESOLUTION_SOURCE_UNAVAILABLE,
                *runner_available,
                install_hint.clone(),
            ),
        };

    let registry_version = match &resolution {
        AcpResolution::Resolved(ep)
            if ep.source == ResolutionSource::RESOLUTION_SOURCE_REGISTRY_CACHE =>
        {
            entry
                .installed_adapter
                .as_ref()
                .map_or_else(String::new, |r| r.version.clone())
        }
        _ => entry
            .adapter_version_pin
            .clone()
            .or_else(|| entry.installed_adapter.as_ref().map(|r| r.version.clone()))
            .unwrap_or_default(),
    };

    // Milestone 2 default_transport semantics (ADR 0010 §5.1, §5.2):
    // - Terminal-transport custom entries -> TERMINAL.
    // - Agent entries -> ACP when resolvable; PTY only when `allow_pty_fallback = true` and a
    //   TUI exists; otherwise UNSPECIFIED.
    let default_transport = if is_terminal_entry {
        AgentTransport::AGENT_TRANSPORT_TERMINAL
    } else if acp_available {
        AgentTransport::AGENT_TRANSPORT_ACP
    } else if catalog.acp.allow_pty_fallback && pty_available {
        AgentTransport::AGENT_TRANSPORT_PTY
    } else {
        AgentTransport::AGENT_TRANSPORT_UNSPECIFIED
    };

    let detected = DetectedAgent {
        provider: entry.provider.into(),
        acp_available,
        pty_available,
        acp_command,
        version: String::new(),
        provider_id: entry.provider_id.clone(),
        resolution_source: resolution_source.into(),
        cli_installed,
        runner_available,
        install_hint,
        registry_version,
        display_name: entry.display_name.clone(),
        default_transport: default_transport.into(),
        ..Default::default()
    };
    (detected, resolution)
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
    #[tokio::test]
    async fn spawn_agent_terminal_transport_opens_pty() {
        let tmp = tempfile::tempdir().unwrap();
        let driver = HostDriver::new();
        let mut s = spec(&["sh", "-c", "printf terminal-ok"], tmp.path());
        s.transport = AgentTransport::AGENT_TRANSPORT_TERMINAL;
        let proc = driver.spawn_agent(s).await.unwrap();
        let HostProcess::Pty(mut pty) = proc else {
            panic!("expected HostProcess::Pty for AGENT_TRANSPORT_TERMINAL");
        };
        let mut buf = [0u8; 256];
        let mut out = Vec::new();
        loop {
            let n = pty.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert!(
            String::from_utf8_lossy(&out).contains("terminal-ok"),
            "unexpected PTY output: {:?}",
            String::from_utf8_lossy(&out)
        );
        assert_eq!(pty.wait().await.unwrap(), 0);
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
        let by = |p: AgentProvider| {
            detected
                .iter()
                .find(|d| d.provider.as_known() == Some(p))
                .unwrap()
                .clone()
        };
        let agy = by(P::AGENT_PROVIDER_ANTIGRAVITY);
        assert!(agy.acp_available && agy.pty_available);
        assert_eq!(agy.acp_command, "agy acp");
        assert_eq!(agy.provider_id, "antigravity");
        assert_eq!(
            agy.resolution_source.as_known(),
            Some(ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH)
        );
        assert!(agy.cli_installed);
        assert!(!agy.runner_available);
        assert_eq!(agy.display_name, "Antigravity");
        assert_eq!(
            agy.default_transport.as_known(),
            Some(AgentTransport::AGENT_TRANSPORT_ACP)
        );

        let claude = by(P::AGENT_PROVIDER_CLAUDE_CODE);
        assert!(claude.acp_available && claude.pty_available);
        assert!(claude.acp_command.ends_with(" (stream-json)"));
        assert_eq!(claude.provider_id, "claude_code");
        assert_eq!(
            claude.resolution_source.as_known(),
            Some(ResolutionSource::RESOLUTION_SOURCE_DIRECT_CLI)
        );
        assert!(claude.cli_installed);
        assert!(!claude.runner_available);
        assert_eq!(claude.install_hint, "");
        assert_eq!(
            claude.registry_version,
            soramux_core::agent::PINNED_CLAUDE_ADAPTER_VERSION
        );
        assert_eq!(claude.display_name, "Claude Code");
        assert_eq!(
            claude.default_transport.as_known(),
            Some(AgentTransport::AGENT_TRANSPORT_ACP)
        );

        let codex = by(P::AGENT_PROVIDER_CODEX);
        assert!(!codex.acp_available && !codex.pty_available);
        assert_eq!(codex.provider_id, "codex");
        assert!(!codex.cli_installed);
        assert_eq!(
            codex.default_transport.as_known(),
            Some(AgentTransport::AGENT_TRANSPORT_UNSPECIFIED)
        );

        let cursor = by(P::AGENT_PROVIDER_CURSOR);
        assert!(cursor.pty_available);
        assert!(!cursor.acp_available);
        assert_eq!(cursor.provider_id, "cursor");
        assert_eq!(
            cursor.default_transport.as_known(),
            Some(AgentTransport::AGENT_TRANSPORT_UNSPECIFIED)
        );
    }

    #[cfg(unix)]
    #[test]
    fn catalog_detection_fills_fields_6_to_13_and_milestone2_default_transport() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let marker = tmp.path().join("must-not-spawn");

        for name in ["opencode", "node", "npx", "cursor-agent"] {
            let p = bin_dir.join(name);
            // Script would create `marker` if executed; stat-only detection must never run it.
            std::fs::write(&p, format!("#!/bin/sh\ntouch \"{}\"\n", marker.display())).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let catalog = catalog_with_custom_entries();
        let env = ResolverEnv::with_path(bin_dir.as_os_str(), None, data_dir);
        let detected = detect_agents_with_catalog(&catalog, RuntimeKind::RUNTIME_KIND_HOST, &env);
        assert!(!marker.exists(), "detect_agents must never spawn binaries");

        let by_id = |id: &str| {
            detected
                .iter()
                .find(|d| d.provider_id == id)
                .unwrap_or_else(|| panic!("missing `{id}`"))
                .clone()
        };

        let opencode = by_id("opencode");
        assert!(opencode.acp_available);
        assert_eq!(opencode.acp_command, "opencode acp");
        assert_eq!(
            opencode.resolution_source.as_known(),
            Some(ResolutionSource::RESOLUTION_SOURCE_NATIVE_PATH)
        );
        assert_eq!(
            opencode.default_transport.as_known(),
            Some(AgentTransport::AGENT_TRANSPORT_ACP)
        );

        let claude = by_id("claude_code");
        assert!(claude.acp_available && !claude.cli_installed && claude.runner_available);
        assert_eq!(
            claude.resolution_source.as_known(),
            Some(ResolutionSource::RESOLUTION_SOURCE_RUNNER)
        );
        assert_ne!(claude.install_hint, "");
        assert_eq!(
            claude.registry_version,
            soramux_core::agent::PINNED_CLAUDE_ADAPTER_VERSION
        );
        assert_eq!(
            claude.default_transport.as_known(),
            Some(AgentTransport::AGENT_TRANSPORT_ACP)
        );

        let custom_acp = by_id("custom:my-acp");
        assert!(custom_acp.acp_available);
        assert_eq!(custom_acp.display_name, "My Custom ACP");
        assert_eq!(
            custom_acp.resolution_source.as_known(),
            Some(ResolutionSource::RESOLUTION_SOURCE_USER_OVERRIDE)
        );
        assert_eq!(
            custom_acp.default_transport.as_known(),
            Some(AgentTransport::AGENT_TRANSPORT_ACP)
        );

        let custom_shell = by_id("custom:my-shell");
        assert!(!custom_shell.acp_available && !custom_shell.pty_available);
        assert_eq!(custom_shell.display_name, "My Custom Shell");
        assert_eq!(
            custom_shell.resolution_source.as_known(),
            Some(ResolutionSource::RESOLUTION_SOURCE_UNAVAILABLE)
        );
        assert_eq!(
            custom_shell.default_transport.as_known(),
            Some(AgentTransport::AGENT_TRANSPORT_TERMINAL)
        );

        // Milestone 2 default (`allow_pty_fallback = false`): Cursor with unverified ACP reports
        // UNSPECIFIED; opting into `allow_pty_fallback = true` reports PTY.
        let cursor_m2 = by_id("cursor");
        assert!(!cursor_m2.acp_available && cursor_m2.cli_installed);
        assert_eq!(
            cursor_m2.default_transport.as_known(),
            Some(AgentTransport::AGENT_TRANSPORT_UNSPECIFIED)
        );

        let mut pty_fallback_catalog = catalog;
        pty_fallback_catalog.acp.allow_pty_fallback = true;
        let detected_with_pty =
            detect_agents_with_catalog(&pty_fallback_catalog, RuntimeKind::RUNTIME_KIND_HOST, &env);
        let cursor_pty = detected_with_pty
            .iter()
            .find(|d| d.provider_id == "cursor")
            .unwrap();
        assert!(!cursor_pty.acp_available && cursor_pty.cli_installed);
        assert_eq!(
            cursor_pty.default_transport.as_known(),
            Some(AgentTransport::AGENT_TRANSPORT_PTY)
        );
    }

    #[cfg(unix)]
    fn catalog_with_custom_entries() -> AgentCatalog {
        let mut catalog = AgentCatalog::builtin_default();
        catalog.entries.insert(
            "custom:my-acp".to_owned(),
            AgentCatalogEntry {
                provider_id: "custom:my-acp".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                display_name: "My Custom ACP".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_ACP,
                native_acp_command: None,
                tui_command: None,
                override_command: Some(vec!["/opt/my-acp".to_owned(), "--acp".to_owned()]),
                container_acp_command: None,
                override_env: BTreeMap::new(),
                config_dir_env: Some("MY_ACP_HOME".to_owned()),
                adapter_package: None,
                adapter_version_pin: None,
                use_host_codex_binary: false,
                direct_cli_flavor: None,
                direct_cli_enabled: false,
                installed_adapter: None,
                from_config_file: true,
            },
        );
        catalog.entries.insert(
            "custom:my-shell".to_owned(),
            AgentCatalogEntry {
                provider_id: "custom:my-shell".to_owned(),
                provider: AgentProvider::AGENT_PROVIDER_CUSTOM,
                display_name: "My Custom Shell".to_owned(),
                transport: AgentTransport::AGENT_TRANSPORT_TERMINAL,
                native_acp_command: None,
                tui_command: Some(vec!["/bin/sh".to_owned()]),
                override_command: Some(vec!["/bin/sh".to_owned()]),
                container_acp_command: None,
                override_env: BTreeMap::new(),
                config_dir_env: None,
                adapter_package: None,
                adapter_version_pin: None,
                use_host_codex_binary: false,
                direct_cli_flavor: None,
                direct_cli_enabled: false,
                installed_adapter: None,
                from_config_file: false,
            },
        );
        catalog
    }
}
