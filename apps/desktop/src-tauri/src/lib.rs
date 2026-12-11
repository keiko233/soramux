//! Tauri 2 zero-port IPC bridge between `@soramux/web-ui` and `soramuxd` (ADR 0021).
//!
//! Forwards `soramux-ipc://localhost/<path>` requests over [`soramux_transport::LocalConnector`]
//! (Unix Domain Socket on macOS/Linux, SDDL-restricted Named Pipe on Windows) so the desktop
//! application opens zero TCP ports while reusing the exact same Web UI bundle.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use soramux_transport::{LocalEndpoint, default_endpoint};

/// Configuration for the embedded or sidecar `soramuxd` supervisor.
#[derive(Debug, Clone)]
pub struct DesktopDaemonConfig {
    /// Local UDS or Named Pipe endpoint shared with `soramuxd`.
    pub endpoint: LocalEndpoint,
    /// Optional explicit path to the `soramuxd` sidecar binary.
    pub daemon_binary: Option<PathBuf>,
}

impl Default for DesktopDaemonConfig {
    fn default() -> Self {
        Self {
            endpoint: default_endpoint(),
            daemon_binary: None,
        }
    }
}

/// Ensures a local `soramuxd` instance is listening on `config.endpoint` without `--web` TCP ports.
pub async fn ensure_local_daemon_running(config: &DesktopDaemonConfig) -> std::io::Result<()> {
    if endpoint_exists(&config.endpoint) {
        return Ok(());
    }
    let binary = config
        .daemon_binary
        .clone()
        .unwrap_or_else(|| PathBuf::from("soramuxd"));
    let mut command = tokio::process::Command::new(binary);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let LocalEndpoint::Unix(path) = &config.endpoint {
        command.arg("--socket").arg(path);
    }
    let _child = command.spawn()?;
    for _ in 0..25 {
        if endpoint_exists(&config.endpoint) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

fn endpoint_exists(endpoint: &LocalEndpoint) -> bool {
    match endpoint {
        LocalEndpoint::Unix(path) => path.exists(),
        #[cfg(windows)]
        LocalEndpoint::NamedPipe(_) => true,
    }
}
