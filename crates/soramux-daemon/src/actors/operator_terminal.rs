//! `OperatorTerminalActor`: on-demand interactive operator shell PTY for a session
//! (docs/architecture/acp-provider-resolution-and-terminal-mode.md §5.3.3,
//! docs/architecture/actor-supervision.md).

/// Messages accepted by `OperatorTerminalActor`.
#[derive(Debug)]
pub enum OperatorTerminalMsg {
    /// Notification from `PtyIoActor` when the number of attached WebSocket clients changes.
    ClientsChanged {
        /// Current number of attached clients.
        count: usize,
    },
    /// Notification from `PtyIoActor` when the shell process exits.
    ShellExited {
        /// Exit code (`-1` when killed by a signal).
        exit_code: i32,
    },
}
