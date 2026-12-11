//! Pure soramux domain types and traits.
//!
//! Ledger rule (CI-enforced by `cargo xtask ledger`): this crate has **zero I/O,
//! async-runtime or network dependencies**. It may depend on `soramux-proto`
//! only with default features off (message types, no ConnectRPC).
//! Concrete implementations live in `soramux-storage`, `soramux-transport` and
//! `soramux-runtime`; only `soramux-daemon` wires them together.

pub mod agent;
pub mod attachment;
pub mod auth;
pub mod capability;
pub mod cron;
pub mod error;
pub mod ids;
pub mod integration;
pub mod orchestration;
pub mod prompt;
pub mod runtime;
pub mod storage;
pub mod workspace_layout;
pub mod worktree;

pub use error::CoreError;
pub use soramux_proto::v1 as proto;
