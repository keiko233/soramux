# ADR 0007: Multi-Window UI Architecture and Native-First Parity

## Context

`soramux` treats both the Phase 2 Pure WebUI and future Phase 4 native desktop/mobile clients as first-class citizens (`docs/SPEC.md` §1.3, §4.1, §7). Previously, `packages/web-ui` was structured as a single-page root route (`/`) with modal drawers (`AdvancedDrawer`) and a global module-level `EventStreamManager` started unconditionally in `src/main.tsx`.

That single-window SPA structure creates two problems as the UI grows:

1. **Mismatch with desktop multi-window lifecycles**: Native desktop applications open secondary surfaces (such as Settings, peer federation, agent diagnostics, account profiles, and worktree analysis) in dedicated windows with independent lifecycles. Modeling them as ad-hoc React state drawers inside `/` makes state and navigation harder to map cleanly to native windows later.
2. **Risk of web-only coupling and hand-rolled nested-modal state**: Opening multi-section workflows inside a plain modal dialog forces custom tab state, manual fetching/caching hooks, and web-specific DOM glue instead of leveraging router loaders, URL/search-param state, and nested routes.

## Decision

We will structure the UI as **independent window route groups** using `@tanstack/react-router` and isolate all browser-specific window hosting behind `packages/web-ui/src/platform/`:

1. **TanStack Router route groups per window**:
   - `src/routes/(main)/_main.tsx` + `src/routes/(main)/_main/index.tsx` own the primary workspace window (`/`).
   - `src/routes/(settings)/settings.tsx` + child routes (`/settings/`, `/settings/peers`, `/settings/agents`, `/settings/accounts`, `/settings/accounts/new`, `/settings/worktrees`) own the dedicated Settings window.
   - Each window layout mounts `useWindowLifecycle()`, giving every window its own `EventStreamManager` and `WindowBus` subscription lifecycle rather than a global process-wide side effect in `src/main.tsx`.
   - Settings sub-routes use TanStack Router `loader`s backed by `@connectrpc/connect-query` `createQueryOptions()` and `validateSearch` rather than hand-rolled drawer state or stacked nested dialogs.
2. **Web presentation via Dialog + same-origin `iframe`**:
   - Opening Settings from Main renders a Radix `Dialog` containing a same-origin `<iframe>` routed to `/settings` (or a deep-linked sub-route such as `/settings/accounts/new`), instead of spawning a new browser tab or mixing Settings state into Main's React tree.
   - `soramuxd --web` (`crates/soramux-daemon/src/rpc/web_static.rs`) serves WebUI assets with `X-Frame-Options: SAMEORIGIN` so same-origin sub-window frames load while third-party framing remains blocked.
   - The `--web` fragment bearer token (`#token=…`) and active cluster selection are persisted in tab-scoped `sessionStorage` and propagated across same-origin windows via `WindowBus` (`BroadcastChannel` on Web), keeping window synchronization explicit and portable.
3. **Native-first portability boundary**:
   - Domain slices (`src/features/`) and routes interact only with `useWindowHost()`, `window-spec.ts` (`WindowKind`, `OpenWindowRequest`, `WINDOW_DESCRIPTORS`), and `use-window-lifecycle.ts` helpers (`switchClusterAcrossWindows`, `invalidateAcrossWindows`).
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
  - Every window owns its own router, query lifecycle, and `EventStreamManager` start/stop boundary, mapping 1:1 to native desktop multi-window lifecycles.
  - Complex secondary surfaces (Settings, Accounts, Worktrees) use TanStack Router `loader`s, `<Link>` navigation, and `validateSearch` instead of custom modal state machines.
  - Vite code-splitting (`autoCodeSplitting: true`) cleanly separates `(main)` and `(settings)` route bundles.
- **Negative / Obligations**:
  - Cross-window state (active cluster selection, query invalidation after mutations, close requests) must go through `WindowBus` / `WindowHostProvider` instead of assuming a single React tree.
  - `--web` static serving uses `X-Frame-Options: SAMEORIGIN` instead of `DENY` (documented in `docs/protocols/connectrpc-and-pty.md` and verified in `web_security_e2e.rs`).

## Status

`Accepted`

## Date

`2026-12-02`
