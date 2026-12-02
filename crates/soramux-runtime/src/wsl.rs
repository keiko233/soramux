//! `WslDriver`: runs agents inside Windows 11's WSL2 Linux environment
//! (docs/SPEC.md §2.4, docs/architecture/runtime-isolation.md).
//!
//! The Windows host stays outside the isolation boundary; every agent and helper is launched
//! through `wsl.exe`. This module separates the cross-platform-testable pieces from the Windows
//! process custody:
//!
//! - **Path translation** ([`windows_to_wsl_path`]): drive-letter paths become `/mnt/<letter>/…`
//!   (the drive letter is lower-cased), `/mnt` and `/` are rejected as host mounts, and
//!   `\\?\C:\…` verbatim prefixes are handled. Relative and malformed paths are errors.
//! - **argv/env builder** ([`build_wsl_argv`]): `wsl.exe [-d <distro>] --cd <cwd> -- env -i
//!   K=V … <argv…>`. The Linux environment is explicit, so the Windows ambient provider
//!   credentials and `PATH` are never inherited.
//! - **Driver** ([`WslDriver`]): `prepare_env` checks Windows/WSL availability and translates
//!   the worktree; `spawn_agent` runs a pipe helper or a WSL PTY bridge; `exec_helper` runs in
//!   the same distro; `teardown` kills the bridge and waits for it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use soramux_core::proto::AgentTransport;
use soramux_core::runtime::{HelperOutput, PtySize, RuntimeDriver, SpawnSpec};

use crate::RuntimeError;
use crate::host::{PipedProcess, exit_code, kill_and_reap, read_capped};
use crate::pty::PtyHandle;

/// Default WSL launcher binary on Windows.
pub const WSL_CLI: &str = "wsl.exe";
/// `wslc` is accepted as an explicit alternative CLI.
pub const WSLC_CLI: &str = "wslc";
/// How long detection waits for `wsl.exe --status`.
const DETECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a helper may run before it is killed.
const HELPER_TIMEOUT: Duration = Duration::from_secs(10);

/// Converts an absolute Windows path into its WSL `/mnt/<drive>/…` form.
///
/// - `C:\Users\alice\repo` → `/mnt/c/Users/alice/repo`
/// - `\\?\C:\Users\alice\repo` → `/mnt/c/Users/alice/repo` (verbatim prefix stripped)
/// - `/mnt/c/...` and `/...` are rejected as Windows host paths.
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] for relative, malformed, parent/current-dir, `/mnt` or `/`
/// paths.
pub fn windows_to_wsl_path(path: &str) -> Result<String, RuntimeError> {
    let path = path.trim();
    let reject = |why: &str| {
        RuntimeError::InvalidSpec(format!(
            "Windows path `{path}` cannot be mapped into WSL: {why}"
        ))
    };
    if path.is_empty() {
        return Err(reject("empty path"));
    }
    if path.starts_with('/') {
        return Err(reject(
            "it is already a POSIX path, not a Windows host path",
        ));
    }
    // `std::path` parses by the host OS, so this stays string-based to work on every target.
    let raw = path
        .strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix("//?/"))
        .unwrap_or(path);
    if raw.starts_with("\\\\") || raw.starts_with("//") {
        return Err(reject("UNC paths are not supported"));
    }
    let bytes = raw.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return Err(reject("expected a drive letter such as `C:`"));
    }
    let drive = (bytes[0] as char).to_ascii_lowercase();
    let tail = &raw[2..];
    if !tail.is_empty() && !tail.starts_with('\\') && !tail.starts_with('/') {
        return Err(reject("expected `\\` after the drive letter"));
    }
    let mut rest = Vec::new();
    for part in tail.split(['\\', '/']) {
        if part.is_empty() {
            continue;
        }
        if part == "." || part == ".." {
            return Err(reject("components `.` and `..` are not allowed"));
        }
        if part.chars().any(char::is_control) {
            return Err(reject("components contain control characters"));
        }
        rest.push(part);
    }
    if rest.is_empty() {
        return Ok(format!("/mnt/{drive}"));
    }
    Ok(format!("/mnt/{drive}/{}", rest.join("/")))
}

/// Converts a WSL `/mnt/<drive>/…` path back to a Windows path (`C:\…`).
///
/// Used to map helper output and mounts when the daemon needs the host-side spelling.
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] if `path` is not under `/mnt/<drive>/`.
pub fn wsl_to_windows_path(path: &str) -> Result<String, RuntimeError> {
    let path = path.trim();
    if path == "/" {
        return Err(RuntimeError::InvalidSpec(
            "`/` has no Windows drive equivalent".to_owned(),
        ));
    }
    let rest = path
        .strip_prefix("/mnt/")
        .ok_or_else(|| RuntimeError::InvalidSpec(format!("`{path}` is not under /mnt")))?;
    let (drive, tail) = match rest.split_once('/') {
        Some((drive, tail)) => (drive, tail),
        None => (rest, ""),
    };
    if drive.len() != 1 || !drive.as_bytes()[0].is_ascii_alphabetic() {
        return Err(RuntimeError::InvalidSpec(format!(
            "`{path}` has no single-letter WSL drive"
        )));
    }
    let letter = drive.to_ascii_uppercase();
    if tail.is_empty() {
        return Ok(format!("{letter}:"));
    }
    Ok(format!("{letter}:\\{}", tail.replace('/', "\\")))
}

/// WSL launch settings. Pure data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslConfig {
    /// Distribution name (`None`: WSL default).
    pub distro: Option<String>,
    /// Launcher (`wsl.exe` or `wslc`).
    pub cli: String,
}

impl Default for WslConfig {
    fn default() -> Self {
        Self {
            distro: None,
            cli: WSL_CLI.to_owned(),
        }
    }
}

impl WslConfig {
    /// Validates the distro name and CLI.
    ///
    /// # Errors
    /// [`RuntimeError::InvalidSpec`] for a distro containing whitespace/control characters or
    /// a CLI that is neither `wsl.exe` nor `wslc`.
    pub fn validate(&self) -> Result<(), RuntimeError> {
        if let Some(distro) = &self.distro
            && (distro.is_empty() || distro.chars().any(|c| c.is_control() || c.is_whitespace()))
        {
            return Err(RuntimeError::InvalidSpec(format!(
                "WSL distro `{distro}` is invalid"
            )));
        }
        if self.cli != WSL_CLI && self.cli != WSLC_CLI {
            return Err(RuntimeError::InvalidSpec(format!(
                "unsupported WSL launcher `{}` (expected `{WSL_CLI}` or `{WSLC_CLI}`)",
                self.cli
            )));
        }
        Ok(())
    }
}

/// Builds the `wsl.exe` argv for one command.
///
/// Shape: `wsl.exe [-d <distro>] --cd <wsl_cwd> -- env -i K=V … <argv…>`.
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] for an empty argv, a non-Linux cwd, or invalid env keys.
pub fn build_wsl_argv(
    config: &WslConfig,
    cwd: &str,
    env: &BTreeMap<String, String>,
    argv: &[String],
) -> Result<Vec<String>, RuntimeError> {
    config.validate()?;
    if argv.first().is_none_or(String::is_empty) {
        return Err(RuntimeError::InvalidSpec(
            "argv must contain a non-empty program".to_owned(),
        ));
    }
    if !cwd.starts_with('/') || cwd.contains('\0') {
        return Err(RuntimeError::InvalidSpec(format!(
            "WSL cwd `{cwd}` must be an absolute Linux path"
        )));
    }
    for (key, value) in env {
        if key.is_empty() || key.contains('=') || key.contains('\0') {
            return Err(RuntimeError::InvalidSpec(format!(
                "environment key `{key}` is invalid"
            )));
        }
        if value.contains('\0') {
            return Err(RuntimeError::InvalidSpec(format!(
                "environment value for `{key}` contains NUL"
            )));
        }
    }

    let mut out = vec![config.cli.clone()];
    if let Some(distro) = &config.distro {
        out.extend(["-d".to_owned(), distro.clone()]);
    }
    out.extend(["--cd".to_owned(), cwd.to_owned(), "--".to_owned()]);
    out.extend(["env".to_owned(), "-i".to_owned()]);
    for (key, value) in env {
        out.push(format!("{key}={value}"));
    }
    out.extend(argv.iter().cloned());
    Ok(out)
}

/// Builds the `wsl.exe` argv for an interactive shell in `distro` at `windows_cwd` (translated to
/// `/mnt/<drive>/…`, ADR 0010 §5.3.3).
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] if `distro`, `windows_cwd`, `env`, or `argv` is invalid.
pub fn build_wsl_interactive_argv(
    distro: Option<&str>,
    windows_cwd: &Path,
    env: &BTreeMap<String, String>,
    argv: &[String],
) -> Result<Vec<String>, RuntimeError> {
    let config = WslConfig {
        distro: distro.map(str::to_owned),
        cli: WSL_CLI.to_owned(),
    };
    let wsl_cwd = windows_to_wsl_path(&windows_cwd.to_string_lossy())?;
    build_wsl_argv(&config, &wsl_cwd, env, argv)
}

/// Spawns an interactive shell inside WSL2 via a native Windows PTY bridge.
pub(crate) fn spawn_interactive_exec(
    distro: Option<&str>,
    argv: &[String],
    env: &BTreeMap<String, String>,
    windows_cwd: &Path,
    size: PtySize,
) -> Result<PtyHandle, RuntimeError> {
    spawn_interactive_exec_on(
        distro,
        argv,
        env,
        windows_cwd,
        size,
        cfg!(target_os = "windows"),
    )
}

fn spawn_interactive_exec_on(
    distro: Option<&str>,
    argv: &[String],
    env: &BTreeMap<String, String>,
    windows_cwd: &Path,
    size: PtySize,
    windows: bool,
) -> Result<PtyHandle, RuntimeError> {
    if !windows {
        return Err(RuntimeError::Precondition(
            "WSL sessions require Windows 11 with WSL2 enabled".to_owned(),
        ));
    }
    if size.cols == 0 || size.rows == 0 {
        return Err(RuntimeError::InvalidSpec(format!(
            "pty size must be non-zero, got {}x{}",
            size.cols, size.rows
        )));
    }
    let wsl_argv = build_wsl_interactive_argv(distro, windows_cwd, env, argv)?;
    let pty_spec = SpawnSpec {
        argv: wsl_argv,
        cwd: windows_cwd.to_path_buf(),
        env: windows_env(),
        transport: AgentTransport::AGENT_TRANSPORT_PTY,
        pty_size: (size.cols, size.rows),
    };
    PtyHandle::spawn(&pty_spec)
}

/// Builds the `wsl.exe --status` availability probe argv.
#[must_use]
pub fn build_wsl_status_argv(config: &WslConfig) -> Vec<String> {
    let mut out = vec![config.cli.clone()];
    if let Some(distro) = &config.distro {
        out.extend(["-d".to_owned(), distro.clone()]);
    }
    out.push("--status".to_owned());
    out
}

/// Handle to a process started by [`WslDriver`].
#[derive(Debug)]
pub enum WslProcess {
    /// ACP agent over piped stdio.
    Acp(PipedProcess),
    /// TUI agent through a WSL PTY bridge.
    Pty(PtyHandle),
    /// Helper command.
    Helper(PipedProcess),
}

/// WSL driver for one session.
#[derive(Debug, Clone)]
pub struct WslDriver {
    config: WslConfig,
    windows_cwd: PathBuf,
    wsl_cwd: String,
}

impl WslDriver {
    /// Creates a driver that translates `windows_cwd` into WSL.
    ///
    /// # Errors
    /// [`RuntimeError::InvalidSpec`] for an invalid config or non-Windows path.
    pub fn new(config: WslConfig, windows_cwd: impl AsRef<Path>) -> Result<Self, RuntimeError> {
        config.validate()?;
        let windows_cwd = windows_cwd.as_ref().to_path_buf();
        let wsl_cwd = windows_to_wsl_path(&windows_cwd.to_string_lossy())?;
        Ok(Self {
            config,
            windows_cwd,
            wsl_cwd,
        })
    }

    /// Driver configuration.
    #[must_use]
    pub const fn config(&self) -> &WslConfig {
        &self.config
    }

    /// WSL working-directory translation.
    #[must_use]
    pub fn wsl_cwd(&self) -> &str {
        &self.wsl_cwd
    }

    /// Original Windows working directory.
    #[must_use]
    pub fn windows_cwd(&self) -> &Path {
        &self.windows_cwd
    }

    /// Maps an absolute Windows path into the WSL distribution (`C:\…` → `/mnt/c/…`).
    ///
    /// # Errors
    /// [`RuntimeError::InvalidSpec`] if the path cannot be represented in WSL.
    pub fn container_path(&self, host: &Path) -> Result<String, RuntimeError> {
        if host.as_os_str().is_empty() {
            return Ok(self.wsl_cwd.clone());
        }
        windows_to_wsl_path(&host.to_string_lossy())
    }

    /// Detects WSL on Windows: `None` off Windows or when `wsl.exe --status` fails.
    pub async fn detect() -> Option<Self> {
        Self::detect_with(
            &WslConfig::default(),
            DETECT_TIMEOUT,
            cfg!(target_os = "windows"),
        )
        .await
    }

    /// Testable detection with an explicit config, timeout and host-platform flag.
    pub async fn detect_with(config: &WslConfig, timeout: Duration, windows: bool) -> Option<Self> {
        if !windows || config.validate().is_err() {
            return None;
        }
        let argv = build_wsl_status_argv(config);
        let status = tokio::time::timeout(
            timeout,
            Command::new(&argv[0])
                .args(&argv[1..])
                .env_clear()
                .envs(windows_env())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await;
        match status {
            Ok(Ok(status)) if status.success() => Some(Self {
                config: config.clone(),
                windows_cwd: PathBuf::new(),
                wsl_cwd: "/".to_owned(),
            }),
            _ => None,
        }
    }

    fn spawn_piped(
        config: &WslConfig,
        cwd: &str,
        env: &BTreeMap<String, String>,
        argv: &[String],
    ) -> Result<PipedProcess, RuntimeError> {
        let wsl_argv = build_wsl_argv(config, cwd, env, argv)?;
        let (program, arguments) = wsl_argv
            .split_first()
            .ok_or_else(|| RuntimeError::InvalidSpec("WSL argv is empty".to_owned()))?;
        let mut child = Command::new(program)
            .args(arguments)
            .env_clear()
            .envs(windows_env())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    RuntimeError::Precondition(
                        "`wsl.exe` was not found; WSL2 is not installed".to_owned(),
                    )
                } else {
                    RuntimeError::io(format!("spawn `{}`", wsl_argv.join(" ")), e)
                }
            })?;
        Ok(PipedProcess {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            child,
        })
    }
}

/// Environment passed to the Windows `wsl.exe` process itself. The Linux environment is
/// constructed separately from `SpawnSpec::env` through `env -i`.
fn windows_env() -> BTreeMap<String, String> {
    ["PATH", "SYSTEMROOT", "COMSPEC", "PATHEXT", "WINDIR"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
        .collect()
}

impl RuntimeDriver for WslDriver {
    type Process = WslProcess;
    type Error = RuntimeError;

    async fn prepare_env(&self, spec: &SpawnSpec) -> Result<(), RuntimeError> {
        self.prepare_env_on(spec, cfg!(target_os = "windows")).await
    }

    async fn spawn_agent(&self, spec: SpawnSpec) -> Result<WslProcess, RuntimeError> {
        self.spawn_agent_on(spec, cfg!(target_os = "windows")).await
    }

    async fn exec_helper(&self, spec: SpawnSpec) -> Result<WslProcess, RuntimeError> {
        self.exec_helper_on(spec, cfg!(target_os = "windows")).await
    }

    async fn teardown(&self, process: WslProcess) -> Result<(), RuntimeError> {
        match process {
            WslProcess::Acp(mut p) | WslProcess::Helper(mut p) => {
                if let Some(mut stdin) = p.stdin.take() {
                    use tokio::io::AsyncWriteExt as _;
                    let _ = stdin.shutdown().await;
                }
                kill_and_reap(&mut p.child).await
            }
            WslProcess::Pty(mut pty) => pty.kill().await,
        }
    }
}

impl WslDriver {
    async fn prepare_env_on(&self, spec: &SpawnSpec, windows: bool) -> Result<(), RuntimeError> {
        if !windows {
            return Err(RuntimeError::Precondition(
                "WSL sessions require Windows 11 with WSL2 enabled".to_owned(),
            ));
        }
        self.config.validate()?;
        if spec.argv.first().is_none_or(String::is_empty) {
            return Err(RuntimeError::InvalidSpec(
                "argv must contain a non-empty program".to_owned(),
            ));
        }
        match tokio::fs::metadata(&self.windows_cwd).await {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(RuntimeError::InvalidSpec(format!(
                    "cwd `{}` is not a directory",
                    self.windows_cwd.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(RuntimeError::NotFound(self.windows_cwd.clone()));
            }
            Err(error) => {
                return Err(RuntimeError::io(
                    format!("stat cwd `{}`", self.windows_cwd.display()),
                    error,
                ));
            }
        }
        build_wsl_argv(&self.config, &self.wsl_cwd, &spec.env, &spec.argv)?;
        let probe = build_wsl_status_argv(&self.config);
        let status = tokio::time::timeout(
            DETECT_TIMEOUT,
            Command::new(&probe[0])
                .args(&probe[1..])
                .env_clear()
                .envs(windows_env())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await;
        match status {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(RuntimeError::Precondition(
                    "`wsl.exe` was not found; WSL2 is not installed".to_owned(),
                ))
            }
            _ => Err(RuntimeError::Precondition(
                "WSL2 is not available (`wsl.exe --status` failed)".to_owned(),
            )),
        }
    }

    async fn spawn_agent_on(
        &self,
        spec: SpawnSpec,
        windows: bool,
    ) -> Result<WslProcess, RuntimeError> {
        self.prepare_env_on(&spec, windows).await?;
        match spec.transport {
            AgentTransport::AGENT_TRANSPORT_ACP => {
                Self::spawn_piped(&self.config, &self.wsl_cwd, &spec.env, &spec.argv)
                    .map(WslProcess::Acp)
            }
            AgentTransport::AGENT_TRANSPORT_PTY => {
                if spec.pty_size.0 == 0 || spec.pty_size.1 == 0 {
                    return Err(RuntimeError::InvalidSpec(format!(
                        "pty size must be non-zero, got {}x{}",
                        spec.pty_size.0, spec.pty_size.1
                    )));
                }
                let wsl_argv = build_wsl_argv(&self.config, &self.wsl_cwd, &spec.env, &spec.argv)?;
                let pty_spec = SpawnSpec {
                    argv: wsl_argv,
                    cwd: self.windows_cwd.clone(),
                    env: windows_env(),
                    transport: AgentTransport::AGENT_TRANSPORT_PTY,
                    pty_size: spec.pty_size,
                };
                PtyHandle::spawn(&pty_spec).map(WslProcess::Pty)
            }
            AgentTransport::AGENT_TRANSPORT_TERMINAL => Err(RuntimeError::Core(
                soramux_core::CoreError::TerminalModeUnsupported,
            )),
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED => Err(RuntimeError::InvalidSpec(
                "transport must be resolved (ACP or PTY) before spawn".to_owned(),
            )),
        }
    }

    async fn exec_helper_on(
        &self,
        spec: SpawnSpec,
        windows: bool,
    ) -> Result<WslProcess, RuntimeError> {
        self.prepare_env_on(&spec, windows).await?;
        let cwd = self.container_path(&spec.cwd)?;
        Self::spawn_piped(&self.config, &cwd, &spec.env, &spec.argv).map(WslProcess::Helper)
    }
}

/// Runs a helper to completion with a deadline and per-stream output cap.
///
/// # Errors
/// [`RuntimeError::Timeout`] if the deadline passes, or spawn/I/O errors.
pub async fn run_helper_bounded(
    driver: &WslDriver,
    spec: SpawnSpec,
    timeout: Duration,
    max_output_bytes: usize,
) -> Result<HelperOutput, RuntimeError> {
    let WslProcess::Helper(mut proc) = driver.exec_helper(spec).await? else {
        return Err(RuntimeError::InvalidSpec(
            "exec_helper returned a non-helper process".to_owned(),
        ));
    };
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
        let (stdout, out_truncated) = out?;
        let (stderr, err_truncated) = err?;
        Ok::<_, RuntimeError>(HelperOutput {
            exit_code: exit_code(status),
            stdout,
            stderr,
            truncated: out_truncated || err_truncated,
        })
    };
    Box::pin(tokio::time::timeout(timeout, run))
        .await
        .map_err(|_| RuntimeError::Timeout(timeout))?
}

/// The default bounded helper timeout.
#[must_use]
pub const fn helper_timeout() -> Duration {
    HELPER_TIMEOUT
}
