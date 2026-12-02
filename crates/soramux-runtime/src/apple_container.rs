//! `AppleContainerDriver`: runs agents in Apple `container` microVMs on macOS 26+
//! (docs/SPEC.md §2.4, docs/architecture/runtime-isolation.md).
//!
//! Apple's `container` CLI does not speak the Docker API, so it gets a dedicated driver:
//!
//! - **Pure planning** ([`AppleContainerPlan`], [`AppleMount`], [`build_apple_container_argv`]):
//!   a validated, cross-platform-testable mount plan and argv builder. Mount validation is
//!   delegated to [`crate::oci::build_container_mounts`], so the same strict invariants apply:
//!   no relative or unnormalized host paths, no host home directory, no admin socket, and no
//!   host credential directories.
//! - **Detection** ([`AppleContainerDriver::detect`]): `None` off macOS; on macOS the probe runs
//!   `container --version` with a bounded timeout.
//! - **Driver** ([`AppleContainerDriver`]): ACP agents use the `container run` attached stdio;
//!   PTY agents run the CLI under a native host PTY; helpers run through `container exec` in
//!   the same microVM. Teardown force-deletes the named container.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use soramux_core::proto::AgentTransport;
use soramux_core::runtime::{HelperOutput, PtySize, RuntimeDriver, SpawnSpec};

use crate::RuntimeError;
use crate::host::{PipedProcess, exit_code, kill_and_reap, read_capped};
use crate::oci::{OciMountSpec, build_container_mounts};
use crate::pty::PtyHandle;

/// Container path of the session worktree.
pub const APPLE_CONTAINER_WORKSPACE: &str = "/workspace";
/// Container path of the per-session restricted soramux proxy socket.
pub const APPLE_CONTAINER_AGENT_SOCKET: &str = "/run/soramux/agent.sock";
/// `HOME` of the agent user inside the microVM.
pub const APPLE_CONTAINER_HOME: &str = "/home/agent";
/// Default CLI binary.
pub const APPLE_CONTAINER_CLI: &str = "container";

/// How long detection waits for `container --version`.
const DETECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long image inspection and container deletion may take.
const CLI_TIMEOUT: Duration = Duration::from_secs(10);

/// One bind mount rendered for Apple's `--volume` flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppleMount {
    /// Absolute host path.
    pub host: PathBuf,
    /// Absolute container path.
    pub container: String,
    /// Whether the bind is read-only (Apple appends `:ro`).
    pub read_only: bool,
}

impl AppleMount {
    /// The `--volume` argument, e.g. `/host/path:/workspace`.
    #[must_use]
    pub fn volume(&self) -> String {
        let mut out = format!("{}:{}", self.host.display(), self.container);
        if self.read_only {
            out.push_str(":ro");
        }
        out
    }
}

/// What an Apple container run should execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppleTransport {
    /// ACP over the container's attached stdio.
    Acp,
    /// Interactive TUI on a container TTY.
    Pty,
}

/// Everything needed to build one `container run` invocation. Pure data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppleContainerPlan {
    /// Image reference (must already be present; no pulls).
    pub image: String,
    /// Unique container name.
    pub name: String,
    /// Validated mounts.
    pub mounts: Vec<AppleMount>,
    /// Container working directory and `--workdir`.
    pub workdir: String,
    /// Container environment (`--env K=V`).
    pub env: BTreeMap<String, String>,
    /// ACP (piped stdio) or PTY (container TTY).
    pub transport: AppleTransport,
    /// Agent argv; `argv[0]` is the executable inside the container.
    pub argv: Vec<String>,
}

/// Inputs for [`AppleContainerSpec::build`]. Pure data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppleContainerSpec {
    /// Image reference.
    pub image: String,
    /// Unique container name.
    pub name: String,
    /// The shared, validated OCI mount plan.
    pub mount_spec: OciMountSpec,
}

impl AppleContainerSpec {
    /// Builds the validated mount plan and a driver.
    ///
    /// # Errors
    /// [`RuntimeError::InvalidSpec`] if the image or container name is invalid, or if the
    /// shared mount plan is rejected.
    pub fn build(self) -> Result<AppleContainerDriver, RuntimeError> {
        validate_resource_name("image", &self.image)?;
        validate_resource_name("container", &self.name)?;
        let mounts = build_container_mounts(&self.mount_spec)?
            .into_iter()
            .map(|m| AppleMount {
                host: m.host,
                container: m.container,
                read_only: m.read_only,
            })
            .collect();
        Ok(AppleContainerDriver {
            image: self.image,
            name: self.name,
            mounts,
        })
    }
}

fn validate_resource_name(what: &str, value: &str) -> Result<(), RuntimeError> {
    if value.is_empty() || value.starts_with('-') {
        return Err(RuntimeError::InvalidSpec(format!(
            "Apple container {what} `{value}` is invalid"
        )));
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(RuntimeError::InvalidSpec(format!(
            "Apple container {what} `{value}` contains whitespace or control characters"
        )));
    }
    Ok(())
}

/// Builds the full `container run` argv for one plan.
///
/// Shape: `container run --rm --name <name> --volume <host>:<container>
/// --workdir <dir> --env K=V <image> <argv…>`. PTY adds `--tty` and `--interactive`.
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] for an empty argv, invalid image/name/workdir, a mount with a
/// relative host or container path, or an invalid environment key.
pub fn build_apple_container_argv(plan: &AppleContainerPlan) -> Result<Vec<String>, RuntimeError> {
    if plan.argv.first().is_none_or(String::is_empty) {
        return Err(RuntimeError::InvalidSpec(
            "argv must contain a non-empty program".to_owned(),
        ));
    }
    validate_resource_name("image", &plan.image)?;
    validate_resource_name("container", &plan.name)?;
    if !Path::new(&plan.workdir).is_absolute() {
        return Err(RuntimeError::InvalidSpec(format!(
            "container workdir `{}` must be absolute",
            plan.workdir
        )));
    }
    for mount in &plan.mounts {
        if !mount.host.is_absolute() {
            return Err(RuntimeError::InvalidSpec(format!(
                "volume host path `{}` must be absolute",
                mount.host.display()
            )));
        }
        if !mount.container.starts_with('/') {
            return Err(RuntimeError::InvalidSpec(format!(
                "volume container path `{}` must be absolute",
                mount.container
            )));
        }
    }
    validate_env_keys(&plan.env)?;

    let mut argv = vec!["container".to_owned(), "run".to_owned(), "--rm".to_owned()];
    argv.extend(["--name".to_owned(), plan.name.clone()]);
    for mount in &plan.mounts {
        argv.extend(["--volume".to_owned(), mount.volume()]);
    }
    argv.extend(["--workdir".to_owned(), plan.workdir.clone()]);
    if plan.transport == AppleTransport::Pty {
        argv.extend(["--tty".to_owned(), "--interactive".to_owned()]);
    }
    for (key, value) in &plan.env {
        argv.extend(["--env".to_owned(), format!("{key}={value}")]);
    }
    argv.push(plan.image.clone());
    argv.extend(plan.argv.clone());
    Ok(argv)
}

/// Builds the `container exec` argv for a helper in an existing microVM.
///
/// Shape: `container exec --workdir <dir> --env K=V <name> <argv…>`.
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] for an empty argv/name, a relative workdir, or invalid env
/// keys.
pub fn build_apple_exec_argv(
    name: &str,
    workdir: &str,
    env: &BTreeMap<String, String>,
    argv: &[String],
) -> Result<Vec<String>, RuntimeError> {
    if argv.first().is_none_or(String::is_empty) {
        return Err(RuntimeError::InvalidSpec(
            "argv must contain a non-empty program".to_owned(),
        ));
    }
    validate_resource_name("container", name)?;
    if !Path::new(workdir).is_absolute() {
        return Err(RuntimeError::InvalidSpec(format!(
            "container workdir `{workdir}` must be absolute"
        )));
    }
    validate_env_keys(env)?;

    let mut out = vec!["container".to_owned(), "exec".to_owned()];
    out.extend(["--workdir".to_owned(), workdir.to_owned()]);
    for (key, value) in env {
        out.extend(["--env".to_owned(), format!("{key}={value}")]);
    }
    out.push(name.to_owned());
    out.extend(argv.iter().cloned());
    Ok(out)
}

/// Builds the `container exec --tty --interactive` argv for an operator shell in an existing
/// Apple Container microVM (ADR 0010 §5.3.3).
///
/// Shape: `container exec --tty --interactive --workdir <dir> --env K=V <name> <argv…>`.
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] for an empty argv/name, a relative workdir, or invalid env
/// keys.
pub fn build_apple_interactive_exec_argv(
    name: &str,
    workdir: &str,
    env: &BTreeMap<String, String>,
    argv: &[String],
) -> Result<Vec<String>, RuntimeError> {
    if argv.first().is_none_or(String::is_empty) {
        return Err(RuntimeError::InvalidSpec(
            "argv must contain a non-empty program".to_owned(),
        ));
    }
    validate_resource_name("container", name)?;
    if !Path::new(workdir).is_absolute() {
        return Err(RuntimeError::InvalidSpec(format!(
            "container workdir `{workdir}` must be absolute"
        )));
    }
    validate_env_keys(env)?;

    let mut out = vec![
        "container".to_owned(),
        "exec".to_owned(),
        "--tty".to_owned(),
        "--interactive".to_owned(),
    ];
    out.extend(["--workdir".to_owned(), workdir.to_owned()]);
    for (key, value) in env {
        out.extend(["--env".to_owned(), format!("{key}={value}")]);
    }
    out.push(name.to_owned());
    out.extend(argv.iter().cloned());
    Ok(out)
}

/// Spawns an interactive TTY exec inside an existing Apple Container microVM.
pub(crate) fn spawn_interactive_exec(
    container_name: &str,
    argv: &[String],
    env: &BTreeMap<String, String>,
    workdir: &str,
    size: PtySize,
) -> Result<PtyHandle, RuntimeError> {
    spawn_interactive_exec_on(
        container_name,
        argv,
        env,
        workdir,
        size,
        cfg!(target_os = "macos"),
    )
}

fn spawn_interactive_exec_on(
    container_name: &str,
    argv: &[String],
    env: &BTreeMap<String, String>,
    workdir: &str,
    size: PtySize,
    macos: bool,
) -> Result<PtyHandle, RuntimeError> {
    if !macos {
        return Err(RuntimeError::Precondition(
            "Apple Container sessions require macOS 26 or later on Apple Silicon".to_owned(),
        ));
    }
    if size.cols == 0 || size.rows == 0 {
        return Err(RuntimeError::InvalidSpec(format!(
            "pty size must be non-zero, got {}x{}",
            size.cols, size.rows
        )));
    }
    let command = build_apple_interactive_exec_argv(container_name, workdir, env, argv)?;
    let pty_spec = SpawnSpec {
        argv: command,
        cwd: std::env::temp_dir(),
        env: cli_env(),
        transport: AgentTransport::AGENT_TRANSPORT_PTY,
        pty_size: (size.cols, size.rows),
    };
    PtyHandle::spawn(&pty_spec)
}

fn validate_env_keys(env: &BTreeMap<String, String>) -> Result<(), RuntimeError> {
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
    Ok(())
}

/// Builds the `container delete --force` argv.
#[must_use]
pub fn build_apple_delete_argv(name: &str) -> Vec<String> {
    vec![
        "container".to_owned(),
        "delete".to_owned(),
        "--force".to_owned(),
        name.to_owned(),
    ]
}

/// Builds `container image inspect <image>` (the CLI never pulls).
#[must_use]
pub fn build_apple_image_inspect_argv(image: &str) -> Vec<String> {
    vec![
        "container".to_owned(),
        "image".to_owned(),
        "inspect".to_owned(),
        image.to_owned(),
    ]
}

/// Handle to a container created by [`AppleContainerDriver`].
#[derive(Debug, Clone)]
pub struct AppleContainer {
    name: String,
}

impl AppleContainer {
    /// Container name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Force-deletes this container (`container delete --force <name>`).
    ///
    /// # Errors
    /// [`RuntimeError::Precondition`] when the CLI is missing or refuses the operation.
    pub async fn remove(&self) -> Result<(), RuntimeError> {
        AppleContainerDriver::delete_named(&self.name).await
    }
}

/// Process started by the Apple driver.
#[derive(Debug)]
pub enum AppleContainerProcess {
    /// ACP agent with piped stdio.
    Acp(PipedProcess),
    /// TUI agent on a container TTY (the CLI runs under a native host PTY).
    Pty(PtyHandle),
    /// Helper command (`container exec`).
    Helper(PipedProcess),
}

/// Driver state created for one session.
#[derive(Debug, Clone)]
pub struct AppleContainerDriver {
    image: String,
    name: String,
    mounts: Vec<AppleMount>,
}

impl AppleContainerDriver {
    /// A driver from prevalidated data.
    #[must_use]
    pub fn new(image: impl Into<String>, name: impl Into<String>, mounts: Vec<AppleMount>) -> Self {
        Self {
            image: image.into(),
            name: name.into(),
            mounts,
        }
    }

    /// Constructs from the shared mount planner, validating the plan immediately.
    ///
    /// # Errors
    /// See [`AppleContainerSpec::build`].
    pub fn from_mount_spec(spec: AppleContainerSpec) -> Result<Self, RuntimeError> {
        spec.build()
    }

    /// Detects the Apple CLI on macOS: `None` off macOS or when `container --version` fails.
    pub async fn detect() -> Option<Self> {
        Self::detect_with(
            APPLE_CONTAINER_CLI,
            DETECT_TIMEOUT,
            cfg!(target_os = "macos"),
        )
        .await
    }

    /// Testable detection with an explicit CLI path, timeout and host-platform flag.
    pub async fn detect_with(cli: &str, timeout: Duration, macos: bool) -> Option<Self> {
        if !macos {
            return None;
        }
        let status = tokio::time::timeout(
            timeout,
            Command::new(cli)
                .arg("--version")
                .env_clear()
                .envs(cli_env())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await;
        match status {
            Ok(Ok(status)) if status.success() => Some(Self::new("", "detected", Vec::new())),
            _ => None,
        }
    }

    /// Image reference.
    #[must_use]
    pub fn image(&self) -> &str {
        &self.image
    }

    /// Container name.
    #[must_use]
    pub fn container(&self) -> AppleContainer {
        AppleContainer {
            name: self.name.clone(),
        }
    }

    /// Maps a host path into the Apple container through the validated mount table.
    ///
    /// # Errors
    /// [`RuntimeError::InvalidSpec`] if `host` is outside every non-socket mount.
    pub fn container_path(&self, host: &Path) -> Result<String, RuntimeError> {
        if host.as_os_str().is_empty() {
            return Ok(APPLE_CONTAINER_WORKSPACE.to_owned());
        }
        self.mounts
            .iter()
            .filter(|m| m.container != APPLE_CONTAINER_AGENT_SOCKET)
            .find_map(|m| {
                let rel = host.strip_prefix(&m.host).ok()?;
                let mut out = m.container.trim_end_matches('/').to_owned();
                for part in rel.components() {
                    out.push('/');
                    out.push_str(&part.as_os_str().to_string_lossy());
                }
                Some(out)
            })
            .ok_or_else(|| {
                RuntimeError::InvalidSpec(format!(
                    "`{}` is not mounted into the Apple container",
                    host.display()
                ))
            })
    }

    fn plan(
        &self,
        spec: &SpawnSpec,
        transport: AppleTransport,
    ) -> Result<AppleContainerPlan, RuntimeError> {
        Ok(AppleContainerPlan {
            image: self.image.clone(),
            name: self.name.clone(),
            mounts: self.mounts.clone(),
            workdir: self.container_path(&spec.cwd)?,
            env: spec.env.clone(),
            transport,
            argv: spec.argv.clone(),
        })
    }

    fn spawn_piped(
        argv: &[String],
        env: &BTreeMap<String, String>,
    ) -> Result<PipedProcess, RuntimeError> {
        let (program, arguments) = argv
            .split_first()
            .ok_or_else(|| RuntimeError::InvalidSpec("argv is empty".to_owned()))?;
        let mut child = Command::new(program)
            .args(arguments)
            .env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    RuntimeError::Precondition(
                        "the macOS `container` CLI was not found on PATH".to_owned(),
                    )
                } else {
                    RuntimeError::io(format!("spawn `{}`", argv.join(" ")), e)
                }
            })?;
        Ok(PipedProcess {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            child,
        })
    }

    async fn run_cli(argv: &[String]) -> Result<(), RuntimeError> {
        let (program, arguments) = argv
            .split_first()
            .ok_or_else(|| RuntimeError::InvalidSpec("argv is empty".to_owned()))?;
        if !Path::new(program).is_absolute() && program != APPLE_CONTAINER_CLI {
            return Err(RuntimeError::Precondition(format!(
                "the macOS `container` CLI `{program}` is not configured"
            )));
        }
        let result = tokio::time::timeout(
            CLI_TIMEOUT,
            Command::new(program)
                .args(arguments)
                .env_clear()
                .envs(cli_env())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output(),
        )
        .await;
        match result {
            Ok(Ok(output)) if output.status.success() => Ok(()),
            Ok(Ok(output)) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                Err(RuntimeError::Precondition(format!(
                    "`{}` failed: {}",
                    argv.join(" "),
                    stderr.trim()
                )))
            }
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(RuntimeError::Precondition(
                    "the macOS `container` CLI was not found on PATH".to_owned(),
                ))
            }
            Ok(Err(error)) => Err(RuntimeError::io("run Apple container CLI", error)),
            Err(_) => Err(RuntimeError::Timeout(CLI_TIMEOUT)),
        }
    }

    async fn delete_named(name: &str) -> Result<(), RuntimeError> {
        let argv = build_apple_delete_argv(name);
        let result = tokio::time::timeout(
            CLI_TIMEOUT,
            Command::new(&argv[0])
                .args(&argv[1..])
                .env_clear()
                .envs(cli_env())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output(),
        )
        .await;
        match result {
            Ok(Ok(output)) if output.status.success() => Ok(()),
            Ok(Ok(output)) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                // Teardown is idempotent: an already-gone container is success.
                if stderr.contains("not found") || stderr.contains("does not exist") {
                    Ok(())
                } else {
                    Err(RuntimeError::Precondition(format!(
                        "container delete `{}` failed: {}",
                        name,
                        stderr.trim()
                    )))
                }
            }
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Ok(Err(error)) => Err(RuntimeError::io("delete Apple container", error)),
            Err(_) => Err(RuntimeError::Timeout(CLI_TIMEOUT)),
        }
    }

    async fn delete_container(&self) -> Result<(), RuntimeError> {
        Self::delete_named(&self.name).await
    }
}

/// Environment for the macOS CLI process. The agent's environment is passed with `--env`; it
/// is never the CLI's ambient environment.
fn cli_env() -> BTreeMap<String, String> {
    ["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL", "TERM"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
        .collect()
}

impl RuntimeDriver for AppleContainerDriver {
    type Process = AppleContainerProcess;
    type Error = RuntimeError;

    async fn prepare_env(&self, spec: &SpawnSpec) -> Result<(), RuntimeError> {
        self.prepare_env_on(spec, cfg!(target_os = "macos")).await
    }

    fn spawn_agent(
        &self,
        spec: SpawnSpec,
    ) -> impl Future<Output = Result<AppleContainerProcess, RuntimeError>> + Send {
        self.spawn_agent_on(spec, cfg!(target_os = "macos"))
    }

    fn exec_helper(
        &self,
        spec: SpawnSpec,
    ) -> impl Future<Output = Result<AppleContainerProcess, RuntimeError>> + Send {
        self.exec_helper_on(spec, cfg!(target_os = "macos"))
    }

    async fn teardown(&self, process: AppleContainerProcess) -> Result<(), RuntimeError> {
        match process {
            AppleContainerProcess::Acp(mut p) => {
                if let Some(mut stdin) = p.stdin.take() {
                    use tokio::io::AsyncWriteExt as _;
                    let _ = stdin.shutdown().await;
                }
                let killed = kill_and_reap(&mut p.child).await;
                let deleted = self.delete_container().await;
                killed.and(deleted)
            }
            AppleContainerProcess::Pty(mut pty) => {
                let killed = pty.kill().await;
                let deleted = self.delete_container().await;
                killed.and(deleted)
            }
            AppleContainerProcess::Helper(mut p) => kill_and_reap(&mut p.child).await,
        }
    }
}

impl AppleContainerDriver {
    async fn prepare_env_on(&self, spec: &SpawnSpec, macos: bool) -> Result<(), RuntimeError> {
        if !macos {
            return Err(RuntimeError::Precondition(
                "Apple Container sessions require macOS 26 or later on Apple Silicon".to_owned(),
            ));
        }
        if spec.argv.first().is_none_or(String::is_empty) {
            return Err(RuntimeError::InvalidSpec(
                "argv must contain a non-empty program".to_owned(),
            ));
        }
        validate_resource_name("image", &self.image)?;
        validate_resource_name("container", &self.name)?;
        for mount in &self.mounts {
            if tokio::fs::symlink_metadata(&mount.host).await.is_err() {
                return Err(RuntimeError::NotFound(mount.host.clone()));
            }
        }
        self.plan(spec, AppleTransport::Acp)?;
        let argv = build_apple_image_inspect_argv(&self.image);
        match Self::run_cli(&argv).await {
            Ok(()) => Ok(()),
            Err(RuntimeError::Precondition(error))
                if error.contains("CLI was not found") || error.contains("not configured") =>
            {
                Err(RuntimeError::Precondition(error))
            }
            Err(_) => Err(RuntimeError::Precondition(format!(
                "image `{}` is not present locally in Apple Container; pull it first",
                self.image
            ))),
        }
    }

    async fn spawn_agent_on(
        &self,
        spec: SpawnSpec,
        macos: bool,
    ) -> Result<AppleContainerProcess, RuntimeError> {
        self.prepare_env_on(&spec, macos).await?;
        let transport = match spec.transport {
            AgentTransport::AGENT_TRANSPORT_ACP => AppleTransport::Acp,
            AgentTransport::AGENT_TRANSPORT_PTY => AppleTransport::Pty,
            AgentTransport::AGENT_TRANSPORT_TERMINAL => {
                return Err(RuntimeError::Core(
                    soramux_core::CoreError::TerminalModeUnsupported,
                ));
            }
            AgentTransport::AGENT_TRANSPORT_UNSPECIFIED => {
                return Err(RuntimeError::InvalidSpec(
                    "transport must be resolved (ACP or PTY) before spawn".to_owned(),
                ));
            }
        };
        if transport == AppleTransport::Pty && (spec.pty_size.0 == 0 || spec.pty_size.1 == 0) {
            return Err(RuntimeError::InvalidSpec(format!(
                "pty size must be non-zero, got {}x{}",
                spec.pty_size.0, spec.pty_size.1
            )));
        }
        let plan = self.plan(&spec, transport)?;
        let argv = build_apple_container_argv(&plan)?;
        let spawned = if transport == AppleTransport::Acp {
            Self::spawn_piped(&argv, &cli_env()).map(AppleContainerProcess::Acp)
        } else {
            let pty_spec = SpawnSpec {
                argv,
                cwd: spec.cwd,
                env: cli_env(),
                transport: AgentTransport::AGENT_TRANSPORT_PTY,
                pty_size: spec.pty_size,
            };
            PtyHandle::spawn(&pty_spec).map(AppleContainerProcess::Pty)
        };
        if spawned.is_err() {
            let _ = self.delete_container().await;
        }
        spawned
    }

    #[expect(
        clippy::unused_async_trait_impl,
        clippy::unused_async,
        reason = "keeps the testable path in the same async shape as the RuntimeDriver method"
    )]
    async fn exec_helper_on(
        &self,
        spec: SpawnSpec,
        macos: bool,
    ) -> Result<AppleContainerProcess, RuntimeError> {
        if !macos {
            return Err(RuntimeError::Precondition(
                "Apple Container sessions require macOS 26 or later on Apple Silicon".to_owned(),
            ));
        }
        let SpawnSpec { argv, cwd, env, .. } = spec;
        if argv.first().is_none_or(String::is_empty) {
            return Err(RuntimeError::InvalidSpec(
                "argv must contain a non-empty program".to_owned(),
            ));
        }
        let workdir = self.container_path(&cwd)?;
        let command = build_apple_exec_argv(&self.name, &workdir, &env, &argv)?;
        if !Path::new(&command[0]).is_absolute() && command[0] != APPLE_CONTAINER_CLI {
            return Err(RuntimeError::Precondition(
                "the macOS `container` CLI is not configured".to_owned(),
            ));
        }
        Self::spawn_piped(&command, &cli_env()).map(AppleContainerProcess::Helper)
    }
}

/// Runs a helper to completion with a deadline and per-stream output cap.
///
/// # Errors
/// [`RuntimeError::Timeout`] if the deadline passes, or spawn/CLI/I/O errors.
pub async fn run_helper_bounded(
    driver: &AppleContainerDriver,
    spec: SpawnSpec,
    timeout: Duration,
    max_output_bytes: usize,
) -> Result<HelperOutput, RuntimeError> {
    let AppleContainerProcess::Helper(mut proc) = driver.exec_helper(spec).await? else {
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
