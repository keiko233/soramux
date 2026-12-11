//! ACP `terminal/*` backed by [`HostDriver::exec_helper`], or by the session sandbox
//! ([`crate::acp::HelperExecTarget`]): same sanitized env, cwd confined to the session
//! worktree, output kept in a bounded ring (docs/SPEC.md §6.5).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::sync::watch;

use soramux_core::proto::AgentTransport;
use soramux_core::runtime::{RuntimeDriver as _, SpawnSpec};

use crate::RuntimeError;
use crate::acp::HelperExecTarget;
use crate::fs_sandbox::{resolve_confined_path, spawn_blocking};
use crate::host::{HostDriver, HostProcess};
use crate::oci::OciExecProcess;

/// Default (and maximum) retained output per terminal: 1 MiB.
pub const TERMINAL_OUTPUT_LIMIT: usize = 1024 * 1024;

/// After the process exits, how long to wait for its output pipes to drain.
const DRAIN_GRACE: Duration = Duration::from_secs(1);

/// Exit status of a terminal command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExitInfo {
    pub(crate) exit_code: Option<u32>,
    pub(crate) signal: Option<String>,
}

/// Snapshot returned by `terminal/output`.
#[derive(Debug)]
pub(crate) struct OutputSnapshot {
    pub(crate) output: String,
    pub(crate) truncated: bool,
    pub(crate) exit: Option<ExitInfo>,
}

/// Keeps the most recent `limit` bytes, truncating from the front at a UTF-8 boundary.
#[derive(Debug)]
struct OutputRing {
    buf: Vec<u8>,
    limit: usize,
    truncated: bool,
}

impl OutputRing {
    fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        if self.buf.len() > self.limit {
            let mut cut = self.buf.len() - self.limit;
            // Never start in the middle of a multi-byte character.
            while cut < self.buf.len() && (self.buf[cut] & 0b1100_0000) == 0b1000_0000 {
                cut += 1;
            }
            self.buf.drain(..cut);
            self.truncated = true;
        }
    }
}

#[derive(Debug)]
struct Terminal {
    output: Arc<Mutex<OutputRing>>,
    exit: watch::Receiver<Option<ExitInfo>>,
    kill: watch::Sender<bool>,
}

/// Owns every terminal created by one ACP connection.
#[derive(Debug)]
pub(crate) struct TerminalManager {
    driver: HostDriver,
    sandbox: Option<HelperExecTarget>,
    working_dir: PathBuf,
    env: BTreeMap<String, String>,
    next_id: AtomicU64,
    terminals: Mutex<HashMap<String, Arc<Terminal>>>,
}

fn unknown(id: &str) -> RuntimeError {
    RuntimeError::InvalidSpec(format!("unknown terminal `{id}`"))
}

impl TerminalManager {
    pub(crate) fn new(
        working_dir: PathBuf,
        env: BTreeMap<String, String>,
        sandbox: Option<HelperExecTarget>,
    ) -> Self {
        Self {
            driver: HostDriver::new(),
            sandbox,
            working_dir,
            env,
            next_id: AtomicU64::new(1),
            terminals: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, id: &str) -> Result<Arc<Terminal>, RuntimeError> {
        self.terminals
            .lock()
            .map_err(|_| RuntimeError::InvalidSpec("terminal table poisoned".to_owned()))?
            .get(id)
            .cloned()
            .ok_or_else(|| unknown(id))
    }

    /// Spawns `command args…` and returns the new terminal id.
    pub(crate) async fn create(
        &self,
        command: String,
        args: Vec<String>,
        extra_env: Vec<(String, String)>,
        cwd: Option<PathBuf>,
        output_byte_limit: Option<u64>,
    ) -> Result<String, RuntimeError> {
        let cwd = match cwd {
            None => self.working_dir.clone(),
            Some(requested) => {
                let root = self.working_dir.clone();
                spawn_blocking(move || resolve_confined_path(&root, &requested)).await?
            }
        };
        let mut env = self.env.clone();
        env.extend(extra_env);
        let mut command_line = Vec::with_capacity(args.len() + 1);
        command_line.push(command);
        command_line.extend(args);
        let spec = SpawnSpec {
            argv: command_line,
            cwd,
            env,
            transport: AgentTransport::AGENT_TRANSPORT_ACP,
            pty_size: (0, 0),
        };
        let child = match &self.sandbox {
            Some(HelperExecTarget::Oci(target)) => Helper::Oci(target.exec(&spec).await?),
            Some(HelperExecTarget::Apple(driver)) => {
                let crate::apple_container::AppleContainerProcess::Helper(proc) =
                    driver.exec_helper(spec).await?
                else {
                    return Err(RuntimeError::InvalidSpec(
                        "exec_helper returned a non-helper process".to_owned(),
                    ));
                };
                Helper::Host(proc)
            }
            Some(HelperExecTarget::Wsl(driver)) => {
                let crate::wsl::WslProcess::Helper(proc) = driver.exec_helper(spec).await? else {
                    return Err(RuntimeError::InvalidSpec(
                        "exec_helper returned a non-helper process".to_owned(),
                    ));
                };
                Helper::Host(proc)
            }
            None => {
                let HostProcess::Helper(proc) = self.driver.exec_helper(spec).await? else {
                    return Err(RuntimeError::InvalidSpec(
                        "exec_helper returned a non-helper process".to_owned(),
                    ));
                };
                Helper::Host(proc)
            }
        };

        let limit = output_byte_limit
            .and_then(|l| usize::try_from(l).ok())
            .map_or(TERMINAL_OUTPUT_LIMIT, |l| l.min(TERMINAL_OUTPUT_LIMIT));
        let output = Arc::new(Mutex::new(OutputRing {
            buf: Vec::new(),
            limit,
            truncated: false,
        }));
        let (exit_tx, exit_rx) = watch::channel(None);
        let (kill_tx, kill_rx) = watch::channel(false);
        match child {
            Helper::Host(proc) => spawn_host_waiter(proc, &output, exit_tx, kill_rx),
            Helper::Oci(proc) => spawn_container_waiter(proc, &output, exit_tx, kill_rx),
        }

        let id = format!("term-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let terminal = Arc::new(Terminal {
            output,
            exit: exit_rx,
            kill: kill_tx,
        });
        self.terminals
            .lock()
            .map_err(|_| RuntimeError::InvalidSpec("terminal table poisoned".to_owned()))?
            .insert(id.clone(), terminal);
        Ok(id)
    }

    /// Current output (lossy UTF-8), truncation flag and exit status if finished.
    pub(crate) fn output(&self, id: &str) -> Result<OutputSnapshot, RuntimeError> {
        let terminal = self.get(id)?;
        let ring = terminal
            .output
            .lock()
            .map_err(|_| RuntimeError::InvalidSpec("terminal output poisoned".to_owned()))?;
        Ok(OutputSnapshot {
            output: String::from_utf8_lossy(&ring.buf).into_owned(),
            truncated: ring.truncated,
            exit: terminal.exit.borrow().clone(),
        })
    }

    /// Resolves once the command exits.
    pub(crate) fn wait_for_exit(
        &self,
        id: &str,
    ) -> Result<impl Future<Output = Result<ExitInfo, RuntimeError>> + Send + 'static, RuntimeError>
    {
        let mut exit = self.get(id)?.exit.clone();
        Ok(async move {
            let info = exit
                .wait_for(Option::is_some)
                .await
                .map_err(|_| RuntimeError::ConnectionClosed)?;
            (*info).clone().ok_or(RuntimeError::ConnectionClosed)
        })
    }

    /// Kills the command; the terminal stays valid for `output` / `wait_for_exit`.
    pub(crate) fn kill(&self, id: &str) -> Result<(), RuntimeError> {
        self.get(id)?.kill.send_replace(true);
        Ok(())
    }

    /// Kills the command (if running) and forgets the terminal id.
    pub(crate) fn release(&self, id: &str) -> Result<(), RuntimeError> {
        let terminal = self
            .terminals
            .lock()
            .map_err(|_| RuntimeError::InvalidSpec("terminal table poisoned".to_owned()))?
            .remove(id)
            .ok_or_else(|| unknown(id))?;
        terminal.kill.send_replace(true);
        Ok(())
    }

    /// Kills and forgets every terminal (connection teardown).
    pub(crate) fn release_all(&self) {
        let drained: Vec<_> = match self.terminals.lock() {
            Ok(mut map) => map.drain().map(|(_, t)| t).collect(),
            Err(poisoned) => poisoned.into_inner().drain().map(|(_, t)| t).collect(),
        };
        for terminal in drained {
            terminal.kill.send_replace(true);
        }
    }
}

#[cfg_attr(
    not(unix),
    allow(
        clippy::large_enum_variant,
        reason = "Windows `PipedProcess` is larger; one helper per terminal, never stored in bulk"
    )
)]
enum Helper {
    Host(crate::host::PipedProcess),
    Oci(OciExecProcess),
}

async fn drain(pumps: [Option<tokio::task::JoinHandle<()>>; 2]) {
    for pump in pumps.into_iter().flatten() {
        if tokio::time::timeout(DRAIN_GRACE, pump).await.is_err() {
            tracing::debug!("terminal output still open after exit (background child?)");
        }
    }
}

fn spawn_host_waiter(
    mut proc: crate::host::PipedProcess,
    output: &Arc<Mutex<OutputRing>>,
    exit_tx: watch::Sender<Option<ExitInfo>>,
    mut kill_rx: watch::Receiver<bool>,
) {
    drop(proc.stdin.take());
    let pumps = [
        proc.stdout
            .take()
            .map(|r| tokio::spawn(pump(r, Arc::clone(output)))),
        proc.stderr
            .take()
            .map(|r| tokio::spawn(pump(r, Arc::clone(output)))),
    ];
    let mut child = proc.child;
    tokio::spawn(async move {
        let status = tokio::select! {
            status = child.wait() => status,
            // Fires on an explicit kill, or when the terminal entry is dropped.
            _ = async { kill_rx.wait_for(|k| *k).await.is_ok() } => {
                if let Err(e) = child.start_kill() {
                    tracing::debug!(error = %e, "terminal kill: process already gone");
                }
                child.wait().await
            }
        };
        drain(pumps).await;
        let info = match status {
            Ok(status) => exit_info(status),
            Err(e) => {
                tracing::warn!(error = %e, "terminal wait failed");
                ExitInfo {
                    exit_code: None,
                    signal: None,
                }
            }
        };
        // Receivers may all be gone after release; nothing left to notify then.
        let _ = exit_tx.send(Some(info));
    });
}

/// Container helpers cannot be signalled through the exec API: a kill detaches from the
/// helper (reported as `SIGKILL`); the process ends at the latest with the session container.
fn spawn_container_waiter(
    mut proc: OciExecProcess,
    output: &Arc<Mutex<OutputRing>>,
    exit_tx: watch::Sender<Option<ExitInfo>>,
    mut kill_rx: watch::Receiver<bool>,
) {
    drop(proc.stdin.take());
    let pumps = [
        proc.stdout
            .take()
            .map(|r| tokio::spawn(pump(r, Arc::clone(output)))),
        proc.stderr
            .take()
            .map(|r| tokio::spawn(pump(r, Arc::clone(output)))),
    ];
    tokio::spawn(async move {
        let info = tokio::select! {
            code = proc.wait() => {
                drain(pumps).await;
                match code {
                    Ok(code) => ExitInfo {
                        exit_code: u32::try_from(code).ok(),
                        signal: None,
                    },
                    Err(e) => {
                        tracing::warn!(error = %e, "container terminal wait failed");
                        ExitInfo { exit_code: None, signal: None }
                    }
                }
            }
            _ = async { kill_rx.wait_for(|k| *k).await.is_ok() } => {
                proc.detach();
                for pump in pumps.into_iter().flatten() {
                    pump.abort();
                }
                ExitInfo { exit_code: None, signal: Some("SIGKILL".to_owned()) }
            }
        };
        let _ = exit_tx.send(Some(info));
    });
}

async fn pump(mut reader: impl AsyncRead + Unpin, ring: Arc<Mutex<OutputRing>>) {
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => return,
            Ok(n) => match ring.lock() {
                Ok(mut ring) => ring.push(&buf[..n]),
                Err(_) => return,
            },
            Err(e) => {
                tracing::debug!(error = %e, "terminal output read failed");
                return;
            }
        }
    }
}

fn exit_info(status: std::process::ExitStatus) -> ExitInfo {
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt as _;
        status.signal().map(signal_name)
    };
    #[cfg(not(unix))]
    let signal = None;
    ExitInfo {
        exit_code: status.code().map(|c| u32::from_ne_bytes(c.to_ne_bytes())),
        signal,
    }
}

#[cfg(unix)]
fn signal_name(sig: i32) -> String {
    match sig {
        1 => "SIGHUP".to_owned(),
        2 => "SIGINT".to_owned(),
        3 => "SIGQUIT".to_owned(),
        6 => "SIGABRT".to_owned(),
        9 => "SIGKILL".to_owned(),
        13 => "SIGPIPE".to_owned(),
        15 => "SIGTERM".to_owned(),
        other => format!("SIG{other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_truncates_at_char_boundary() {
        let mut ring = OutputRing {
            buf: Vec::new(),
            limit: 4,
            truncated: false,
        };
        ring.push("ab".as_bytes());
        assert!(!ring.truncated);
        ring.push("ééé".as_bytes()); // 6 bytes
        assert!(ring.truncated);
        assert!(ring.buf.len() <= 4);
        assert_eq!(String::from_utf8(ring.buf.clone()).unwrap(), "éé");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runs_commands_confined_with_sanitized_env() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("sub")).unwrap();
        let mut env = BTreeMap::new();
        env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        let mgr = TerminalManager::new(tmp.path().to_path_buf(), env, None);

        let id = mgr
            .create(
                "sh".to_owned(),
                vec![
                    "-c".to_owned(),
                    "pwd; echo $FOO; echo ${HOME:-nohome}; exit 4".to_owned(),
                ],
                vec![("FOO".to_owned(), "bar".to_owned())],
                Some(PathBuf::from("sub")),
                None,
            )
            .await
            .unwrap();
        let exit = mgr.wait_for_exit(&id).unwrap().await.unwrap();
        assert_eq!(exit.exit_code, Some(4));
        let snap = mgr.output(&id).unwrap();
        assert!(
            snap.output.contains("/sub\nbar\nnohome\n"),
            "{}",
            snap.output
        );
        assert_eq!(snap.exit, Some(exit));

        let err = mgr
            .create(
                "true".to_owned(),
                vec![],
                vec![],
                Some(PathBuf::from("..")),
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, RuntimeError::PathEscape { .. }), "{err}");

        let id = mgr
            .create(
                "sleep".to_owned(),
                vec!["30".to_owned()],
                vec![],
                None,
                Some(16),
            )
            .await
            .unwrap();
        mgr.kill(&id).unwrap();
        let exit = tokio::time::timeout(Duration::from_secs(10), mgr.wait_for_exit(&id).unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exit.signal.as_deref(), Some("SIGKILL"));
        mgr.release(&id).unwrap();
        assert!(mgr.output(&id).is_err());
    }
}
