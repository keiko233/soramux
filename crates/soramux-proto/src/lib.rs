//! Generated protobuf message types ([`buffa`]) and ConnectRPC service stubs for `soramux.v1`.
//!
//! The `.proto` files under `proto/soramux/v1/` are the canonical contract.
//! **Never edit `src/generated/` by hand** — run `pnpm proto:gen` at the repo root
//! (see `docs/adr/0005-proto-codegen-pipeline.md`).
//!
//! - [`proto`] / [`v1`]: message types, always available (pure, no I/O dependencies).
//! - [`connect`]: service traits and clients, behind the default `connect` feature.

// `rustfmt::skip`: generated files stay byte-identical to `buf generate` output (CI drift check).
#[rustfmt::skip]
#[path = "generated/buffa/mod.rs"]
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::restriction,
    missing_debug_implementations,
    rust_2018_idioms,
    unused_qualifications,
    reason = "generated code"
)]
pub mod proto;

#[cfg(feature = "connect")]
#[rustfmt::skip]
#[path = "generated/connect/mod.rs"]
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::restriction,
    missing_debug_implementations,
    rust_2018_idioms,
    unused_qualifications,
    reason = "generated code"
)]
pub mod connect;

pub use proto::soramux::v1;
