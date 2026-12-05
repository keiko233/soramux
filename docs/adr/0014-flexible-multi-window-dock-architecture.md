# ADR 0014: Adobe-grade multi-window dock architecture, EventHub multiplexing, and native-first workspace sync

## Context

The Web UI currently renders each session as a fixed three-column layout (project sidebar, transcript column, and a `400px` same-origin inspector iframe hosting Changes/Context/Files/Terminal; [ADR 0007](./0007-multi-window-ui-architecture.md)). An earlier prototype branch attempted to add drag-to-dock by booting four persistent per-panel iframes behind a hand-rolled layout tree and `react-resizable-panels`. That design ran into four structural problems:

1. **HTTP/1.1 connection-pool starvation (`soramuxd --web`).** The `--web` loopback bridge serves cleartext HTTP/1.1 (`http://127.0.0.1:<port>`), where browsers enforce a strict 6-connection limit per origin. Giving every window/iframe its own `EventStreamManager` (`WatchEvents` server stream) consumes 5/6 slots on a single session page; opening Settings or a `window.open` pop-out deadlocks all unary RPCs and asset requests.
2. **Limited docking freedom.** Hand-rolling a layout tree with outer-edge drop zones only (`left`/`top`/`bottom`) and a permanently pinned `transcript` prevented nested per-panel splits, tab reordering, closing/reopening panels, in-window floating panels, multi-session side-by-side layouts, and workspace presets.
3. **Broken `window.open` pop-out communication and token exposure.** `WindowBus` directed messaging checked only `window.parent !== window`, breaking top-level `window.open` pop-outs (`window.opener`). Passing `#token=…` in pop-out URLs would expose the loopback bearer token in the visible browser address bar.
4. **Missing backend coordination for multi-window and future native clients.** Multiple attached views of one PTY fight over `PtyResize`, every window independently guesses git/workspace changes from raw ACP JSON (multiplying `GetGitStatus`/`ListDirectory` calls), and workspace layout presets had no daemon-backed persistence contract for future native desktop clients.

The full specification lives in [docs/architecture/flexible-multi-window-dock.md](../architecture/flexible-multi-window-dock.md). `docs/adr/README.md` requires an ADR for all protobuf contract changes and major UI architecture decisions.

## Decision

We will adopt a unified, native-first multi-window docking architecture across Web UI and daemon:

1. **In-window docking engine: `dockview-react` (`8.11.1`, MIT, zero-dependency core, React 19 compatible).**
   - In-window docked and floating panels (`transcript`, `changes`, `context`, `files`, `terminal`, plus extensible `iframe` panels for isolated external/preview content) render directly inside the hosting window's React root and shared `QueryClient` via `DockviewReact` (`renderer: "always"` for stateful panels such as `terminal`).
   - Supports arbitrary nested splits (all 4 edges + center tab merge on any panel, including `transcript`), tab reordering, panel close/reopen, multi-instance panels, in-window floating groups, and named Adobe-style workspace presets (`Default`, `Review`, `Terminal Focus`, plus user-saved presets).
   - Eliminates the four redundant per-panel iframes inside a single browser window while keeping dedicated standalone routes (`/(popout)/window/$windowId`) for `window.open` pop-out windows and future native desktop windows.

2. **Frontend `WatchEvents` multiplexing via `EventHub`.**
   - Introduce `packages/web-ui/src/api/event-hub.ts` backed by a `SharedWorker` (`event-hub.worker.ts`) with a `navigator.locks` + `BroadcastChannel` Leader Election fallback for browsers/contexts without `SharedWorker`.
   - The entire browser origin maintains **at most one** active `WatchEvents` HTTP/1.1 stream across the main window, all `window.open` pop-outs, and all same-origin iframes (such as the Settings dialog), multiplexing `DaemonEvent` and resync signals with per-window subscription filtering.

3. **Unified cross-window / iframe control plane (`WindowBridge`).**
   - Replace ad-hoc `window.parent.postMessage` checks with `packages/web-ui/src/platform/window-bridge.ts`: every browsing context owns a `windowId` and `workspaceId` and establishes a dedicated `MessageChannel` (`MessagePort`) with its host regardless of whether it is an embedded `iframe` (`window.parent`) or a `window.open` pop-out (`window.opener`).
   - `window.open` pop-outs open clean URLs without `#token=…` and receive the loopback bearer token in memory over the verified same-origin `MessagePort` handshake.
   - Pop-out windows mount a lightweight `DockviewReact` sub-workspace, support cross-window tab drag-and-drop (`application/x-soramux-dock-item` + `panel:claim`), and automatically re-dock panels on `pagehide` or `popup.closed` detection.

4. **Additive Protobuf & Daemon contract (Web + Native parity).**
   - **`proto/soramux/v1/pty.proto` + `ws_pty.rs` + `pty_io.rs`**: Add `PtyAttachRole` (`CONTROLLER` / `OBSERVER`), `AuthHandshake` fields (`role = 4`, `client_id = 5`, `take_control = 6`), `WsClientFrame.claim_control = 5`, `AuthAck` fields (`granted_role = 3`, `controller_client_id = 4`), and `WsServerFrame.control_changed = 6` (`PtyControlChanged`). Only the active controller's `PtyResize` updates PTY dimensions; observers receive output read-only; focus or pop-out handoff claims control cleanly without killing other attached views. Legacy clients omitting the new fields remain fully backward-compatible controllers.
   - **`proto/soramux/v1/workspace.proto` & `session.proto`**:
     - Add `WorkspaceInvalidationKind` and `WorkspaceInvalidated` (`DaemonEvent.workspace_invalidated = 23`), routed per `session_id` by `EventBusActor` and emitted by the daemon on turn completion and mutating tool completion so Web `EventHub` and future native clients refresh git/file state once instead of scraping ACP JSON per window.
     - Add daemon-persisted `WorkspaceLayoutPreset` CRUD RPCs on `WorkspaceService` (`ListWorkspaceLayouts`, `SaveWorkspaceLayout`, `DeleteWorkspaceLayout`; operator-only, denied to scoped agent tokens), SQLite migration `0009_workspace_layouts.sql` (`WorkspaceLayoutStore` in `soramux-core` / `soramux-storage`), and `DaemonEvent.workspace_layout_changed = 24` so Web and future native clients share versioned workspace layout presets.

## Alternatives considered

1. **Keep hand-rolled layout tree + `react-resizable-panels` + 4 persistent panel iframes.**
   - _Why it lost:_ Exhausts browser HTTP/1.1 6-connection pool on `--web`, lacks nested splits/floating groups/presets, causes iframe coordinate lag during resize, and breaks `window.open` pop-out communication and token hygiene.
2. **Use `flexlayout-react` or `rc-dock` instead of `dockview-react`.**
   - _Why it lost:_ `dockview-react` has zero runtime dependencies outside `dockview-core`, first-class React 19 peer support, built-in floating groups, popout group primitives, `renderer: "always"` state retention, and full JSON serialization/deserialization cleanly adaptable to our daemon-synced preset schema.
3. **Require HTTPS + HTTP/2 on `soramuxd --web` to raise the 6-connection limit.**
   - _Why it lost:_ Local self-signed certificates introduce severe browser trust friction (`NET::ERR_CERT_AUTHORITY_INVALID`) and still waste daemon/client CPU duplicating `WatchEvents` streams across N windows. `EventHub` solves both connection limits and duplicated work cleanly over plain loopback HTTP/1.1.
4. **Store workspace presets exclusively in browser `localStorage`.**
   - _Why it lost:_ Cannot be shared across browser profiles or future native desktop clients (Phase 4). Keeping `localStorage` as an instant cache/fallback backed by daemon `WorkspaceService` presets serves both Web and Native clients cleanly.

## Consequences

- **Positive:**
  - Single `WatchEvents` stream per browser origin regardless of open pop-outs or iframes, eliminating HTTP/1.1 connection starvation.
  - Full Adobe-style docking freedom (arbitrary nested splits, floating panels, multi-window `window.open` pop-outs, cross-window drag-and-drop, named presets) with zero iframe resize lag.
  - Clean `window.open` URLs with no `#token=` address-bar exposure.
  - Authoritative backend primitives (`PtyAttachRole`/`claim_control`, `WorkspaceInvalidated`, `WorkspaceLayoutPreset`) directly reusable by future native desktop/mobile clients without Web-specific coupling.
- **Negative / Obligations:**
  - `dockview-react` styles must be themed to match soramux design tokens (zero-radius dark surfaces, semantic borders/accent indicators).
  - `EventHub` requires careful fallback testing for environments where `SharedWorker` is unavailable (e.g. `happy-dom` tests, Safari private contexts).
  - All new RPCs and proto messages remain strictly additive so `pnpm proto:breaking` against `main` passes.
  - Amends [ADR 0007](./0007-multi-window-ui-architecture.md) for session inspector hosting (in-window panels render in the host root via `DockviewReact`; pop-out windows use `/(popout)/window/$windowId` and `WindowBridge`).

## Status

`Proposed` — amends [ADR 0007](./0007-multi-window-ui-architecture.md).

## Date

`2026-12-05`
