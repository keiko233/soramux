//! Zero-port local IPC and the hardened `--web` bridge (docs/SPEC.md §6).
//!
//! - Linux/macOS: `$XDG_RUNTIME_DIR/soramux.sock` (`0600`, `SO_PEERCRED` uid check).
//! - Windows: `\\.\pipe\soramux-<username>` with an explicit SDDL DACL.
//!
//! Ledger: depends only on `soramux-core` / `soramux-proto`.

use std::path::PathBuf;

/// Socket file name inside the runtime directory.
pub const SOCKET_FILE: &str = "soramux.sock";

/// Transport-layer errors.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// No suitable runtime directory / user name could be determined.
    #[error("cannot determine local IPC endpoint: {0}")]
    NoEndpoint(&'static str),
    /// A domain invariant was violated.
    #[error(transparent)]
    Core(#[from] soramux_core::CoreError),
}

/// The local IPC endpoint the daemon listens on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalEndpoint {
    /// Unix domain socket path.
    Unix(PathBuf),
    /// Windows named pipe name.
    NamedPipe(String),
}

/// Resolves the default endpoint for the current platform. `env` is injected for testability.
///
/// # Errors
/// Returns [`TransportError::NoEndpoint`] if the required environment is missing.
pub fn default_endpoint(
    env: impl Fn(&str) -> Option<String>,
) -> Result<LocalEndpoint, TransportError> {
    if cfg!(windows) {
        let user = env("USERNAME").ok_or(TransportError::NoEndpoint("USERNAME is not set"))?;
        return Ok(LocalEndpoint::NamedPipe(format!(
            r"\\.\pipe\soramux-{user}"
        )));
    }
    if let Some(dir) = env("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        return Ok(LocalEndpoint::Unix(PathBuf::from(dir).join(SOCKET_FILE)));
    }
    // macOS has no XDG_RUNTIME_DIR; $TMPDIR is per-user there.
    let tmp = env("TMPDIR").ok_or(TransportError::NoEndpoint(
        "neither XDG_RUNTIME_DIR nor TMPDIR is set",
    ))?;
    Ok(LocalEndpoint::Unix(PathBuf::from(tmp).join(SOCKET_FILE)))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn prefers_xdg_runtime_dir() {
        let env = |k: &str| (k == "XDG_RUNTIME_DIR").then(|| "/run/user/1000".to_owned());
        assert_eq!(
            default_endpoint(env).unwrap(),
            LocalEndpoint::Unix("/run/user/1000/soramux.sock".into())
        );
    }

    #[test]
    fn errors_without_any_runtime_dir() {
        assert!(default_endpoint(|_| None).is_err());
    }
}
