//! Typed domain errors. Library crates use `thiserror`; only binaries may use `anyhow`.

/// Errors produced by pure domain logic.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CoreError {
    /// A request payload failed domain validation.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// An identifier failed validation.
    #[error("invalid {kind} id `{value}`: {reason}")]
    InvalidId {
        /// Which id type (e.g. `session`).
        kind: &'static str,
        /// The rejected input.
        value: String,
        /// Human-readable reason.
        reason: &'static str,
    },

    /// A worktree slug failed validation.
    #[error("invalid worktree slug `{slug}`: {reason}")]
    InvalidSlug {
        /// The rejected slug.
        slug: String,
        /// Human-readable reason.
        reason: &'static str,
    },

    /// The requested agent transport is not available for the provider.
    #[error("agent provider `{provider}` has no {transport} entrypoint")]
    TransportUnavailable {
        /// Provider display name.
        provider: &'static str,
        /// `"ACP"` or `"PTY"`.
        transport: &'static str,
    },
}
