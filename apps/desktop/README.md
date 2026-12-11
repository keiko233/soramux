# soramux Desktop Shell (`apps/desktop`)

Native OS window wrapper for `@soramux/web-ui` built on **Tauri 2** (`ADR 0021`).

## Zero-Port Local IPC Architecture

- **No open TCP ports**: The Tauri shell registers a custom `soramux-ipc://localhost/*` URI scheme handler in Rust and forwards all ConnectRPC unary/server-streaming requests directly to `soramuxd`'s OS-authenticated Unix Domain Socket (`$XDG_RUNTIME_DIR/soramux/soramux.sock`) or Windows Named Pipe (`\\.\pipe\soramux-<sid>`) via `soramux-transport::LocalConnector`.
- **Managed Daemon Lifecycle**: Auto-spawns `soramuxd` on startup if no local socket responds to `ClusterService/GetClusterInfo`, and surfaces active `SESSION_STATUS_WAITING_ASK` counts in the OS system tray.
- **Standalone Workspace**: `src-tauri/Cargo.toml` defines its own `[workspace]` boundary so headless Linux server/CI builds of `soramuxd` and `soramux` never require `webkit2gtk` or desktop GUI libraries.
