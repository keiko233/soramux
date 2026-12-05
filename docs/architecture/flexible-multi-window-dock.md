# Flexible Multi-Window Docking, EventHub & Native-First Workspace Spec

> Status: Proposed · Canonical source: `docs/SPEC.md` §1.3, §4.1, §5, §6 · Related: [ADR 0007](../adr/0007-multi-window-ui-architecture.md), [ADR 0010](../adr/0010-acp-provider-resolution-and-terminal-mode.md), [ADR 0014](../adr/0014-flexible-multi-window-dock-architecture.md)

This specification defines soramux's Adobe-grade flexible window docking system, `window.open` pop-out sub-workspaces, unified cross-window/iframe communication (`WindowBridge`), single-connection `WatchEvents` multiplexing (`EventHub`), and the supporting additive backend contracts designed for both the Phase 2 Web UI and future Phase 4 native desktop/mobile clients.

---

## 1. Design Principles & Non-Negotiables

1. **Adobe-grade docking freedom inside every window:**
   - Any workspace panel (`transcript`, `changes`, `context`, `files`, `terminal`, and extensible `iframe` preview panels) can be dragged to **any edge (`left`, `right`, `top`, `bottom`) or center tab group of any other panel**, producing arbitrary nested grids.
   - Users can reorder tabs within a group, close/reopen panels, detach panels into **in-window floating groups** (draggable & resizable overlays), maximize a group, and switch/save/reset **named workspace presets** (`Default`, `Review`, `Terminal Focus`, plus custom presets).
   - No full-screen black scrim during drag; show crisp edge/tab drop indicators styled with soramux design tokens.
2. **First-class `window.open` pop-out windows (Multi-Monitor Sub-Workspaces):**
   - Any panel (or tab group) can be popped out into a standalone OS browser window via synchronous user click (`Pop out` button / tab menu) so browser popup blockers never intercept it.
   - Pop-out windows are themselves lightweight `DockviewReact` hosts: users can drag additional tabs from the main window (or another pop-out) directly into an existing pop-out window, or drag tabs back into the main window.
   - Pop-out URLs are **clean** (`/window/$windowId`); the `--web` loopback bearer token is **never** placed in a `window.open` address bar `#token=` fragment.
   - Closing a pop-out window (`pagehide`) or crashing it (`popup.closed` heartbeat) cleanly re-docks its panels back to the main workspace without losing session context.
3. **One `WatchEvents` connection per browser origin (`EventHub`):**
   - Because `soramuxd --web` serves HTTP/1.1 (`http://127.0.0.1:<port>`), browsers cap concurrent connections at 6 per origin.
   - All windows (Main + N `window.open` pop-outs + M same-origin iframes such as Settings) share **exactly one** `WatchEvents` server stream via `SharedWorker` (with `navigator.locks` + `BroadcastChannel` Leader Election fallback).
4. **Native-first backend & portability boundary:**
   - Domain components (`src/features/*`) never touch `iframe`, `window.open`, `MessageChannel`, `SharedWorker`, `BroadcastChannel`, or `localStorage` directly; all window/bus/transport mechanics live behind `src/platform/` and `src/api/`.
   - Backend additions (`PtyAttachRole` + `claim_control`, `WorkspaceInvalidated`, `WorkspaceLayoutPreset` CRUD + `WorkspaceLayoutChanged`) are pure protobuf/ConnectRPC/WebSocket contracts usable identically by Web UI and future native clients (GPUI/Tauri/desktop/mobile).
5. **No unnecessary per-panel iframes:**
   - Docked and floating panels inside the same browser window render directly in that window's React tree using `dockview-react` (`renderer: "always"` for stateful panels like `terminal`).
   - Same-origin iframes remain reserved for genuinely isolated surfaces (Settings dialog window, optional embedded web preview panels), using the exact same `WindowBridge` protocol as `window.open` pop-outs.

---

## 2. Backend Contract & Daemon Design (Web + Native Parity)

All protobuf changes are strictly additive (`pnpm proto:lint` and `buf breaking` clean against `main`).

### 2.1 PTY Multi-View Ownership (`proto/soramux/v1/pty.proto`)

```protobuf
// Controls whether a /ws/pty client may write stdin / resize the PTY or only observe output.
enum PtyAttachRole {
  PTY_ATTACH_ROLE_UNSPECIFIED = 0; // Backward-compatible default: treated as CONTROLLER with take_control = true
  PTY_ATTACH_ROLE_CONTROLLER = 1;  // May write stdin and resize when holding active resize control
  PTY_ATTACH_ROLE_OBSERVER = 2;    // Read-only stream (stdout + exited + ping/pong); stdin/resize rejected
}

message AuthHandshake {
  string bearer_token = 1;
  bool replay_scrollback = 2;
  PtyKind kind = 3;
  PtyAttachRole role = 4;
  string client_id = 5;     // Stable per-window/panel client id; daemon assigns one if empty
  bool take_control = 6;    // When role is CONTROLLER, immediately claim active resize control
}

message AuthAck {
  bool ok = 1;
  string message = 2;
  PtyAttachRole granted_role = 3;
  string controller_client_id = 4; // Client id currently holding PTY resize control
}

message PtyControlChanged {
  string controller_client_id = 1;
  uint32 cols = 2;
  uint32 rows = 3;
}
```

Extensions to `WsClientFrame` and `WsServerFrame`:

- `WsClientFrame.payload`: add `bool claim_control = 5;` — allows a `CONTROLLER` client (for example on window focus or after pop-out handoff) to take resize control without reconnecting.
- `WsServerFrame.payload`: add `PtyControlChanged control_changed = 6;` — broadcast to all attached sockets whenever active resize control or authoritative `(cols, rows)` changes.

#### Daemon Semantics (`crates/soramux-daemon/src/actors/pty_io.rs` & `rpc/ws_pty.rs`)

1. **Backward compatibility:** When `AuthHandshake.role == PTY_ATTACH_ROLE_UNSPECIFIED`, resolve `granted_role = PTY_ATTACH_ROLE_CONTROLLER` and treat `take_control = true` so existing CLI/SDK/Web clients behave unchanged.
2. **Client ID assignment:** If `client_id` is empty, generate a unique server-side id (`sub-<id>`).
3. **Active resize controller arbitration:**
   - `PtyIoState` tracks `controller_subscriber_id: Option<u64>`, `controller_client_id: Option<String>`, and `last_size: Option<(u32, u32)>`.
   - When a `CONTROLLER` attaches with `take_control = true` (or when no controller is currently assigned), it becomes the active controller and `PtyControlChanged` is fanned out to all subscribers.
   - When an `OBSERVER` sends `StdinData` or `Resize`, the daemon does **not** apply it to the PTY and returns a non-fatal `WsServerFrame::Error("observer cannot write or resize PTY")` without closing the socket.
   - When a non-controlling `CONTROLLER` sends `Resize`, the daemon ignores the resize (no-op, returning `Ok(())` without mutating PTY dimensions) so background/unfocused windows never fight over terminal rows/cols. Sending `ClaimControl(true)` promotes that `CONTROLLER` to active controller and fans out `PtyControlChanged`.
   - When the active controller detaches, the daemon promotes the most recently attached remaining `CONTROLLER` (if any) and broadcasts `PtyControlChanged` (or clears controller to `""` if none remain).
4. **Cross-cluster federation relay:** `ws_pty.rs::relay_remote` continues relaying `WsClientFrame` / `WsServerFrame` verbatim, rewriting only the loopback web bearer token in `AuthHandshake` while preserving `role`, `client_id`, `take_control`, `claim_control`, and `control_changed`.

### 2.2 Authoritative Workspace Invalidation Event (`workspace.proto` & `session.proto`)

In `proto/soramux/v1/workspace.proto`:

```protobuf
enum WorkspaceInvalidationKind {
  WORKSPACE_INVALIDATION_KIND_UNSPECIFIED = 0;
  WORKSPACE_INVALIDATION_KIND_GIT_STATUS = 1;
  WORKSPACE_INVALIDATION_KIND_FILES = 2;
  WORKSPACE_INVALIDATION_KIND_PR_STATUS = 3;
}

message WorkspaceInvalidated {
  string session_id = 1;
  repeated WorkspaceInvalidationKind kinds = 2;
  string reason = 3; // e.g. "turn_ended", "tool_completed", "worktree_updated"
}
```

In `proto/soramux/v1/session.proto` (importing `soramux/v1/workspace.proto`):

- `DaemonEvent.payload`: add `WorkspaceInvalidated workspace_invalidated = 23;`

#### Daemon Semantics (`event_bus.rs` & `actors/session.rs`)

- `EventBusActor::concerned_sessions` maps `Payload::WorkspaceInvalidated(w)` to `Some(vec![w.session_id.clone()])` so filtered `WatchEvents` streams receive only relevant sessions.
- `SessionActor` publishes `WorkspaceInvalidated` with `[GIT_STATUS, FILES, PR_STATUS]` when:
  - a prompt turn completes (`TurnEnded` emitted), or
  - an ACP `tool_call` / `tool_call_update` reaches `status == "completed"` (coalesced/debounced inside the actor or lightweight per completed tool so we never flood the event log on streaming chunks).

### 2.3 Daemon-Synced Workspace Layout Presets (`workspace.proto`, `session.proto`, SQLite `0009`)

Enables both Web UI and future native clients (GPUI/Tauri/desktop/mobile) to persist, share, and live-sync named workspace layouts.

In `proto/soramux/v1/workspace.proto`:

```protobuf
// Add to WorkspaceService (operator-only; denied to scoped agent tokens):
//   rpc ListWorkspaceLayouts(ListWorkspaceLayoutsRequest) returns (ListWorkspaceLayoutsResponse);
//   rpc SaveWorkspaceLayout(SaveWorkspaceLayoutRequest) returns (WorkspaceLayoutPreset);
//   rpc DeleteWorkspaceLayout(DeleteWorkspaceLayoutRequest) returns (Empty);

message WorkspaceLayoutPreset {
  string preset_id = 1;       // Stable slug or UUIDv7 (e.g. "default", "review", or user id)
  string name = 2;            // Human-readable label (1..=80 chars)
  string scope = 3;           // "global" | "project:<project_id>" | "session:<session_id>"
  string client_kind = 4;     // "web" | "native" | "universal"
  uint32 schema_version = 5;  // Layout JSON schema version (currently 1)
  string layout_json = 6;     // Validated JSON string (max 256 KiB)
  bool is_default = 7;        // At most one default per (scope, client_kind)
  int64 updated_unix_ms = 8;
}

message ListWorkspaceLayoutsRequest {
  string scope = 1;       // Optional filter; empty returns all scopes
  string client_kind = 2; // Optional filter; empty returns all client kinds
}

message ListWorkspaceLayoutsResponse {
  repeated WorkspaceLayoutPreset presets = 1;
}

message SaveWorkspaceLayoutRequest {
  string preset_id = 1;       // Empty = daemon assigns UUIDv7; non-empty = upsert
  string name = 2;
  string scope = 3;           // Defaults to "global" when empty
  string client_kind = 4;     // Defaults to "web" when empty
  uint32 schema_version = 5;  // Must be >= 1
  string layout_json = 6;     // Must be valid JSON and <= 262144 bytes
  bool is_default = 7;
}

message DeleteWorkspaceLayoutRequest {
  string preset_id = 1;
}

message WorkspaceLayoutChanged {
  string preset_id = 1;
  string scope = 2;
  string client_kind = 3;
  bool deleted = 4;
  WorkspaceLayoutPreset preset = 5; // Populated when deleted == false
}
```

In `proto/soramux/v1/session.proto`:

- `DaemonEvent.payload`: add `WorkspaceLayoutChanged workspace_layout_changed = 24;`
- `EventBusActor::concerned_sessions` maps `Payload::WorkspaceLayoutChanged(_)` to `None` (broadcast to all operator clients).

#### Authorization & Validation (`soramux-core`)

- `ListWorkspaceLayouts`, `SaveWorkspaceLayout`, and `DeleteWorkspaceLayout` are **operator-only** (explicitly excluded from `AGENT_ALLOWED_PROCEDURES` in `crates/soramux-core/src/auth.rs`, with unit tests verifying denial).
- Validation constants in `soramux-core`:
  - `MAX_LAYOUT_JSON_BYTES = 256 * 1024`
  - `MAX_LAYOUT_NAME_CHARS = 80`
  - `MAX_LAYOUT_PRESET_ID_CHARS = 64` (ASCII alphanumeric, `-`, `_`)
  - Valid `scope`: `"global"`, `"project:<non-empty>"`, or `"session:<non-empty>"`.
  - Valid `client_kind`: `"web"`, `"native"`, or `"universal"`.
  - `layout_json` must parse as valid JSON (`serde_json::from_str::<serde_json::Value>`).

#### Storage Schema (`crates/soramux-storage/migrations/0009_workspace_layouts.sql`)

```sql
-- SPDX-License-Identifier: AGPL-3.0-or-later

CREATE TABLE workspace_layouts (
  preset_id      TEXT PRIMARY KEY,
  name           TEXT NOT NULL,
  scope          TEXT NOT NULL,
  client_kind    TEXT NOT NULL,
  schema_version INTEGER NOT NULL,
  layout_json    TEXT NOT NULL,
  is_default     INTEGER NOT NULL DEFAULT 0,
  updated_unix_ms INTEGER NOT NULL
);

CREATE INDEX idx_workspace_layouts_scope_client
  ON workspace_layouts (scope, client_kind, updated_unix_ms DESC);
```

When saving with `is_default = true`, clear `is_default = 0` on sibling rows with the same `(scope, client_kind)` inside a single SQLite transaction.

---

## 3. Frontend Event Multiplexing (`EventHub`)

Location: `packages/web-ui/src/api/event-hub.ts` and `packages/web-ui/src/api/event-hub.worker.ts`.

### 3.1 Architecture

1. **Primary mode (`SharedWorker`):**
   - Every browsing context connects to `new SharedWorker(new URL("./event-hub.worker.ts", import.meta.url), { type: "module", name: "soramux-event-hub" })`.
   - The worker runs a single `EventStreamManager` (per active `clusterId`) using ConnectRPC `WatchEvents`.
   - Auth bootstrap: connecting windows send `{ type: "hub:auth", token, clusterId }` over their `MessagePort`; the worker stores the latest bearer token in memory (never in storage/logs) and starts/restarts `WatchEvents` when needed.
   - Each window registers its subscription filter `{ type: "hub:subscribe", windowId, sessionIds?: string[], includeAll?: boolean }`.
   - Events arriving on `WatchEvents` are serialized with protobuf binary (`toBinary(DaemonEventSchema, event)`) or structured clone and routed only to subscribed ports, reducing unnecessary cross-window deserialization and React churn.
   - When the last port disconnects, the worker stops `WatchEvents` after a brief grace period (`2000 ms`) so page reloads reuse the cursor cleanly.
2. **Fallback mode (Leader Election when `SharedWorker` is unavailable):**
   - Uses `navigator.locks.request("soramux:event-hub-leader", ...)` when available (or single-window direct mode in non-browser/test environments like `happy-dom`), combined with `BroadcastChannel("soramux-event-hub-v1")`.
   - Only the elected leader holds the `WatchEvents` stream and relays encoded `DaemonEvent` bytes + `hub:resync` messages over `BroadcastChannel` to followers; if the leader tab closes, the lock transfers immediately and a follower resumes from the last broadcast `seq`.
3. **Cache patching & invalidation deduplication:**
   - `useWindowLifecycle()` attaches the window's `queryClient` to `EventHub` instead of instantiating its own `EventStreamManager`.
   - `patchQueryCache` runs locally per window on received events (keeping each window's TanStack Query cache live without extra HTTP requests).
   - `WorkspaceInvalidated` events trigger debounced workspace query invalidation (`GetGitStatus`, `GetPrStatus`, `ListDirectory`) only in windows actively displaying that `sessionId` (and never on every raw `acp_update` chunk once the backend emits `WorkspaceInvalidated`, with backward-compatible fallback if an older daemon omits it).

---

## 4. Unified Cross-Window & Iframe Control Plane (`WindowBridge`)

Location: `packages/web-ui/src/platform/window-bridge.ts` (superseding the `window.parent`-only directed helpers in `window-bus.ts`, while keeping broadcast `WindowBus` messages working).

### 4.1 Identity & Topology

- Every top-level Main window creates a `workspaceId` (UUID) and `windowId` (UUID).
- Every child window — whether a same-origin `<iframe>` (Settings dialog, optional embedded preview) OR a `window.open` pop-out window — generates its own `windowId` (or reads the host-assigned `windowId` from its route `/window/$windowId`).
- Transport discovery:
  - Embedded iframe discovers host via `window.parent` (`window.parent !== window`).
  - `window.open` pop-out discovers host via `window.opener` (`window.opener !== null && !window.opener.closed`).
- **Handshake (`MessageChannel` upgrade):**
  1. Child posts `{ tag: "soramux:bridge-handshake", type: "bridge:hello", windowId, kind }` to host (`parent` or `opener`) with `targetOrigin = window.location.origin`.
  2. Host verifies `event.origin === window.location.origin` and matches `event.source` against its registered child iframes or opened `Window` references.
  3. Host creates `const { port1, port2 } = new MessageChannel()`, stores `port1` indexed by `windowId`, and replies via `event.source.postMessage({ tag: "soramux:bridge-handshake", type: "bridge:init", workspaceId, hostWindowId, clusterId, locale, authToken, initialPayload }, window.location.origin, [port2])`.
  4. Child stores `authToken` in its tab `sessionStorage` + memory (`setBearerToken`), adopts `port2` for all subsequent P2P messaging, and never needs `#token=` in its URL.

### 4.2 Directed Protocol Messages (over `MessagePort`)

| Message Type                      | Direction          | Purpose                                                                           |
| :-------------------------------- | :----------------- | :-------------------------------------------------------------------------------- |
| `bridge:ping` / `bridge:pong`     | Bidirectional      | Liveness check (paired with `popup.closed` polling in host)                       |
| `panel:mount`                     | Host → Popout      | Initial or transferred panel descriptor(s) + serialized dock subgroup             |
| `panel:retarget-session`          | Host → Child       | Follow active session switch when panel is pinned to "follow active session"      |
| `panel:send-prompt`               | Child → Host       | Dispatch `SendPrompt` (e.g. Commit / Create PR) strictly to owning host workspace |
| `panel:claim` / `panel:claim-ack` | Popout/Host ↔ Peer | Atomic cross-window tab transfer during drag-and-drop                             |
| `panel:dock-back`                 | Child → Host       | User clicked "Dock back to main window"                                           |
| `panel:closed`                    | Child → Host       | Sent on `pagehide` so host immediately re-docks or removes transferred panels     |
| `window:focus` / `window:close`   | Bidirectional      | Focus or close a specific child window or dialog                                  |
| `auth:token-updated`              | Host → Child       | Propagate refreshed bearer token without reloading pop-outs                       |

### 4.3 Security Invariants

- Every `message` listener enforces strict `event.origin === globalThis.location.origin`.
- Handshake messages are accepted **only** from `event.source` matching a host-tracked `HTMLIFrameElement.contentWindow` or `Window` returned by `window.open`.
- `authToken` is never logged, never placed on `window.open` URLs, and never broadcast on `BroadcastChannel`.

---

## 5. Adobe-Style Dock Workspace Engine (`packages/web-ui/src/features/dock/`)

### 5.1 Library & Theme

- Add `dockview-react` (`8.11.1`, MIT) to `packages/web-ui/package.json`.
- Remove hand-rolled layout tree & `react-resizable-panels` dependency (this branch starts cleanly from `main`, which does not have `react-resizable-panels`).
- Theme Dockview CSS variables (`--dv-*`) in `packages/web-ui/src/styles.css` to match soramux's existing DTCG tokens: dark surfaces (`--background`, `--side`, `--s1`–`--s4`), `0px` radii, hairline borders, and `--ac` active tab / drop indicator accents.

### 5.2 Panel Registry & Descriptors

Unified panel kinds (eliminating the split `PanelId` definitions):

```ts
export type DockPanelKind = "transcript" | "changes" | "context" | "files" | "terminal" | "iframe";

export interface DockPanelParams {
  readonly kind: DockPanelKind;
  readonly sessionId: string;
  readonly instanceId: string;
  /** When true, panel follows main window session switches; when false, pinned to its sessionId. */
  readonly followActiveSession?: boolean;
  /** Optional same-origin URL when kind === "iframe" (future web preview / embedded tool). */
  readonly iframeUrl?: string;
  readonly title?: string;
}
```

- Every panel component is registered in `packages/web-ui/src/features/dock/panel-registry.tsx`:
  - `transcript` → `SessionBody` (ACP transcript or agent/standalone PTY)
  - `changes` → `ChangesPanel` (promoted to `src/features/inspector/`)
  - `context` → `ContextPanel` (promoted to `src/features/inspector/`)
  - `files` → `WorktreeFileTree` (promoted to `src/features/inspector/`)
  - `terminal` → `SessionTerminalPanel` (operator shell PTY, mounted with Dockview `renderer: "always"` so tab switches never unmount xterm; `PtyTerminalPanel` guards `ResizeObserver` against `width <= 0 || height <= 0`)
  - `iframe` → isolated same-origin `<iframe>` panel wired to `WindowBridge` (with pointer-events lock during drag/resize via Dockview resize/drag events)

### 5.3 Interactive Features

1. **Arbitrary nested splits & tab groups:** Drag any tab to top/bottom/left/right/center of any group (including `transcript`).
2. **Floating groups (in-window tear-off):** Group header action `Float` (and Dockview floating group drag/resize) detaches a panel or group into an interactive floating overlay inside the workspace.
3. **Panel management:**
   - Each tab/group header provides: **Pop out (`window.open`)**, **Float / Dock**, **Maximize / Restore**, **Close**.
   - Session strip provides a **Panels** menu (`+ Changes`, `+ Context`, `+ Files`, `+ Terminal`, `+ Transcript`) to reopen any closed panel or spawn an additional instance.
4. **Pop-out & Cross-Window Transfer:**
   - Clicking **Pop out** synchronously calls `window.open("/window/" + popoutWindowId, "soramux-" + popoutWindowId, "popup,width=960,height=680")` inside the click handler (zero popup-blocker issues).
   - Main window removes the panel from its `DockviewApi` (preventing dual PTY controllers) and tracks the pop-out window in `PopoutManager`.
   - The pop-out route `packages/web-ui/src/routes/(popout)/window.$windowId.tsx` connects via `WindowBridge` (`window.opener`), receives auth token + initial panel descriptor(s), mounts a full `DockviewReact` workspace, and shows a compact bar with **Dock all back** + **Session badge**.
   - **Cross-window Drag & Drop:** Dragging a tab out of a Dockview tab bar populates `event.dataTransfer.setData("application/x-soramux-dock-item", JSON.stringify({ workspaceId, sourceWindowId, panelId, params }))`. Dropping over another window's Dockview surface triggers `panel:claim` via `WindowBridge` / `BroadcastChannel` scoped by `workspaceId`, atomically moving the panel across OS windows.
   - **PTY control handoff:** When a `terminal` panel gains focus in any window (or mounts after pop-out/re-dock), `PtyClient` connects with `role: CONTROLLER, clientId: windowId + ":" + instanceId, takeControl: true` and sends `claim_control: true` on window/terminal focus. If an observer view exists, it connects with `role: OBSERVER`.
5. **Workspace Presets (Adobe-style):**
   - Built-in presets:
     - `default`: Transcript (left ~66%) + Inspector tab group `[changes, context, files, terminal]` (right ~34%)
     - `review`: Transcript (left ~45%) + Changes (top-right) + Files (bottom-right)
     - `terminal-focus`: Transcript (top ~65%) + Terminal (bottom ~35%) + Changes/Files (right ~25%)
   - Users can save the current layout as a named custom preset, switch presets, or reset to default.
   - Persistence adapter (`WorkspaceLayoutStorage`):
     - Reads/writes daemon `WorkspaceService` (`ListWorkspaceLayouts`, `SaveWorkspaceLayout`, `DeleteWorkspaceLayout`, `client_kind = "web"`, `schema_version = 1`) with immediate `localStorage` mirror for zero-flicker startup and offline resilience.
     - Subscribes to `DaemonEvent.workspaceLayoutChanged` so presets saved in one window immediately appear in all other open windows (and future native clients).

---

## 6. Native Client Readiness Contract

Future Phase 4 native clients (GPUI / Tauri / macOS / Windows) reuse the exact backend contracts without any Web-only dependency:

| Capability           | Web UI Implementation                                                      | Future Native Client Implementation                               |
| :------------------- | :------------------------------------------------------------------------- | :---------------------------------------------------------------- |
| Event stream         | `EventHub` (`SharedWorker` / Leader) → single `WatchEvents`                | Single process-wide `WatchEvents` actor in native app             |
| Multi-window IPC     | `WindowBridge` (`MessageChannel` over `parent`/`opener`)                   | Native in-process channel / OS window manager                     |
| Pop-out windows      | `window.open("/window/$windowId")` + `DockviewReact`                       | Native OS `NSWindow`/`HWND` hosting the same panel spec           |
| PTY resize ownership | `AuthHandshake.role` + `claim_control` on focus                            | Identical `/ws/pty` binary frames on native window focus          |
| Git/Files refresh    | `DaemonEvent.workspace_invalidated`                                        | Identical `DaemonEvent.workspace_invalidated`                     |
| Layout presets       | `WorkspaceService.{List,Save,Delete}WorkspaceLayout` (`client_kind="web"`) | Same RPCs (`client_kind="native"` or `"universal"` semantic tree) |

---

## 7. Implementation Slice Breakdown

All slices target branch `feat/multi-window-dock` and must pass all repository gates (`cargo fmt/clippy/test`, `cargo xtask ledger`, `pnpm proto:lint`, `pnpm build/typecheck/lint/knip/test/format:check`).

| Wave       | Slice                                                                                   | Scope                                                                                                                                                                                                                                                                                                                                                                                           | Primary Files                                                                                                                            |
| :--------- | :-------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------- |
| **Wave 1** | **Slice 1 — Backend Contract, Storage, Daemon Events & PTY Roles**                      | Additive proto (`pty.proto`, `workspace.proto`, `session.proto`) + `pnpm proto:gen`; `soramux-core` layout validation & auth tests; SQLite `0009_workspace_layouts.sql` + `WorkspaceLayoutStore`; `PtyIoActor`/`ws_pty.rs` controller/observer arbitration; `SessionActor`/`EventBusActor` `WorkspaceInvalidated`; `WorkspaceRpc` layout CRUD + `WorkspaceLayoutChanged`; `soramux-sdk` helpers | `proto/`, `crates/*`, `packages/proto-ts/`                                                                                               |
| **Wave 1** | **Slice 2 — Frontend `EventHub` & `WindowBridge`**                                      | `SharedWorker` + Leader Election `EventHub` multiplexing single `WatchEvents`; unified `MessageChannel` `WindowBridge` covering `iframe` & `window.open` with memory-only token handoff; wire `useWindowLifecycle()` & `transport.ts`                                                                                                                                                           | `packages/web-ui/src/api/event-hub*`, `transport.ts`, `packages/web-ui/src/platform/*`                                                   |
| **Wave 1** | **Slice 3 — Adobe-Style `DockviewReact` Engine & Presets**                              | Install `dockview-react` `8.11.1`; promote inspector panel components to `features/inspector/`; implement `features/dock/` (`PanelRegistry`, `DockWorkspace`, custom headers with Float/Pop-out/Close, presets, token theming, `PtyTerminalPanel` 0-size guard)                                                                                                                                 | `packages/web-ui/package.json`, `src/features/dock/`, `src/features/inspector/`, `src/features/terminal/`, `src/styles.css`, `messages/` |
| **Wave 2** | **Slice 4 — `window.open` Pop-out Sub-Workspaces, Cross-Window DnD & PTY Handoff**      | Add `/(popout)/window/$windowId` route with `DockviewReact`; wire `PopoutManager`, cross-window tab transfer (`panel:claim`), `pagehide` + `popup.closed` auto-re-dock; upgrade `PtyClient` to send `PtyAttachRole`, `clientId`, `claimControl` and handle `PtyControlChanged`                                                                                                                  | `src/routes/(popout)/`, `src/features/dock/popout-*`, `src/api/pty-client.ts`, `src/features/terminal/`                                  |
| **Wave 2** | **Slice 5 — Session Page Integration, Backend Preset Sync, Invalidation Wiring & Docs** | Wire `session.$sessionId.tsx` to `DockWorkspace` + daemon-synced `WorkspaceService` presets + `WorkspaceInvalidated` refresh + `WorkspaceLayoutChanged` cache updates; remove obsolete inspector slot glue; sync ADR 0007, protocol doc & frontend style guide                                                                                                                                  | `src/routes/(main)/`, `src/api/workspace-layouts.ts`, `src/api/event-stream.ts`, `docs/`                                                 |
