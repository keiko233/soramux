//! UI-agnostic typed Rust client for soramuxd.
//!
//! Consumed by `soramux-cli`, future native desktop/mobile clients and daemon-to-daemon
//! peer RPC. Re-exports the generated contract so consumers need a single dependency.

pub use soramux_core::ids::ClusterId;
pub use soramux_proto::{connect, v1};

/// SDK errors.
#[derive(Debug, thiserror::Error)]
pub enum SdkError {
    /// The daemon is not reachable on the local endpoint.
    #[error("soramuxd is not running or not reachable: {0}")]
    Unreachable(String),
    /// Feature not implemented yet in this scaffolding phase.
    #[error("not implemented yet: {0}")]
    NotImplemented(&'static str),
}
