//! UI-agnostic typed Rust client for soramuxd.
//!
//! `SoramuxClient` wraps the generated ConnectRPC clients for all five Phase 1
//! services over the zero-port local IPC transport
//! ([`soramux_transport::LocalConnector`]). It attaches the `x-cluster-id`
//! routing header and, when configured, `Authorization: Bearer <session
//! token>` to every RPC, and maps Connect error codes into typed [`SdkError`]
//! variants so the CLI, MCP server and future native clients can branch
//! without string matching.
//!
//! Consumed by `soramux-cli`, future native desktop/mobile clients and
//! daemon-to-daemon peer RPC. See docs/SPEC.md §3.3, §5 and §6.3, and
//! docs/standards/architecture-ledger.md.

mod client;
mod config;
mod error;
mod events;
mod pty;
mod requests;
mod transcript;

pub use client::SoramuxClient;
pub use config::{SoramuxClientConfig, endpoint_from_socket_arg};
pub use error::SdkError;
pub use events::{
    EventStreamConfig, EventStreamSignal, adapter_install_finished, install_agent_adapter_and_wait,
    spawn_event_stream,
};
pub use pty::{PtyAttachOptions, PtyConnection, terminal_pty_kind};
pub use requests::{create_session_request_with_provider, delegate_request_with_provider};
pub use transcript::{ContentKind, TranscriptEntry, TranscriptState};

pub use soramux_core::ids::ClusterId;
pub use soramux_proto::{connect, v1};
pub use soramux_transport::{
    LocalConnector, LocalEndpoint, LocalListener, LocalProtocol, PeerPublicKey, TransportError,
    default_endpoint,
};
