//! Agent runtimes (docs/architecture/runtime-isolation.md, docs/protocols/acp-integration.md).
//!
//! - **ACP client** (primary transport): drives agents over the Agent Client
//!   Protocol using the official `agent-client-protocol` crate (protocol v1),
//!   implementing the client side of `fs/*`, `terminal/*` and
//!   `session/request_permission` — always sandboxed to the session worktree.
//! - **PTY** (fallback transport): `pty-process` (Unix) / `conpty` (Windows) behind
//!   a `PtyBackend`. Never `portable-pty = "0.9"`.
//! - **Drivers**: `HostDriver` (Phase 1), `OciDriver` via `bollard` (Phase 2), ...
//! - **Worktrees**: `git worktree` operations under `<repo>/.worktree/`.
//!
//! Ledger: depends only on `soramux-core` / `soramux-proto`.

/// ACP protocol version soramuxd negotiates as a client (stable v1; v2 is preview).
pub const ACP_PROTOCOL_VERSION: u16 = 1;

/// Runtime-layer errors.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// A domain invariant was violated (bad slug, unavailable transport, ...).
    #[error(transparent)]
    Core(#[from] soramux_core::CoreError),
}
