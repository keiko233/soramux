//! Zero-port local IPC for the daemon (docs/SPEC.md §6).
//!
//! - Linux/macOS: `$XDG_RUNTIME_DIR/soramux.sock` (`0600`, `SO_PEERCRED` uid check).
//! - Windows: `\\.\pipe\soramux-<username>` with an explicit SDDL DACL.
//!
//! Ledger: depends only on `soramux-core` / `soramux-proto`.

use std::path::PathBuf;

mod local;
mod tokens;

pub use local::{LocalConnector, LocalListener, LocalProtocol, connect_local, serve_local};
pub use tokens::{SessionTokenAuthority, now_unix_ms};

/// Socket file name inside the runtime directory.
pub const SOCKET_FILE: &str = "soramux.sock";

/// Authority used for HTTP requests sent over the local IPC transport.
///
/// The URI never traverses a network: the socket path / pipe name in
/// [`LocalEndpoint`] selects the peer. It only supplies the HTTP/1.1 `Host`
/// header and the HTTP/2 `:authority` pseudo-header that the protocol requires.
pub const LOCAL_HTTP_AUTHORITY: &str = "http://localhost";

/// Transport-layer errors.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// No suitable runtime directory / user name could be determined.
    #[error("cannot determine local IPC endpoint: {0}")]
    NoEndpoint(&'static str),

    /// A domain invariant was violated.
    #[error(transparent)]
    Core(#[from] soramux_core::CoreError),

    /// An endpoint is already served by a live daemon.
    #[error("local IPC endpoint `{endpoint}` is already in use")]
    AlreadyInUse {
        /// The endpoint that is already listening.
        endpoint: String,
    },

    /// The endpoint kind cannot be served on the current host.
    #[error("local IPC endpoint `{endpoint}` is not supported on this host: {reason}")]
    UnsupportedEndpoint {
        /// The rejected endpoint.
        endpoint: String,
        /// Why the host cannot serve it.
        reason: &'static str,
    },

    /// A filesystem / socket / pipe operation failed.
    #[error("local IPC I/O failed while {context}: {source}")]
    Io {
        /// What was being attempted.
        context: &'static str,
        /// Underlying operating-system error.
        #[source]
        source: std::io::Error,
    },

    /// Reading peer credentials from an accepted Unix stream failed.
    #[error("cannot read local IPC peer credentials: {0}")]
    PeerCredentials(#[source] std::io::Error),

    /// An accepted Unix stream belongs to a different user.
    #[error("local IPC peer uid {peer_uid} does not match daemon uid {expected_uid}")]
    PeerUidMismatch {
        /// UID reported by `SO_PEERCRED`.
        peer_uid: u32,
        /// UID of the daemon process.
        expected_uid: u32,
    },

    /// Accepting a connection from the listener failed.
    #[error("cannot accept a local IPC connection: {0}")]
    Accept(#[source] std::io::Error),

    /// Dialing the local IPC endpoint failed.
    #[error("cannot connect to local IPC endpoint `{endpoint}`: {source}")]
    Connect {
        /// The endpoint that was dialed.
        endpoint: String,
        /// Underlying operating-system error.
        #[source]
        source: std::io::Error,
    },

    /// The HTTP client used by [`LocalConnector`] failed.
    #[error("local IPC HTTP client error: {0}")]
    Client(#[source] hyper_util::client::legacy::Error),

    /// A relative request URI could not be given a local authority.
    #[error("local IPC request URI is invalid")]
    InvalidUri,

    /// A scoped session token is malformed.
    #[error("session token is malformed: {0}")]
    TokenMalformed(&'static str),

    /// A scoped session token's HMAC-SHA256 signature does not match.
    #[error("session token signature is invalid")]
    TokenSignatureInvalid,

    /// A scoped session token has passed its expiry.
    #[error("session token expired at {expires_unix_ms} Unix milliseconds")]
    TokenExpired {
        /// Expiry carried by the token.
        expires_unix_ms: i64,
    },

    /// The operating system CSPRNG refused to produce a token key.
    #[error("cannot generate a session token key: {0}")]
    KeyGeneration(#[source] getrandom::Error),

    /// A Windows security-descriptor API failed.
    #[cfg(windows)]
    #[error("Windows security descriptor error: {0}")]
    Windows(#[source] windows::core::Error),
}

/// The local IPC endpoint the daemon listens on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalEndpoint {
    /// Unix domain socket path.
    Unix(PathBuf),
    /// Windows named pipe name.
    NamedPipe(String),
}

impl LocalEndpoint {
    /// Human-readable endpoint used in errors and logs.
    #[must_use]
    pub fn display(&self) -> String {
        match self {
            Self::Unix(path) => path.display().to_string(),
            Self::NamedPipe(name) => name.clone(),
        }
    }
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
