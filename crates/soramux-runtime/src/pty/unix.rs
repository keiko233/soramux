//! Unix PTY backend on `pty-process` (async, tokio-registered master fd).

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use soramux_core::runtime::{PtySize, SpawnSpec};

use crate::RuntimeError;
use crate::host::exit_code;

/// `EIO`: Linux reports it on the master once the slave side is closed (child exited).
const EIO: i32 = 5;

pub(super) struct PtyInner {
    pty: pty_process::Pty,
    child: tokio::process::Child,
    exit: Option<i32>,
}

impl std::fmt::Debug for PtyInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyInner")
            .field("pid", &self.child.id())
            .field("exit", &self.exit)
            .finish_non_exhaustive()
    }
}

fn pty_err(context: &str, err: &pty_process::Error) -> RuntimeError {
    RuntimeError::Pty(format!("{context}: {err}"))
}

impl PtyInner {
    pub(super) fn spawn(
        program: &str,
        args: &[String],
        spec: &SpawnSpec,
        size: PtySize,
    ) -> Result<Self, RuntimeError> {
        let (pty, pts) = pty_process::open().map_err(|e| pty_err("open pty", &e))?;
        pty.resize(pty_process::Size::new(size.rows, size.cols))
            .map_err(|e| pty_err("set initial pty size", &e))?;
        let child = pty_process::Command::new(program)
            .args(args)
            .env_clear()
            .envs(&spec.env)
            .current_dir(&spec.cwd)
            .kill_on_drop(true)
            .spawn(pts)
            .map_err(|e| pty_err(&format!("spawn `{program}`"), &e))?;
        Ok(Self {
            pty,
            child,
            exit: None,
        })
    }

    pub(super) fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub(super) async fn read(&mut self, buf: &mut [u8]) -> Result<usize, RuntimeError> {
        match self.pty.read(buf).await {
            Ok(n) => Ok(n),
            Err(e) if e.raw_os_error() == Some(EIO) => Ok(0),
            Err(e) => Err(RuntimeError::io("read pty", e)),
        }
    }

    pub(super) async fn write(&mut self, bytes: &[u8]) -> Result<(), RuntimeError> {
        self.pty
            .write_all(bytes)
            .await
            .map_err(|e| RuntimeError::io("write pty", e))?;
        self.pty
            .flush()
            .await
            .map_err(|e| RuntimeError::io("flush pty", e))
    }

    pub(super) fn resize(&self, size: PtySize) -> Result<(), RuntimeError> {
        self.pty
            .resize(pty_process::Size::new(size.rows, size.cols))
            .map_err(|e| pty_err("resize pty", &e))
    }

    pub(super) fn try_wait(&mut self) -> Result<Option<i32>, RuntimeError> {
        if self.exit.is_some() {
            return Ok(self.exit);
        }
        let status = self
            .child
            .try_wait()
            .map_err(|e| RuntimeError::io("poll pty child", e))?;
        self.exit = status.map(exit_code);
        Ok(self.exit)
    }

    pub(super) async fn wait(&mut self) -> Result<i32, RuntimeError> {
        if let Some(code) = self.exit {
            return Ok(code);
        }
        let status = self
            .child
            .wait()
            .await
            .map_err(|e| RuntimeError::io("wait pty child", e))?;
        let code = exit_code(status);
        self.exit = Some(code);
        Ok(code)
    }

    pub(super) async fn kill(&mut self) -> Result<(), RuntimeError> {
        if self.try_wait()?.is_some() {
            return Ok(());
        }
        self.child
            .kill()
            .await
            .map_err(|e| RuntimeError::io("kill pty child", e))?;
        self.wait().await.map(|_| ())
    }
}
