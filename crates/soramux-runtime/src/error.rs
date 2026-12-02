//! Runtime-layer error type (docs/standards/rust-style.md#errors).

use std::path::PathBuf;
use std::time::Duration;

/// Errors produced by the runtime layer (drivers, PTY, ACP client, worktrees).
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// A domain invariant was violated (bad slug, unavailable transport, ...).
    #[error(transparent)]
    Core(#[from] soramux_core::CoreError),

    /// An I/O operation failed.
    #[error("{context}: {source}")]
    Io {
        /// What was being attempted.
        context: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// A path resolved outside the confinement root (docs/SPEC.md §6.5).
    #[error("path `{}` escapes the session working directory `{}`", requested.display(), root.display())]
    PathEscape {
        /// Canonical confinement root.
        root: PathBuf,
        /// The path as requested by the caller.
        requested: PathBuf,
    },

    /// A path that must exist was not found.
    #[error("not found: {}", .0.display())]
    NotFound(PathBuf),

    /// A [`soramux_core::runtime::SpawnSpec`] or other caller input is invalid.
    #[error("invalid spec: {0}")]
    InvalidSpec(String),

    /// The PTY backend failed.
    #[error("pty: {0}")]
    Pty(String),

    /// A `git` invocation failed.
    #[error("`git {args}` failed (exit {code:?}): {stderr}")]
    Git {
        /// Space-joined arguments.
        args: String,
        /// Exit code, if the process exited normally.
        code: Option<i32>,
        /// Trimmed standard error.
        stderr: String,
    },

    /// A `gh` invocation failed.
    #[error("`gh {args}` failed (exit {code:?}): {stderr}")]
    Gh {
        /// Space-joined arguments.
        args: String,
        /// Exit code, if the process exited normally.
        code: Option<i32>,
        /// Trimmed standard error.
        stderr: String,
    },

    /// A worktree was refused because removal would violate the prune safety rules.
    #[error("refusing to remove worktree `{}`: {reason}", path.display())]
    WorktreeProtected {
        /// The worktree that was not removed.
        path: PathBuf,
        /// Why it is protected (e.g. dirty, locked, unmerged commits).
        reason: String,
    },

    /// An operation exceeded its deadline.
    #[error("timed out after {0:?}")]
    Timeout(Duration),

    /// The agent answered an ACP request with a JSON-RPC error.
    #[error("ACP error {code}: {message}")]
    Acp {
        /// JSON-RPC error code.
        code: i32,
        /// Error message from the agent (or the SDK).
        message: String,
    },

    /// The agent requires authentication (`auth_required`, JSON-RPC `-32000`).
    #[error("ACP agent requires authentication: {0}")]
    AcpAuthRequired(String),

    /// The OCI engine (Podman / Docker via `bollard`) failed.
    #[error("oci engine: {0}")]
    Oci(String),

    /// The requested platform runtime cannot run on this host (wrong OS, missing
    /// platform primitive). Maps to `failed_precondition` at the daemon boundary.
    #[error("{0}")]
    Precondition(String),

    /// The platform runtime is supported here but currently unavailable (CLI missing,
    /// platform service stopped). Maps to `failed_precondition` at the daemon boundary.
    #[error("{0}")]
    Unavailable(String),

    /// The ACP connection is closed (agent exited or [`crate::acp::AcpSessionHandle::shutdown`]).
    #[error("ACP connection closed")]
    ConnectionClosed,

    /// Safe adapter archive extraction failed (unsupported format, Zip-Slip, symlink escape, or
    /// size/entry cap exceeded; ADR 0010 §4.2).
    #[error("archive extraction failed: {0}")]
    Archive(String),
}

impl RuntimeError {
    /// Wraps an [`std::io::Error`] with a short description of the failed operation.
    pub(crate) fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}

impl From<agent_client_protocol::Error> for RuntimeError {
    fn from(err: agent_client_protocol::Error) -> Self {
        if agent_client_protocol::is_connection_terminated(&err)
            || agent_client_protocol::is_incoming_transport_closed(&err)
        {
            return Self::ConnectionClosed;
        }
        let code = i32::from(err.code);
        if err.code == agent_client_protocol::ErrorCode::AUTH_REQUIRED {
            return Self::AcpAuthRequired(err.message);
        }
        Self::Acp {
            code,
            message: err.message,
        }
    }
}
