# ADR 0007: Multi-Window UI Architecture and Native-First Parity

## Context

`soramux` treats both the Phase 2 Pure WebUI and future Phase 4 native desktop/mobile clients as first-class citizens (`docs/SPEC.md` §1.3, §4.1, §7). Previously, `packages/web-ui` was structured as a single-page root route (`/`) with modal drawers (`AdvancedDrawer`) and a global module-level `EventStreamManager` started unconditionally in `src/main.tsx`.

That single-window SPA structure creates two problems as the UI grows:

1. **Mismatch with desktop multi-window lifecycles**: Native desktop applications open secondary surfaces (such as Settings, peer federation, agent diagnostics, account profiles, and worktree analysis) in dedicated windows with independent lifecycles. Modeling them as ad-hoc React state drawers inside `/` makes state and navigation harder to map cleanly to native windows later.
2. **Risk of web-only coupling and hand-rolled nested-modal state**: Opening multi-section workflows inside a plain modal dialog forces custom tab state, manual fetching/caching hooks, and web-specific DOM glue instead of leveraging router loaders, URL/search-param state, and nested routes.

## Decision

We will structure the UI as **independent window route groups** using `@tanstack/react-router` and isolate all browser-specific window hosting behind `packages/web-ui/src/platform/`:

1. **TanStack Router route groups per window**:
   - `src/routes/(main)/_main.tsx` + child routes (`/`, `/session/$sessionId`) own the primary workspace window (`main`, standalone presentation).
   - `src/routes/(settings)/settings.tsx` + child routes (`/settings/`, `/settings/peers`, `/settings/agents`, `/settings/accounts`, `/settings/accounts/new`, `/settings/worktrees`) own the dedicated Settings window (`settings`, dialog presentation).
   - `src/routes/(inspector)/inspector.tsx` + child routes own the session Inspector window (`inspector`, embedded-pane presentation):

     | Route                            | Purpose                                                                                                                     |
     | :------------------------------- | :-------------------------------------------------------------------------------------------------------------------------- |
     | `/inspector/$sessionId/`         | Redirects to `/inspector/$sessionId/changes`.                                                                               |
     | `/inspector/$sessionId/changes`  | Structured `GetGitStatus`, inline per-file `GetGitDiff` / untracked preview, `GetPrStatus`, and Commit / Create PR actions. |
     | `/inspector/$sessionId/context`  | Context usage summary (ACP `usage_update` token count when reported) and future context breakdown.                          |
     | `/inspector/$sessionId/terminal` | Embedded `PtyTerminalPanel` attached to the session PTY.                                                                    |
     | `/inspector/$sessionId/files`    | Lazy-loaded worktree file tree (`ListDirectory`) annotated with changed files from `GetGitStatus`.                          |

     Inspector tabs are driven by an extensible registry (`src/features/inspector/tabs.ts`); adding a tab requires one child route file under `routes/(inspector)/inspector/$sessionId/` plus one registry entry.

   - Each window layout mounts `useWindowLifecycle()`, wiring the window's `EventHub` subscription (with `useWindowEvents()` for window-local stream listeners) and `WindowBus` lifecycle rather than a global process-wide side effect in `src/main.tsx`.
   - Secondary window sub-routes (`(settings)` and `(inspector)`) use TanStack Router `loader`s backed by `@connectrpc/connect-query` `createQueryOptions()` and `<Link>` navigation rather than hand-rolled drawer state or stacked nested dialogs.
2. **Dual Web presentations via same-origin `iframe`**:
   - **Dialog presentation (`WindowDialog`, `presentation: "dialog"`)**: Opening Settings from Main renders a Radix `Dialog` containing a same-origin `<iframe>` routed to `/settings` (or a deep-linked sub-route such as `/settings/accounts/new`), instead of spawning a new browser tab or mixing Settings state into Main's React tree. Pressing `Escape` inside an embedded dialog window closes it unless a nested dialog is open.
   - The Settings dialog is a responsive modal window (approx. `960×640`, capped at `min(96vw, 60rem) × min(92vh, 40rem)`) with a compact title bar and Esc/close button. Inside the frame, Settings is a two-column surface: a sidebar-coloured section nav (`General`, `Accounts`, `Agents`, `Peers`, `Worktrees`; TanStack `<Link>` with active state) and a scrollable content column with a page title/description. Below the `md` breakpoint the nav becomes a horizontal scrolling row above the content. Settings deep links stay route-based, so dialogs such as Quota can open `Settings → Accounts` directly without a second nested dialog.
   - **Embedded-pane presentation (`WindowPane`, `presentation: "pane"`)**: Mounting the Session Inspector inside the session view renders a container-filling same-origin `<iframe>` routed to `/inspector/$sessionId/$tab` (wrapped by `SessionInspectorPane` in `src/features/inspector/`). `WindowPane` keeps the `<iframe>` mounted across tab switches inside the inspector and updates its `src` only when `sessionId` changes. Pressing `Escape` inside an embedded pane does **not** close the pane (preserving terminal/input ergonomics).
   - **Amended by ADR 0014**: the Session Inspector is no longer an iframe inside the Main window. Main mounts a `DockviewReact` workspace (`src/features/dock/`) directly in its React root, so `transcript`, `changes`, `context`, `files`, and `terminal` are in-window dock panels sharing Main's `QueryClient`. `DockWorkspace` also supports floating groups, arbitrary splits, named presets, and panel spawn/reopen. `WindowPane` remains for the legacy `/inspector/$sessionId/$tab` embedded-pane route and for hosts that still need an isolated iframe.
   - `soramuxd --web` (`crates/soramux-daemon/src/rpc/web_static.rs`) serves WebUI assets with `X-Frame-Options: SAMEORIGIN` and SPA fallback to `index.html` (covering `/settings/...`, `/inspector/...`, and `/(popout)/window/$windowId` deep links) so same-origin sub-window frames load while third-party framing remains blocked.
   - **Amended by ADR 0014**: every browsing context mounts `useWindowLifecycle()` but shares one origin-wide `WatchEvents` stream through `EventHub` (`src/api/event-hub.ts`, `SharedWorker` with a `navigator.locks` + `BroadcastChannel` leader-election fallback). This replaces the one-`EventStreamManager`-per-window assumption and keeps the HTTP/1.1 connection budget bounded when pop-outs and iframes are open.
   - **Amended by ADR 0014**: embedded iframes and `window.open` pop-outs establish a `WindowBridge` `MessageChannel` (`src/platform/window-bridge.ts`), exchanging the bearer token in memory, cluster/locale updates, and typed panel messages. `window.open` pop-outs load a clean `/window/$windowId` (or equivalent `(popout)` route) URL with no `#token=`, receive auth over the bridge, and host their own `DockviewReact` sub-workspace.
   - The `--web` fragment bearer token (`#token=…`) and active cluster selection are persisted in tab-scoped `sessionStorage` and propagated across same-origin windows via `WindowBus` (`BroadcastChannel` on Web, with a same-origin `postMessage` envelope fallback in `WindowPane` when `BroadcastChannel` is unavailable).
   - Cross-window actions use typed `WindowBusMessage` variants: `cluster:changed`, `queries:invalidate`, `window:close`, and `inspector:send-prompt` (posted point-to-point to the embedding parent via same-origin `postMessage` — never broadcast — by legacy iframe Inspector Commit / Create PR actions). In-window `ChangesPanel` calls the local `SessionPromptProvider` first and only falls back to `postInspectorPrompt()` outside Main.
3. **Native-first portability boundary**:
   - Domain slices (`src/features/`) and routes interact only with `useWindowHost()`, `WindowPane`, `window-spec.ts` (`WindowKind`, `OpenWindowRequest`, `WINDOW_DESCRIPTORS`, `buildInspectorPath`, `resolveInspectorTarget`), and `use-window-lifecycle.ts` helpers (`useWindowEvents`, `switchClusterAcrossWindows`, `invalidateAcrossWindows`, `postInspectorPrompt`).
   - Browser-only APIs (`iframe`, `BroadcastChannel`, `sessionStorage`, `window.parent.postMessage`, `location.hash`) remain confined to `src/platform/` and `src/api/transport.ts` / `src/api/cluster-selection.ts`.

## Alternatives considered

1. **Keep a single-page drawer (`AdvancedDrawer`) and modal dialogs**:
   - Rejected because multi-section settings/diagnostics quickly accumulate ad-hoc tab state, manual prefetching, and nested dialog edge cases, and do not mirror native desktop multi-window lifecycles.
2. **Open `/settings` in a new browser tab (`window.open` / `target="_blank"`)**:
   - Rejected because spawning browser tabs fragments the workspace UX on Web, loses modal desktop framing, and leaves orphan tabs behind when closing the main workspace.
3. **Mount Settings components directly inside a React `Dialog` without an `iframe`**:
   - Rejected because sharing Main's React root and router instance prevents independent window lifecycles and collides with Main's URL/router state when navigating nested Settings sub-routes.

## Consequences

- **Positive**:
  - Every browsing context owns its own router, query cache, and lifecycle boundary, mapping 1:1 to native desktop multi-window lifecycles. With ADR 0014, `WatchEvents` itself is origin-multiplexed by `EventHub`.
  - Complex secondary surfaces (Settings, Accounts, Worktrees) use TanStack Router `loader`s, `<Link>` navigation, and `validateSearch` instead of custom modal state machines.
  - Vite code-splitting (`autoCodeSplitting: true`) cleanly separates `(main)`, `(settings)`, and `(inspector)` route bundles.
  - The same-origin frame keeps the Settings layout independent from Main while preserving browser back/forward and deep links inside the Settings window.
- **Negative / Obligations**:
  - Cross-window state (active cluster selection, query invalidation after mutations, close requests) must go through `WindowBus` / `WindowHostProvider` instead of assuming a single React tree.
  - `--web` static serving uses `X-Frame-Options: SAMEORIGIN` instead of `DENY` (documented in `docs/protocols/connectrpc-and-pty.md` and verified in `web_security_e2e.rs`).
  - **Amended by ADR 0014**: the inspector pane's independent lifecycle no longer applies to Main-window surfaces. In-window panels share Main's router, query cache, and single `EventHub` stream; only dialog/legacy-pane iframes and `window.open` pop-outs own a separate browsing-context lifecycle. `EventHub` leader election and `WindowBridge` handshakes must be tested alongside the fallback iframe paths.

## Status

`Accepted`

## Date

`2026-12-02`
