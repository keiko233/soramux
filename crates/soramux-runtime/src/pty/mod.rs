//! PTY transport and on-demand interactive operator shells
//! (docs/architecture/runtime-isolation.md, ADR 0010 §5.3).
//!
//! Used for legacy `AGENT_TRANSPORT_PTY` sessions, standalone `AGENT_TRANSPORT_TERMINAL`
//! sessions, and on-demand operator shells ([`spawn_interactive`]). The platform backend is
//! chosen with `#[cfg]` and never leaks into callers: `pty-process` on Unix, `conpty` on
//! Windows. Never `portable-pty = "0.9"` (SPEC §4.2).

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};

use soramux_core::proto::AgentTransport;
use soramux_core::runtime::{PtySize, SpawnSpec};

use crate::RuntimeError;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

/// Opens pseudo-terminals for the PTY transport.
pub trait PtyBackend: Send + Sync {
    /// Spawns `spec.argv` attached to a new PTY of `spec.pty_size`, in `spec.cwd`, with exactly
    /// `spec.env` (the ambient daemon environment is cleared).
    fn open(
        &self,
        spec: &SpawnSpec,
    ) -> impl Future<Output = Result<PtyHandle, RuntimeError>> + Send;
}

/// The platform's native backend (`pty-process` on Unix, `conpty` on Windows).
#[derive(Debug, Clone, Copy, Default)]
pub struct NativePtyBackend;

impl PtyBackend for NativePtyBackend {
    fn open(
        &self,
        spec: &SpawnSpec,
    ) -> impl Future<Output = Result<PtyHandle, RuntimeError>> + Send {
        std::future::ready(PtyHandle::spawn(spec))
    }
}

/// A process attached to a pseudo-terminal. Dropping the handle kills the process.
///
/// Backed either by a native PTY ([`PtyHandle::spawn`]) or by a container TTY created by
/// [`crate::oci::OciDriver`]; callers (e.g. the PTY I/O actor) cannot tell the difference.
#[derive(Debug)]
pub struct PtyHandle {
    inner: Inner,
}

#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "one handle per PTY session; the native variant is the common case (the lint \
              only fires for some targets)"
)]
enum Inner {
    Native(imp::PtyInner),
    Container(Box<crate::oci::OciTty>),
    ContainerExec(Box<crate::oci::OciExecTty>),
}

impl PtyHandle {
    /// Spawns `spec.argv` on a new PTY (see [`PtyBackend::open`]).
    ///
    /// # Errors
    /// [`RuntimeError::InvalidSpec`] for an empty argv or zero size, [`RuntimeError::Pty`] if the
    /// PTY cannot be allocated or the program cannot be started.
    pub fn spawn(spec: &SpawnSpec) -> Result<Self, RuntimeError> {
        let Some((program, args)) = spec.argv.split_first() else {
            return Err(RuntimeError::InvalidSpec("argv is empty".to_owned()));
        };
        let size = PtySize {
            cols: spec.pty_size.0,
            rows: spec.pty_size.1,
        };
        validate_size(size)?;
        let inner = imp::PtyInner::spawn(program, args, spec, size)?;
        Ok(Self {
            inner: Inner::Native(inner),
        })
    }

    /// Wraps an attached container TTY.
    pub(crate) fn from_container(tty: crate::oci::OciTty) -> Self {
        Self {
            inner: Inner::Container(Box::new(tty)),
        }
    }

    /// Wraps an interactive container exec TTY (exit/kill never removes the container).
    pub(crate) fn from_container_exec(tty: crate::oci::OciExecTty) -> Self {
        Self {
            inner: Inner::ContainerExec(Box::new(tty)),
        }
    }

    /// OS process id, if still known (`None` for container TTYs).
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        match &self.inner {
            Inner::Native(p) => p.pid(),
            Inner::Container(_) | Inner::ContainerExec(_) => None,
        }
    }

    /// Reads terminal output into `buf`. Returns `0` at end of stream (the child exited and
    /// the PTY drained).
    ///
    /// # Errors
    /// [`RuntimeError::Io`] on read failure.
    pub async fn read(&mut self, buf: &mut [u8]) -> Result<usize, RuntimeError> {
        match &mut self.inner {
            Inner::Native(p) => p.read(buf).await,
            Inner::Container(c) => c.read(buf).await,
            Inner::ContainerExec(c) => c.read(buf).await,
        }
    }

    /// Writes all of `bytes` to the terminal input.
    ///
    /// # Errors
    /// [`RuntimeError::Io`] on write failure.
    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), RuntimeError> {
        match &mut self.inner {
            Inner::Native(p) => p.write(bytes).await,
            Inner::Container(c) => c.write(bytes).await,
            Inner::ContainerExec(c) => c.write(bytes).await,
        }
    }

    /// Resizes the terminal.
    ///
    /// # Errors
    /// [`RuntimeError::InvalidSpec`] for a zero dimension, [`RuntimeError::Pty`] on failure.
    pub fn resize(&self, size: PtySize) -> Result<(), RuntimeError> {
        validate_size(size)?;
        match &self.inner {
            Inner::Native(p) => p.resize(size),
            Inner::Container(c) => c.resize(size),
            Inner::ContainerExec(c) => c.resize(size),
        }
    }

    /// Returns the exit code if the process has exited (`-1` if killed by a signal).
    ///
    /// # Errors
    /// [`RuntimeError::Io`] if the status cannot be queried.
    pub fn try_wait(&mut self) -> Result<Option<i32>, RuntimeError> {
        match &mut self.inner {
            Inner::Native(p) => p.try_wait(),
            Inner::Container(c) => Ok(c.try_wait()),
            Inner::ContainerExec(c) => Ok(c.try_wait()),
        }
    }

    /// Waits for the process to exit and returns its exit code (`-1` if killed by a signal).
    ///
    /// # Errors
    /// [`RuntimeError::Io`] if waiting fails.
    pub async fn wait(&mut self) -> Result<i32, RuntimeError> {
        match &mut self.inner {
            Inner::Native(p) => p.wait().await,
            Inner::Container(c) => Ok(c.wait().await),
            Inner::ContainerExec(c) => Ok(c.wait().await),
        }
    }

    /// Kills the process (no-op if it already exited) and reaps it. For a container TTY the
    /// container is stopped and force-removed; for an interactive container exec TTY only the
    /// exec stream is closed and the container stays running.
    ///
    /// # Errors
    /// [`RuntimeError::Io`] if the kill signal cannot be delivered.
    pub async fn kill(&mut self) -> Result<(), RuntimeError> {
        match &mut self.inner {
            Inner::Native(p) => p.kill().await,
            Inner::Container(c) => c.kill().await,
            Inner::ContainerExec(c) => c.kill().await,
        }
    }
}

/// Target runtime for an on-demand interactive operator shell (ADR 0010 §5.3.3).
///
/// Lives in `soramux-runtime` (not the core `RuntimeDriver` trait, which cannot name
/// [`PtyHandle`]) and is constructible from hydrated `Session` row fields without an
/// `OciContainerSpec`.
#[derive(Debug, Clone)]
pub enum InteractiveExecTarget {
    /// Local host PTY rooted at `cwd`.
    Host {
        /// Session working directory on the host.
        cwd: PathBuf,
    },
    /// Interactive TTY exec inside a running Podman / Docker container.
    Oci {
        /// Connected OCI engine.
        engine: crate::oci::OciEngine,
        /// Engine container id (`Session.container_id`).
        container_id: String,
    },
    /// Interactive TTY exec inside a running Apple Container microVM.
    Apple {
        /// Apple container name (`Session.container_id`).
        container_name: String,
    },
    /// Interactive shell inside a WSL2 distribution (`None` = default distro).
    Wsl {
        /// Optional WSL distribution name.
        distro: Option<String>,
    },
}

/// Parameters for synthesizing a default interactive shell argv (ADR 0010 §5.3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellSynthesisOptions<'a> {
    /// Value of `$SHELL` (Unix) or `%COMSPEC%` (Windows), if available.
    /// Pass `None` for in-container / WSL targets so host shell paths never leak into the guest.
    pub shell_env: Option<&'a str>,
    /// `true` when launching directly on a Windows host (`%COMSPEC%` / `cmd.exe`, no rc flags).
    pub is_windows: bool,
    /// `true` when the shell carries an `AccountProfile`'s isolated environment and must avoid
    /// sourcing user rc files unless opted in.
    pub profile_bound: bool,
    /// Operator opt-in (`[terminal] source_rc_files = true`) to keep user rc files enabled.
    pub source_rc_files: bool,
}

/// Synthesizes the default interactive shell argv according to ADR 0010 §5.3.4:
///
/// - On Windows hosts: `%COMSPEC%` (or `cmd.exe`), with no rc-skipping flags.
/// - On Unix (host, containers, WSL):
///   - When `profile_bound && !source_rc_files`: `bash --norc --noprofile`, `zsh -f`, or `sh`
///     (preserving `sh`/`dash`/`ash` paths when `$SHELL` names one; falling back to `sh` for
///     other shells such as `fish` or when `$SHELL` is unset).
///   - Otherwise: `$SHELL` if non-empty, else `sh`.
#[must_use]
pub fn synthesize_default_shell(opts: ShellSynthesisOptions<'_>) -> Vec<String> {
    let candidate = opts.shell_env.map(str::trim).filter(|s| !s.is_empty());
    if opts.is_windows {
        return vec![candidate.unwrap_or("cmd.exe").to_owned()];
    }
    if opts.profile_bound && !opts.source_rc_files {
        let Some(shell) = candidate else {
            return vec!["sh".to_owned()];
        };
        let basename = shell.rsplit(['/', '\\']).next().unwrap_or(shell);
        return match basename {
            "bash" => vec![
                shell.to_owned(),
                "--norc".to_owned(),
                "--noprofile".to_owned(),
            ],
            "zsh" => vec![shell.to_owned(), "-f".to_owned()],
            "sh" | "dash" | "ash" => vec![shell.to_owned()],
            _ => vec!["sh".to_owned()],
        };
    }
    vec![candidate.unwrap_or("sh").to_owned()]
}

/// Returns `explicit_command` verbatim (never appending rc-skipping flags) when non-empty, or
/// falls back to [`synthesize_default_shell`] otherwise (ADR 0010 §5.3.4).
#[must_use]
pub fn resolve_shell_argv(
    explicit_command: Option<&[String]>,
    opts: ShellSynthesisOptions<'_>,
) -> Vec<String> {
    if let Some(cmd) = explicit_command
        && cmd.first().is_some_and(|p| !p.is_empty())
    {
        return cmd.to_vec();
    }
    synthesize_default_shell(opts)
}

/// Spawns an interactive shell PTY inside `target` (ADR 0010 §5.3.3).
///
/// - [`InteractiveExecTarget::Host`]: spawns a local PTY (using `cwd` if non-empty, else
///   `target.cwd`).
/// - [`InteractiveExecTarget::Oci`]: runs `create_exec` / `start_exec` with `tty: Some(true)`
///   and `resize_exec`; shell exit or kill never removes the container.
/// - [`InteractiveExecTarget::Apple`]: runs `container exec --tty --interactive` under a host PTY.
/// - [`InteractiveExecTarget::Wsl`]: runs `wsl.exe [-d <distro>] --cd <wsl_cwd>` under a host PTY.
///
/// # Errors
/// [`RuntimeError::InvalidSpec`] for an empty argv or zero size, [`RuntimeError::NotFound`] if a
/// host `cwd` is missing, [`RuntimeError::Precondition`] if a platform runtime or container is
/// unavailable, or PTY/OCI I/O errors.
pub async fn spawn_interactive(
    target: InteractiveExecTarget,
    argv: Vec<String>,
    env: BTreeMap<String, String>,
    cwd: &Path,
    size: PtySize,
) -> Result<PtyHandle, RuntimeError> {
    validate_size(size)?;
    if argv.first().is_none_or(String::is_empty) {
        return Err(RuntimeError::InvalidSpec(
            "argv must contain a non-empty program".to_owned(),
        ));
    }
    match target {
        InteractiveExecTarget::Host { cwd: target_cwd } => {
            let effective_cwd = if cwd.as_os_str().is_empty() {
                target_cwd
            } else {
                cwd.to_path_buf()
            };
            match tokio::fs::metadata(&effective_cwd).await {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return Err(RuntimeError::InvalidSpec(format!(
                        "cwd `{}` is not a directory",
                        effective_cwd.display()
                    )));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(RuntimeError::NotFound(effective_cwd));
                }
                Err(e) => {
                    return Err(RuntimeError::io(
                        format!("stat cwd `{}`", effective_cwd.display()),
                        e,
                    ));
                }
            }
            PtyHandle::spawn(&SpawnSpec {
                argv,
                cwd: effective_cwd,
                env,
                transport: AgentTransport::AGENT_TRANSPORT_PTY,
                pty_size: (size.cols, size.rows),
            })
        }
        InteractiveExecTarget::Oci {
            engine,
            container_id,
        } => {
            let workdir = if cwd.as_os_str().is_empty() {
                crate::oci::CONTAINER_WORKSPACE.to_owned()
            } else {
                cwd.to_string_lossy().into_owned()
            };
            crate::oci::spawn_interactive_exec(&engine, &container_id, &argv, &env, &workdir, size)
                .await
                .map(PtyHandle::from_container_exec)
        }
        InteractiveExecTarget::Apple { container_name } => {
            let workdir = if cwd.as_os_str().is_empty() {
                crate::apple_container::APPLE_CONTAINER_WORKSPACE.to_owned()
            } else {
                cwd.to_string_lossy().into_owned()
            };
            crate::apple_container::spawn_interactive_exec(
                &container_name,
                &argv,
                &env,
                &workdir,
                size,
            )
        }
        InteractiveExecTarget::Wsl { distro } => {
            crate::wsl::spawn_interactive_exec(distro.as_deref(), &argv, &env, cwd, size)
        }
    }
}

fn validate_size(size: PtySize) -> Result<(), RuntimeError> {
    if size.cols == 0 || size.rows == 0 {
        return Err(RuntimeError::InvalidSpec(format!(
            "pty size must be non-zero, got {}x{}",
            size.cols, size.rows
        )));
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use soramux_core::proto::AgentTransport;

    use super::*;

    #[tokio::test]
    async fn shell_roundtrip_resize_and_exit_code() {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = BTreeMap::new();
        env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        env.insert("TERM".to_owned(), "dumb".to_owned());
        env.insert("PS1".to_owned(), String::new());
        let spec = SpawnSpec {
            argv: vec!["/bin/sh".to_owned()],
            cwd: tmp.path().to_path_buf(),
            env,
            transport: AgentTransport::AGENT_TRANSPORT_PTY,
            pty_size: (80, 24),
        };
        let mut pty = NativePtyBackend.open(&spec).await.unwrap();
        assert!(pty.pid().is_some());
        pty.resize(PtySize {
            cols: 100,
            rows: 30,
        })
        .unwrap();
        assert!(pty.resize(PtySize { cols: 0, rows: 30 }).is_err());

        pty.write(b"echo \"size=$(stty size)\"; echo marker-$((40+2)); exit 7\n")
            .await
            .unwrap();

        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        let read_all = async {
            loop {
                let n = pty.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
        };
        tokio::time::timeout(Duration::from_secs(10), read_all)
            .await
            .expect("pty output timed out");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("marker-42"), "{text}");
        assert!(text.contains("size=30 100"), "{text}");

        let code = tokio::time::timeout(Duration::from_secs(10), pty.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(code, 7);
        assert_eq!(pty.try_wait().unwrap(), Some(7));
        pty.kill().await.unwrap();
    }

    #[tokio::test]
    async fn spawn_interactive_host_roundtrip_and_validation() {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = BTreeMap::new();
        env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        env.insert("TERM".to_owned(), "dumb".to_owned());
        env.insert("PS1".to_owned(), String::new());
        let target = InteractiveExecTarget::Host {
            cwd: tmp.path().to_path_buf(),
        };
        let mut pty = spawn_interactive(
            target,
            vec!["/bin/sh".to_owned()],
            env.clone(),
            Path::new(""),
            PtySize { cols: 90, rows: 25 },
        )
        .await
        .unwrap();

        pty.write(b"pwd; echo interactive-ok; exit 3\n")
            .await
            .unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let n = pty.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n]);
            }
        })
        .await
        .expect("interactive output timed out");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("interactive-ok"), "{text}");
        assert_eq!(pty.wait().await.unwrap(), 3);

        // Missing cwd fails with NotFound.
        let err = spawn_interactive(
            InteractiveExecTarget::Host {
                cwd: tmp.path().join("does-not-exist"),
            },
            vec!["/bin/sh".to_owned()],
            env.clone(),
            Path::new(""),
            PtySize::default(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RuntimeError::NotFound(_)), "{err}");

        // Empty argv and zero size fail with InvalidSpec.
        let err = spawn_interactive(
            InteractiveExecTarget::Host {
                cwd: tmp.path().to_path_buf(),
            },
            Vec::new(),
            env.clone(),
            tmp.path(),
            PtySize::default(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RuntimeError::InvalidSpec(_)), "{err}");

        let err = spawn_interactive(
            InteractiveExecTarget::Host {
                cwd: tmp.path().to_path_buf(),
            },
            vec!["/bin/sh".to_owned()],
            env,
            tmp.path(),
            PtySize { cols: 0, rows: 24 },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RuntimeError::InvalidSpec(_)), "{err}");
    }
}

#[cfg(test)]
mod shell_and_target_tests {
    use super::*;

    #[test]
    fn synthesize_shell_profile_bound_skips_rc_files() {
        assert_eq!(
            synthesize_default_shell(ShellSynthesisOptions {
                shell_env: Some("/bin/bash"),
                is_windows: false,
                profile_bound: true,
                source_rc_files: false,
            }),
            vec!["/bin/bash", "--norc", "--noprofile"]
        );
        assert_eq!(
            synthesize_default_shell(ShellSynthesisOptions {
                shell_env: Some("/usr/bin/zsh"),
                is_windows: false,
                profile_bound: true,
                source_rc_files: false,
            }),
            vec!["/usr/bin/zsh", "-f"]
        );
        assert_eq!(
            synthesize_default_shell(ShellSynthesisOptions {
                shell_env: Some("/bin/sh"),
                is_windows: false,
                profile_bound: true,
                source_rc_files: false,
            }),
            vec!["/bin/sh"]
        );
        // Unsupported interactive shell (e.g. fish) falls back to `sh` when profile-bound.
        assert_eq!(
            synthesize_default_shell(ShellSynthesisOptions {
                shell_env: Some("/usr/bin/fish"),
                is_windows: false,
                profile_bound: true,
                source_rc_files: false,
            }),
            vec!["sh"]
        );
        // Unset $SHELL (e.g. in-container) falls back to `sh`.
        assert_eq!(
            synthesize_default_shell(ShellSynthesisOptions {
                shell_env: None,
                is_windows: false,
                profile_bound: true,
                source_rc_files: false,
            }),
            vec!["sh"]
        );
    }

    #[test]
    fn synthesize_shell_respects_source_rc_opt_in_and_profileless() {
        assert_eq!(
            synthesize_default_shell(ShellSynthesisOptions {
                shell_env: Some("/bin/bash"),
                is_windows: false,
                profile_bound: true,
                source_rc_files: true,
            }),
            vec!["/bin/bash"]
        );
        assert_eq!(
            synthesize_default_shell(ShellSynthesisOptions {
                shell_env: Some("/usr/bin/fish"),
                is_windows: false,
                profile_bound: false,
                source_rc_files: false,
            }),
            vec!["/usr/bin/fish"]
        );
        assert_eq!(
            synthesize_default_shell(ShellSynthesisOptions {
                shell_env: None,
                is_windows: false,
                profile_bound: false,
                source_rc_files: false,
            }),
            vec!["sh"]
        );
    }

    #[test]
    fn synthesize_shell_windows_uses_comspec_without_rc_flags() {
        assert_eq!(
            synthesize_default_shell(ShellSynthesisOptions {
                shell_env: Some(r"C:\Windows\System32\cmd.exe"),
                is_windows: true,
                profile_bound: true,
                source_rc_files: false,
            }),
            vec![r"C:\Windows\System32\cmd.exe"]
        );
        assert_eq!(
            synthesize_default_shell(ShellSynthesisOptions {
                shell_env: None,
                is_windows: true,
                profile_bound: true,
                source_rc_files: false,
            }),
            vec!["cmd.exe"]
        );
    }

    #[test]
    fn explicit_command_never_receives_rc_flags() {
        let cmd = vec![
            "/bin/bash".to_owned(),
            "-c".to_owned(),
            "echo hi".to_owned(),
        ];
        assert_eq!(
            resolve_shell_argv(
                Some(&cmd),
                ShellSynthesisOptions {
                    shell_env: Some("/bin/bash"),
                    is_windows: false,
                    profile_bound: true,
                    source_rc_files: false,
                },
            ),
            cmd
        );
        assert_eq!(
            resolve_shell_argv(
                None,
                ShellSynthesisOptions {
                    shell_env: Some("/bin/bash"),
                    is_windows: false,
                    profile_bound: true,
                    source_rc_files: false,
                },
            ),
            vec!["/bin/bash", "--norc", "--noprofile"]
        );
    }

    #[test]
    fn interactive_exec_builders_for_apple_wsl_and_oci() {
        let mut env = BTreeMap::new();
        env.insert("HOME".to_owned(), "/home/agent".to_owned());
        env.insert("TERM".to_owned(), "xterm-256color".to_owned());
        let shell = vec!["sh".to_owned()];

        let apple = crate::apple_container::build_apple_interactive_exec_argv(
            "soramux-sess-1",
            crate::apple_container::APPLE_CONTAINER_WORKSPACE,
            &env,
            &shell,
        )
        .unwrap();
        assert_eq!(
            apple,
            vec![
                "container",
                "exec",
                "--tty",
                "--interactive",
                "--workdir",
                "/workspace",
                "--env",
                "HOME=/home/agent",
                "--env",
                "TERM=xterm-256color",
                "soramux-sess-1",
                "sh",
            ]
        );

        let wsl = crate::wsl::build_wsl_interactive_argv(
            Some("Ubuntu"),
            Path::new(r"C:\Users\alice\repo"),
            &env,
            &shell,
        )
        .unwrap();
        assert_eq!(
            wsl,
            vec![
                "wsl.exe",
                "-d",
                "Ubuntu",
                "--cd",
                "/mnt/c/Users/alice/repo",
                "--",
                "env",
                "-i",
                "HOME=/home/agent",
                "TERM=xterm-256color",
                "sh",
            ]
        );

        assert!(
            crate::oci::validate_interactive_exec_params(
                "cid-123",
                &shell,
                crate::oci::CONTAINER_WORKSPACE,
                PtySize::default(),
            )
            .is_ok()
        );
        assert!(
            crate::oci::validate_interactive_exec_params(
                "",
                &shell,
                crate::oci::CONTAINER_WORKSPACE,
                PtySize::default(),
            )
            .is_err()
        );
        assert!(
            crate::oci::validate_interactive_exec_params(
                "cid-123",
                &shell,
                "relative/path",
                PtySize::default(),
            )
            .is_err()
        );
        assert!(
            crate::oci::validate_interactive_exec_params(
                "cid-123",
                &shell,
                crate::oci::CONTAINER_WORKSPACE,
                PtySize { cols: 0, rows: 24 },
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn non_native_platform_targets_reject_off_platform() {
        let env = BTreeMap::new();
        if !cfg!(target_os = "macos") {
            let err = spawn_interactive(
                InteractiveExecTarget::Apple {
                    container_name: "soramux-test-1".to_owned(),
                },
                vec!["sh".to_owned()],
                env.clone(),
                Path::new("/workspace"),
                PtySize::default(),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, RuntimeError::Precondition(_)), "{err}");
        }
        if !cfg!(target_os = "windows") {
            let err = spawn_interactive(
                InteractiveExecTarget::Wsl { distro: None },
                vec!["sh".to_owned()],
                env,
                Path::new(r"C:\repo"),
                PtySize::default(),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, RuntimeError::Precondition(_)), "{err}");
        }
    }
}
