//! Daemon error type and its single mapping onto Connect error codes
//! (docs/protocols/connectrpc-and-pty.md#error-mapping).

use connectrpc::ConnectError;
use soramux_core::CoreError;
use soramux_runtime::RuntimeError;
use soramux_storage::StorageError;

/// Errors produced by daemon actors and RPC handlers.
///
/// Actors reply with `Result<T, DaemonError>`; handlers convert to [`ConnectError`] through
/// the one `From` impl below so every service maps codes identically.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    /// Malformed or missing request fields.
    #[error("{0}")]
    InvalidArgument(String),
    /// Unknown session / project / ask / profile / cluster.
    #[error("{0}")]
    NotFound(String),
    /// Valid caller, but the call is outside its scope.
    #[error("{0}")]
    PermissionDenied(String),
    /// Missing or invalid credentials.
    #[error("{0}")]
    Unauthenticated(String),
    /// The target is in the wrong state (e.g. prompting a PTY session over ACP).
    #[error("{0}")]
    FailedPrecondition(String),
    /// Quota / rate-limit refusals (e.g. `RefreshQuota` under the 60 s floor).
    #[error("{0}")]
    ResourceExhausted(String),
    /// Cursor loss on `WatchEvents` or a numeric argument outside its range.
    #[error("{0}")]
    OutOfRange(String),
    /// The entity already exists.
    #[error("{0}")]
    AlreadyExists(String),
    /// Daemon shutting down, actor mailbox gone, or peer unreachable.
    #[error("{0}")]
    Unavailable(String),
    /// Method or feature is not yet implemented.
    #[error("{0}")]
    Unimplemented(String),
    /// Unexpected internal failure.
    #[error("{0}")]
    Internal(String),
    /// A storage-layer failure.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// A runtime-layer failure (drivers, ACP, PTY, worktrees).
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    /// A domain-invariant violation.
    #[error(transparent)]
    Core(#[from] CoreError),
}

/// Shorthand result type for daemon internals.
pub type DaemonResult<T> = Result<T, DaemonError>;

impl DaemonError {
    /// `invalid_argument` helper.
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::InvalidArgument(msg.into())
    }

    /// `not_found` helper.
    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::NotFound(msg.into())
    }

    /// `failed_precondition` helper.
    pub fn precondition(msg: impl Into<String>) -> Self {
        Self::FailedPrecondition(msg.into())
    }

    /// `unavailable` helper.
    pub fn unavailable(msg: impl Into<String>) -> Self {
        Self::Unavailable(msg.into())
    }

    /// `unimplemented` helper.
    pub fn unimplemented(msg: impl Into<String>) -> Self {
        Self::Unimplemented(msg.into())
    }
}

fn runtime_to_connect(err: &RuntimeError) -> ConnectError {
    let msg = err.to_string();
    match err {
        RuntimeError::Core(CoreError::TerminalModeUnsupported) => ConnectError::unimplemented(msg),
        RuntimeError::Core(CoreError::TransportUnavailable { .. })
        | RuntimeError::Git { .. }
        | RuntimeError::Gh { .. }
        | RuntimeError::WorktreeProtected { .. }
        | RuntimeError::AcpAuthRequired(_)
        | RuntimeError::Acp { .. }
        | RuntimeError::Precondition(_)
        | RuntimeError::Unavailable(_)
        | RuntimeError::Archive(_) => ConnectError::failed_precondition(msg),
        RuntimeError::Core(_) | RuntimeError::InvalidSpec(_) | RuntimeError::PathEscape { .. } => {
            ConnectError::invalid_argument(msg)
        }
        RuntimeError::NotFound(_) => ConnectError::not_found(msg),
        RuntimeError::ConnectionClosed | RuntimeError::Timeout(_) | RuntimeError::Oci(_) => {
            ConnectError::unavailable(msg)
        }
        RuntimeError::Io { .. } | RuntimeError::Pty(_) => {
            tracing::error!(error = %err, "runtime failure");
            ConnectError::internal(msg)
        }
    }
}

impl DaemonError {
    /// Maps an error returned by a peer daemon back into a typed daemon error, keeping its code.
    #[must_use]
    pub fn from_peer(err: &ConnectError) -> Self {
        use connectrpc::ErrorCode;
        let message = err.message.clone().unwrap_or_else(|| err.to_string());
        match err.code {
            ErrorCode::InvalidArgument => Self::InvalidArgument(message),
            ErrorCode::NotFound => Self::NotFound(message),
            ErrorCode::PermissionDenied => Self::PermissionDenied(message),
            ErrorCode::Unauthenticated => Self::Unauthenticated(message),
            ErrorCode::FailedPrecondition => Self::FailedPrecondition(message),
            ErrorCode::ResourceExhausted => Self::ResourceExhausted(message),
            ErrorCode::OutOfRange => Self::OutOfRange(message),
            ErrorCode::AlreadyExists => Self::AlreadyExists(message),
            ErrorCode::Unavailable | ErrorCode::DeadlineExceeded | ErrorCode::Aborted => {
                Self::Unavailable(message)
            }
            ErrorCode::Unimplemented => Self::Unimplemented(message),
            _ => Self::Internal(format!("peer error ({:?}): {message}", err.code)),
        }
    }
}

impl From<DaemonError> for ConnectError {
    fn from(err: DaemonError) -> Self {
        match err {
            DaemonError::InvalidArgument(m) => Self::invalid_argument(m),
            DaemonError::NotFound(m) => Self::not_found(m),
            DaemonError::PermissionDenied(m) => Self::permission_denied(m),
            DaemonError::Unauthenticated(m) => Self::unauthenticated(m),
            DaemonError::FailedPrecondition(m) => Self::failed_precondition(m),
            DaemonError::ResourceExhausted(m) => Self::resource_exhausted(m),
            DaemonError::OutOfRange(m) => Self::out_of_range(m),
            DaemonError::AlreadyExists(m) => Self::already_exists(m),
            DaemonError::Unavailable(m) => Self::unavailable(m),
            DaemonError::Unimplemented(m) => Self::unimplemented(m),
            DaemonError::Internal(m) => {
                tracing::error!(error = %m, "internal daemon error");
                Self::internal(m)
            }
            DaemonError::Storage(StorageError::NotFound { entity, id }) => {
                Self::not_found(format!("{entity} `{id}` not found"))
            }
            DaemonError::Storage(StorageError::Core(e)) | DaemonError::Core(e) => match e {
                CoreError::TransportUnavailable { .. } => Self::failed_precondition(e.to_string()),
                CoreError::TerminalModeUnsupported => Self::unimplemented(e.to_string()),
                CoreError::InvalidId { .. } | CoreError::InvalidSlug { .. } => {
                    Self::invalid_argument(e.to_string())
                }
            },
            DaemonError::Storage(e) => {
                tracing::error!(error = %e, "storage failure");
                Self::internal(format!("storage failure: {e}"))
            }
            DaemonError::Runtime(e) => runtime_to_connect(&e),
        }
    }
}

#[cfg(test)]
mod tests {
    use connectrpc::ErrorCode;

    use super::*;

    #[test]
    fn maps_codes_per_protocol_doc() {
        let code = |e: DaemonError| ConnectError::from(e).code;
        assert_eq!(code(DaemonError::invalid("x")), ErrorCode::InvalidArgument);
        assert_eq!(
            code(DaemonError::OutOfRange("gap".into())),
            ErrorCode::OutOfRange
        );
        assert_eq!(
            code(DaemonError::ResourceExhausted("floor".into())),
            ErrorCode::ResourceExhausted
        );
        assert_eq!(
            code(
                RuntimeError::PathEscape {
                    root: "/a".into(),
                    requested: "/b".into()
                }
                .into()
            ),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            code(
                StorageError::NotFound {
                    entity: "session",
                    id: "x".into()
                }
                .into()
            ),
            ErrorCode::NotFound
        );
    }
}
