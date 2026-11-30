//! Human and machine output, plus Connect-code-aware error formatting and
//! exit codes (docs/standards/agent-prompt-template.md).

use anyhow::Error;
use soramux_sdk::SdkError;

/// Formats a typed SDK error as the one-line message shown to the agent.
#[must_use]
pub fn format_sdk_error(error: &SdkError) -> String {
    match error {
        SdkError::Unreachable(message) => {
            format!("soramuxd is not running or not reachable: {message}")
        }
        SdkError::Unauthenticated(_) => {
            "session token expired; ask the orchestrator to respawn".to_owned()
        }
        SdkError::PermissionDenied(message) => {
            format!("not allowed for this session: {message}")
        }
        SdkError::NotFound(message) => format!("no such session/project: {message}"),
        SdkError::InvalidArgument(message) => format!("usage error: {message}"),
        SdkError::ResourceExhausted(message) => format!("quota/rate limit: {message}"),
        SdkError::FailedPrecondition(message) => {
            format!("operation rejected: {message}")
        }
        SdkError::OutOfRange(message) => format!("value out of range: {message}"),
        SdkError::Unavailable(message) => {
            format!("daemon or peer unavailable: {message}")
        }
        SdkError::Rpc { code, message } => format!("RPC failed ({code}): {message}"),
    }
}

/// Formats any top-level application error, preserving typed SDK messages.
#[must_use]
pub fn format_error(error: &Error) -> String {
    if let Some(sdk) = error.downcast_ref::<SdkError>() {
        format_sdk_error(sdk)
    } else {
        error.to_string()
    }
}

/// Maps an error to a process exit code.
///
/// Usage errors exit `2` (matching clap); the named Connect classes get
/// distinct non-zero codes so scripts can branch without parsing stderr.
#[must_use]
pub fn exit_code(error: &Error) -> u8 {
    match error.downcast_ref::<SdkError>() {
        Some(SdkError::Rpc { .. }) | None => 1,
        Some(SdkError::InvalidArgument(_)) => 2,
        Some(SdkError::Unauthenticated(_)) => 3,
        Some(SdkError::PermissionDenied(_)) => 4,
        Some(SdkError::NotFound(_)) => 5,
        Some(SdkError::ResourceExhausted(_)) => 6,
        Some(SdkError::FailedPrecondition(_)) => 7,
        Some(SdkError::OutOfRange(_)) => 8,
        Some(SdkError::Unreachable(_) | SdkError::Unavailable(_)) => 9,
    }
}

/// Formats a byte count for human output.
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    reason = "human-readable size display, not arithmetic on exact byte counts"
)]
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.1} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdk_messages_follow_the_agent_contract() {
        assert_eq!(
            format_sdk_error(&SdkError::PermissionDenied("denied".into())),
            "not allowed for this session: denied"
        );
        assert_eq!(
            format_sdk_error(&SdkError::Unauthenticated("expired".into())),
            "session token expired; ask the orchestrator to respawn"
        );
        assert_eq!(
            format_sdk_error(&SdkError::NotFound("nope".into())),
            "no such session/project: nope"
        );
        assert_eq!(
            format_sdk_error(&SdkError::ResourceExhausted("429".into())),
            "quota/rate limit: 429"
        );
        assert_eq!(
            format_sdk_error(&SdkError::Unavailable("offline".into())),
            "daemon or peer unavailable: offline"
        );
        assert_eq!(
            format_sdk_error(&SdkError::InvalidArgument("bad flag".into())),
            "usage error: bad flag"
        );
    }

    #[test]
    fn exit_codes_are_distinct_and_nonzero() {
        let cases = [
            (SdkError::InvalidArgument("bad".into()), 2),
            (SdkError::Unauthenticated("expired".into()), 3),
            (SdkError::PermissionDenied("denied".into()), 4),
            (SdkError::NotFound("gone".into()), 5),
            (SdkError::ResourceExhausted("slow".into()), 6),
            (SdkError::FailedPrecondition("state".into()), 7),
            (SdkError::OutOfRange("range".into()), 8),
            (SdkError::Unreachable("down".into()), 9),
            (SdkError::Unavailable("offline".into()), 9),
            (
                SdkError::Rpc {
                    code: "internal".into(),
                    message: "boom".into(),
                },
                1,
            ),
        ];
        for (error, expected) in cases {
            let error = Error::new(error);
            assert_eq!(exit_code(&error), expected);
            assert_ne!(format_error(&error), "");
        }
        assert_eq!(exit_code(&anyhow::anyhow!("plain")), 1);
    }

    #[test]
    fn byte_formatting_is_readable() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.0 MiB");
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.0 GiB");
    }
}
