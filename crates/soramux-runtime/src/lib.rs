//! Agent runtimes (docs/architecture/runtime-isolation.md, docs/protocols/acp-integration.md).
//!
//! - [`acp`] (primary transport): drives agents over the Agent Client Protocol using the
//!   official `agent-client-protocol` crate (protocol v1), implementing the client side of
//!   `fs/*`, `terminal/*` and `session/request_permission` — always sandboxed to the session
//!   worktree.
//! - [`pty`] (fallback transport): `pty-process` (Unix) / `conpty` (Windows) behind a
//!   [`pty::PtyBackend`]. Never `portable-pty = "0.9"`.
//! - [`host`]: [`host::HostDriver`] (Phase 1); [`oci`]: [`oci::OciDriver`] (Phase 2) runs
//!   agents in rootless Podman / Docker containers via `bollard` over UDS / Named Pipe.
//! - [`worktree`]: `git worktree` operations under `<repo>/.worktree/`; [`workspace`]:
//!   read-only explorer/diff helpers; [`fs_sandbox`]: path confinement.
//! - [`profile_home`]: dual-tier provider home isolation; [`provider_status`]: live account and
//!   binary status probing plus local provider discovery (ADR 0012).
//! - [`integration`]: atomic copy materialization of the ADR 0015 managed skill bundle.
//!
//! Ledger: depends only on `soramux-core` / `soramux-proto`.

pub mod acp;
pub mod apple_container;
pub mod archive;
pub mod capability;
pub mod direct;
mod error;
pub mod fs_sandbox;
mod git;
pub mod host;
pub mod integration;
pub mod oci;
pub mod profile_home;
pub mod provider_status;
pub mod pty;
pub mod resolver;
pub mod workspace;
pub mod worktree;
pub mod wsl;

pub use error::RuntimeError;
pub use integration::{
    CliShimReport, HostScopeAction, HostSkillsReport, MANAGED_MARKER_FILE, ManagedMarker,
    MaterializeReport, SkillArtifact, cli_bin_shim_path, cli_bin_shim_state, ensure_cli_bin_shim,
    inspect_bundled_skills, install_host_skills, materialize_bundled_skills, remove_bundled_skills,
    uninstall_host_skills,
};
pub use profile_home::{
    ProfileSkillsReport, ProfileSkillsSpec, host_skill_subdir, host_skills_dir,
    isolated_skill_subdir, prepare_profile_skills, profile_skills_status, remove_profile_skills,
};

/// ACP protocol version soramuxd negotiates as a client (stable v1; v2 is preview).
pub const ACP_PROTOCOL_VERSION: u16 = 1;
