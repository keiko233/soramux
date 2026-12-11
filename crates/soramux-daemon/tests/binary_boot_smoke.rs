//! Boots the real `soramuxd` binary (its `main`, CLI parsing, logging and listener wiring), which
//! the in-process `TestDaemon` harness never exercises. Guards against "everything compiles and the
//! unit/e2e tests pass, but the daemon does not start".
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests panic on unexpected failures"
)]

use std::io::{BufRead as _, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

const BOOT_TIMEOUT: Duration = Duration::from_secs(60);
const READY_MARKER: &str = "soramuxd is serving";

/// Kills the child on drop so a failed assertion never leaks a daemon process.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn forward_lines(
    stream: impl std::io::Read + Send + 'static,
    tx: mpsc::Sender<String>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    })
}

/// Spawns `soramuxd` with `extra` args and returns once the ready marker is logged, panicking with
/// the captured output if the process exits early or never becomes ready.
fn boot(dir: &std::path::Path, extra: &[&str]) -> (Daemon, Vec<String>) {
    let socket = dir.join("soramuxd.sock");
    let mut child = Command::new(env!("CARGO_BIN_EXE_soramuxd"))
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("--socket")
        .arg(&socket)
        .arg("--no-import-local-providers")
        .args(extra)
        .env_remove("SORAMUX_SOCKET")
        .env_remove("SORAMUX_DATA_DIR")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn soramuxd");

    let (tx, rx) = mpsc::channel();
    forward_lines(child.stdout.take().expect("stdout"), tx.clone());
    forward_lines(child.stderr.take().expect("stderr"), tx);
    let mut daemon = Daemon(child);

    let deadline = Instant::now() + BOOT_TIMEOUT;
    let mut log = Vec::new();
    loop {
        if let Some(status) = daemon.0.try_wait().expect("try_wait") {
            while let Ok(line) = rx.try_recv() {
                log.push(line);
            }
            panic!(
                "soramuxd exited during startup with {status}:\n{}",
                log.join("\n")
            );
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "soramuxd did not report `{READY_MARKER}` within {BOOT_TIMEOUT:?}:\n{}",
            log.join("\n")
        );
        match rx.recv_timeout(remaining.min(Duration::from_millis(250))) {
            Ok(line) => {
                let ready = line.contains(READY_MARKER);
                log.push(line);
                if ready {
                    assert!(
                        socket.exists(),
                        "ready but IPC socket {} is missing",
                        socket.display()
                    );
                    return (daemon, log);
                }
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {}
        }
    }
}

#[test]
fn soramuxd_binary_boots_and_serves_ipc() {
    let tmp = tempfile::tempdir().unwrap();
    let (_daemon, _log) = boot(tmp.path(), &[]);
}

#[test]
fn soramuxd_binary_boots_with_web_bridge() {
    let tmp = tempfile::tempdir().unwrap();
    let (_daemon, log) = boot(tmp.path(), &["--web", "--web-port", "0"]);
    // The bridge logs `--web loopback bridge is serving addr=127.0.0.1:<port>` before readiness;
    // prove it is really accepting connections rather than only trusting the log line.
    let addr = log
        .iter()
        .find(|l| l.contains("loopback bridge is serving"))
        .and_then(|l| {
            let start = l.find("127.0.0.1:")?;
            let rest = &l[start..];
            let end = rest
                .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ':'))
                .unwrap_or(rest.len());
            rest[..end].parse::<std::net::SocketAddr>().ok()
        })
        .unwrap_or_else(|| panic!("--web did not report its bridge address: {log:#?}"));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .unwrap_or_else(|e| panic!("web bridge {addr} is not accepting connections: {e}"));
}
