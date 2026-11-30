//! Typed SDK errors mapped from ConnectRPC codes (docs/SPEC.md §5).

use connectrpc::{ConnectError, ErrorCode};
use soramux_transport::TransportError;

/// Errors surfaced by [`crate::SoramuxClient`].
///
/// ConnectRPC codes are mapped onto named variants so callers can branch on
/// the failure class without inspecting wire strings. Codes without a named
/// variant become [`SdkError::Rpc`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SdkError {
    /// The daemon is not running or the local socket / named pipe cannot be
    /// dialed.
    #[error("soramuxd is not running or not reachable: {0}")]
    Unreachable(String),

    /// The session token is missing, malformed or expired.
    #[error("session token is invalid or expired: {0}")]
    Unauthenticated(String),

    /// The scoped token does not authorize this operation.
    #[error("not allowed for this session: {0}")]
    PermissionDenied(String),

    /// The referenced session, project, worktree or ask does not exist.
    #[error("no such session/project: {0}")]
    NotFound(String),

    /// The request or a client-side configuration value is invalid.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// A quota or rate limit was hit.
    #[error("quota or rate limit exceeded: {0}")]
    ResourceExhausted(String),

    /// The operation is rejected by the current daemon state.
    #[error("operation not allowed in the current state: {0}")]
    FailedPrecondition(String),

    /// A value is outside the accepted range.
    #[error("value out of range: {0}")]
    OutOfRange(String),

    /// The daemon or a peered cluster is unavailable.
    #[error("daemon or peer unavailable: {0}")]
    Unavailable(String),

    /// Any other ConnectRPC failure, preserving the wire code.
    #[error("RPC failed ({code}): {message}")]
    Rpc {
        /// ConnectRPC code (`snake_case`, e.g. `internal`).
        code: String,
        /// Server-provided message.
        message: String,
    },
}

impl SdkError {
    /// Maps a generated-client [`ConnectError`] into a typed SDK error.
    #[must_use]
    pub fn from_connect(error: &ConnectError) -> Self {
        if let Some(source) = error.source_arc()
            && let Some(transport) = find_transport_error(source.as_ref())
        {
            match transport {
                TransportError::Connect { endpoint, source } => {
                    return Self::Unreachable(format!("{endpoint}: {source}"));
                }
                TransportError::Client(client) if client.is_connect() => {
                    return Self::Unreachable(transport.to_string());
                }
                _ => {}
            }
        }

        let message = error
            .message
            .clone()
            .unwrap_or_else(|| error.code.as_str().to_owned());
        match error.code {
            ErrorCode::Unauthenticated => Self::Unauthenticated(message),
            ErrorCode::PermissionDenied => Self::PermissionDenied(message),
            ErrorCode::NotFound => Self::NotFound(message),
            ErrorCode::InvalidArgument => Self::InvalidArgument(message),
            ErrorCode::ResourceExhausted => Self::ResourceExhausted(message),
            ErrorCode::FailedPrecondition => Self::FailedPrecondition(message),
            ErrorCode::OutOfRange => Self::OutOfRange(message),
            ErrorCode::Unavailable => Self::Unavailable(message),
            other => Self::Rpc {
                code: other.as_str().to_owned(),
                message,
            },
        }
    }

    /// Maps a transport-layer error that never reached the RPC layer.
    #[must_use]
    pub fn from_transport(error: &TransportError) -> Self {
        match error {
            TransportError::Connect { endpoint, source } => {
                Self::Unreachable(format!("{endpoint}: {source}"))
            }
            other => Self::Unavailable(other.to_string()),
        }
    }
}

impl From<ConnectError> for SdkError {
    fn from(error: ConnectError) -> Self {
        Self::from_connect(&error)
    }
}

impl From<TransportError> for SdkError {
    fn from(error: TransportError) -> Self {
        Self::from_transport(&error)
    }
}

/// Walks an error's source chain looking for the local transport error.
///
/// Prefers a [`TransportError::Connect`] over an outer
/// [`TransportError::Client`] wrapper so a missing socket is reported as
/// [`SdkError::Unreachable`] rather than a generic HTTP client failure.
fn find_transport_error<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a TransportError> {
    let mut current = Some(error);
    let mut fallback = None;
    while let Some(candidate) = current {
        if let Some(transport) = candidate.downcast_ref::<TransportError>() {
            if matches!(transport, TransportError::Connect { .. }) {
                return Some(transport);
            }
            fallback.get_or_insert(transport);
        }
        current = candidate.source();
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_each_named_connect_code() {
        let cases = [
            (
                ErrorCode::Unauthenticated,
                "expired",
                SdkError::Unauthenticated("expired".into()),
            ),
            (
                ErrorCode::PermissionDenied,
                "denied",
                SdkError::PermissionDenied("denied".into()),
            ),
            (
                ErrorCode::NotFound,
                "gone",
                SdkError::NotFound("gone".into()),
            ),
            (
                ErrorCode::InvalidArgument,
                "bad",
                SdkError::InvalidArgument("bad".into()),
            ),
            (
                ErrorCode::ResourceExhausted,
                "slow down",
                SdkError::ResourceExhausted("slow down".into()),
            ),
            (
                ErrorCode::FailedPrecondition,
                "wrong state",
                SdkError::FailedPrecondition("wrong state".into()),
            ),
            (
                ErrorCode::OutOfRange,
                "too big",
                SdkError::OutOfRange("too big".into()),
            ),
            (
                ErrorCode::Unavailable,
                "offline",
                SdkError::Unavailable("offline".into()),
            ),
        ];
        for (code, message, expected) in cases {
            let error = ConnectError::new(code, message);
            assert_eq!(SdkError::from_connect(&error), expected);
        }
    }

    #[test]
    fn unknown_connect_code_is_preserved_as_rpc() {
        let error = ConnectError::internal("boom");
        assert_eq!(
            SdkError::from_connect(&error),
            SdkError::Rpc {
                code: "internal".into(),
                message: "boom".into(),
            }
        );
    }
}
