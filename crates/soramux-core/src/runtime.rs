//! Runtime abstractions implemented by `soramux-runtime`
//! (docs/architecture/runtime-isolation.md).
//!
//! Draft shapes: they will gain methods as Phase 1 lands, but the split is fixed —
//! drivers decide *where* an agent runs (host, Podman, ...), the transport decides
//! *how* soramuxd talks to it (ACP over stdio pipes, or a PTY).

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;

use crate::proto::AgentTransport;

/// Everything a driver needs to start an agent process. Pure data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    /// Program and arguments.
    pub argv: Vec<String>,
    /// Working directory (`<repo_root>/.worktree/<slug>` or the repo root).
    pub cwd: PathBuf,
    /// Fully sanitized environment (account isolation is applied before this point).
    pub env: BTreeMap<String, String>,
    /// ACP needs piped stdio; PTY needs a pseudo-terminal of the given size.
    pub transport: AgentTransport,
    /// Initial PTY size `(cols, rows)`; ignored for ACP.
    pub pty_size: (u16, u16),
}

/// Starts, inspects and tears down agent processes in one isolation environment.
pub trait RuntimeDriver: Send + Sync {
    /// Driver-specific handle to a running agent.
    type Process: Send;
    /// Driver-specific error type.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Prepares mounts/volumes/env for a session before spawn.
    fn prepare_env(&self, spec: &SpawnSpec)
    -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Spawns the agent described by `spec`.
    fn spawn_agent(
        &self,
        spec: SpawnSpec,
    ) -> impl Future<Output = Result<Self::Process, Self::Error>> + Send;

    /// Runs a helper command in the same isolation environment
    /// (backs ACP `terminal/create` and git helpers).
    fn exec_helper(
        &self,
        spec: SpawnSpec,
    ) -> impl Future<Output = Result<Self::Process, Self::Error>> + Send;

    /// Stops the process and releases driver resources.
    fn teardown(
        &self,
        process: Self::Process,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}
