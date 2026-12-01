//! PTY fallback transport (docs/architecture/runtime-isolation.md#transport-selection-acp-vs-pty).
//!
//! Used **only** for agents without an ACP entrypoint (or custom TUI commands); ACP sessions
//! never open a PTY. The platform backend is chosen with `#[cfg]` and never leaks into callers:
//! `pty-process` on Unix, `conpty` on Windows. Never `portable-pty = "0.9"` (SPEC §4.2).

use std::future::Future;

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

    /// OS process id, if still known (`None` for container TTYs).
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        match &self.inner {
            Inner::Native(p) => p.pid(),
            Inner::Container(_) => None,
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
        }
    }

    /// Kills the process (no-op if it already exited) and reaps it. For a container TTY the
    /// container is stopped and force-removed.
    ///
    /// # Errors
    /// [`RuntimeError::Io`] if the kill signal cannot be delivered.
    pub async fn kill(&mut self) -> Result<(), RuntimeError> {
        match &mut self.inner {
            Inner::Native(p) => p.kill().await,
            Inner::Container(c) => c.kill().await,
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
}
