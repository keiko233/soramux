//! The `ractor` supervision tree (docs/architecture/actor-supervision.md).
//!
//! ```text
//! RootSupervisor (OneForOne)
//! ├── EventBusActor
//! ├── PeerRegistryActor
//! ├── AccountQuotaActor
//! ├── AgentCatalogActor
//! ├── CapabilityRegistryActor
//! ├── UsageScannerActor
//! ├── WorktreeManagerActor
//! ├── CoordinationActor
//! └── SessionSupervisor (OneForOne)
//!     └── SessionActor [1 per session] — ACP pump task (primary) or PtyIoActor (fallback)
//! ```

pub mod account;
pub mod capability;
pub mod catalog;
pub mod coordination;
pub mod event_bus;
pub mod operator_terminal;
pub mod peer;
pub mod pty_io;
pub mod root;
pub mod session;
pub mod session_supervisor;
pub mod usage;
pub mod worktree;

use soramux_core::proto::{Session, SessionStatus};

/// The session's status (`UNSPECIFIED` for unknown wire values).
#[must_use]
pub fn status_of(session: &Session) -> SessionStatus {
    session
        .status
        .as_known()
        .unwrap_or(SessionStatus::SESSION_STATUS_UNSPECIFIED)
}

/// Whether `status` is terminal (`STOPPED`, `COMPLETED`, `FAILED`).
#[must_use]
pub fn is_terminal_status(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::SESSION_STATUS_STOPPED
            | SessionStatus::SESSION_STATUS_COMPLETED
            | SessionStatus::SESSION_STATUS_FAILED
    )
}

/// Whether `session` is in a terminal status.
#[must_use]
pub fn is_terminal(session: &Session) -> bool {
    is_terminal_status(status_of(session))
}
