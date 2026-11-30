//! Windows PTY backend on `conpty` (ConPTY).
//!
//! `conpty::Process` is `!Send`, so it lives on a dedicated owner thread that services
//! resize/kill requests and publishes the exit code. Output is pumped by a reader thread
//! into a bounded channel; input goes through the (`Send`) pipe writer on the blocking pool.

use std::io::{Read as _, Write as _};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use soramux_core::runtime::{PtySize, SpawnSpec};

use crate::RuntimeError;

enum Control {
    Resize(PtySize),
    Kill,
}

type Spawned = (conpty::io::PipeWriter, conpty::io::PipeReader, u32);

pub(super) struct PtyInner {
    control: std_mpsc::Sender<Control>,
    exit: watch::Receiver<Option<i32>>,
    output: mpsc::Receiver<std::io::Result<Vec<u8>>>,
    pending: Vec<u8>,
    writer: Arc<Mutex<conpty::io::PipeWriter>>,
    pid: u32,
}

impl std::fmt::Debug for PtyInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyInner")
            .field("pid", &self.pid)
            .field("exit", &*self.exit.borrow())
            .finish_non_exhaustive()
    }
}

fn to_coord(v: u16) -> i16 {
    i16::try_from(v).unwrap_or(i16::MAX)
}

impl PtyInner {
    pub(super) fn spawn(
        program: &str,
        args: &[String],
        spec: &SpawnSpec,
        size: PtySize,
    ) -> Result<Self, RuntimeError> {
        let mut command = std::process::Command::new(program);
        command
            .args(args)
            .env_clear()
            .envs(&spec.env)
            .current_dir(&spec.cwd);

        let (control_tx, control_rx) = std_mpsc::channel::<Control>();
        let (exit_tx, exit_rx) = watch::channel(None);
        let (ready_tx, ready_rx) = std_mpsc::channel::<Result<Spawned, String>>();

        std::thread::Builder::new()
            .name("soramux-conpty".to_owned())
            .spawn(move || owner_thread(command, size, &control_rx, &exit_tx, &ready_tx))
            .map_err(|e| RuntimeError::io("spawn conpty owner thread", e))?;

        let (writer, mut reader, pid) = ready_rx
            .recv()
            .map_err(|_| RuntimeError::Pty("conpty owner thread exited".to_owned()))?
            .map_err(RuntimeError::Pty)?;

        let (out_tx, out_rx) = mpsc::channel(64);
        std::thread::Builder::new()
            .name("soramux-conpty-read".to_owned())
            .spawn(move || {
                let mut buf = vec![0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if out_tx.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            // Broken pipe is the normal end of a ConPTY session.
                            if e.kind() != std::io::ErrorKind::BrokenPipe {
                                let _ = out_tx.blocking_send(Err(e));
                            }
                            break;
                        }
                    }
                }
            })
            .map_err(|e| RuntimeError::io("spawn conpty reader thread", e))?;

        Ok(Self {
            control: control_tx,
            exit: exit_rx,
            output: out_rx,
            pending: Vec::new(),
            writer: Arc::new(Mutex::new(writer)),
            pid,
        })
    }

    #[allow(
        clippy::unnecessary_wraps,
        reason = "signature mirrors the Unix backend behind `PtyHandle`"
    )]
    pub(super) fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    pub(super) async fn read(&mut self, buf: &mut [u8]) -> Result<usize, RuntimeError> {
        if self.pending.is_empty() {
            match self.output.recv().await {
                None => return Ok(0),
                Some(Err(e)) => return Err(RuntimeError::io("read conpty", e)),
                Some(Ok(chunk)) => self.pending = chunk,
            }
        }
        let n = buf.len().min(self.pending.len());
        buf[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }

    pub(super) async fn write(&mut self, bytes: &[u8]) -> Result<(), RuntimeError> {
        let writer = Arc::clone(&self.writer);
        let bytes = bytes.to_vec();
        tokio::task::spawn_blocking(move || {
            let mut w = writer
                .lock()
                .map_err(|_| std::io::Error::other("conpty writer poisoned"))?;
            w.write_all(&bytes)?;
            w.flush()
        })
        .await
        .map_err(|e| RuntimeError::io("write conpty", std::io::Error::other(e)))?
        .map_err(|e| RuntimeError::io("write conpty", e))
    }

    pub(super) fn resize(&self, size: PtySize) -> Result<(), RuntimeError> {
        self.control
            .send(Control::Resize(size))
            .map_err(|_| RuntimeError::Pty("conpty process already closed".to_owned()))
    }

    #[allow(
        clippy::unnecessary_wraps,
        reason = "signature mirrors the Unix backend behind `PtyHandle`"
    )]
    pub(super) fn try_wait(&mut self) -> Result<Option<i32>, RuntimeError> {
        Ok(*self.exit.borrow())
    }

    pub(super) async fn wait(&mut self) -> Result<i32, RuntimeError> {
        loop {
            if let Some(code) = *self.exit.borrow_and_update() {
                return Ok(code);
            }
            if self.exit.changed().await.is_err() {
                return (*self.exit.borrow())
                    .ok_or_else(|| RuntimeError::Pty("conpty owner thread died".to_owned()));
            }
        }
    }

    pub(super) async fn kill(&mut self) -> Result<(), RuntimeError> {
        if self.try_wait()?.is_some() {
            return Ok(());
        }
        // A send error means the owner thread already finished (process gone).
        let _ = self.control.send(Control::Kill);
        self.wait().await.map(|_| ())
    }
}

fn owner_thread(
    command: std::process::Command,
    size: PtySize,
    control: &std_mpsc::Receiver<Control>,
    exit: &watch::Sender<Option<i32>>,
    ready: &std_mpsc::Sender<Result<Spawned, String>>,
) {
    let mut options = conpty::ProcessOptions::default();
    options.set_console_size(Some((to_coord(size.cols), to_coord(size.rows))));
    let mut process = match options.spawn(command) {
        Ok(p) => p,
        Err(e) => {
            let _ = ready.send(Err(format!("spawn conpty process: {e}")));
            return;
        }
    };
    let pipes = process
        .input()
        .and_then(|w| process.output().map(|r| (w, r)));
    match pipes {
        Ok((w, r)) => {
            if ready.send(Ok((w, r, process.pid()))).is_err() {
                let _ = process.exit(1);
                return;
            }
        }
        Err(e) => {
            let _ = process.exit(1);
            let _ = ready.send(Err(format!("open conpty pipes: {e}")));
            return;
        }
    }

    loop {
        match control.recv_timeout(Duration::from_millis(50)) {
            Ok(Control::Resize(size)) => {
                if let Err(e) = process.resize(to_coord(size.cols), to_coord(size.rows)) {
                    tracing::warn!(error = %e, "conpty resize failed");
                }
            }
            Ok(Control::Kill) | Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                if process.is_alive()
                    && let Err(e) = process.exit(1)
                {
                    tracing::warn!(error = %e, "conpty terminate failed");
                }
            }
            Err(std_mpsc::RecvTimeoutError::Timeout) => {}
        }
        if !process.is_alive() {
            let code = process
                .wait(Some(0))
                .map_or(-1, |c| i32::try_from(c).unwrap_or(-1));
            let _ = exit.send(Some(code));
            // Dropping `process` closes the pseudo console so the reader sees EOF.
            return;
        }
    }
}
