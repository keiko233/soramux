# ADR 0018: Isolated-Origin Live Preview Tunnel and Opt-In Visual Design Mode

## Context

Agents running inside containers (`Podman`/`Docker`), linked worktrees, or remote federated peers frequently start web dev servers (`Vite`, `Next.js`, `Astro`, `cargo-leptos`) on ephemeral localhost ports that the operator's browser cannot reach directly or embed inside the multi-window Dock (`ADR 0014` reserved a `"preview"` panel slot that is currently unwired). However, proxying untrusted dev-server HTML/JS under the same origin as the `--web` admin bridge would allow scripts inside the previewed app to steal the operator's admin bearer token or call ConnectRPC directly.

## Decision

We will detect listening dev-server ports passively from PTY/ACP output and active socket tables, expose `ListPreviewEndpoints`, `OpenPreviewTunnel`, and `ClosePreviewTunnel` on `WorkspaceService` (`PreviewEndpointUpdated` event tag `27`), and serve each preview tunnel on a **distinct loopback listener port** (`preview_port != admin_port`) authenticated by an `HttpOnly; SameSite=Lax` tunnel-scoped cookie, as specified in [`docs/architecture/live-preview-tunnel-and-visual-design-mode.md`](../architecture/live-preview-tunnel-and-visual-design-mode.md). When `design_mode_enabled` is toggled on, HTML responses inject an opt-in `/__soramux_inspector.js` element picker that posts DOM selector, computed style, and bounding-box metadata to the parent Dock `PreviewPanel` for structured prompt composition, paired with `<canvas>` image markup in the attachment preview dialog.

## Alternatives considered

- **Path-prefix proxy on the existing `--web` admin port (`/preview/<session_id>/...`)**: Rejected because same-origin iframe scripts share storage/origin permissions with the admin UI and break root-relative asset paths (`/_next/...`, `/@vite/client`).
- **Always-on DOM inspector script injection**: Rejected because mutating HTML responses when Design Mode is off can interfere with strict CSP headers or SSR hydration mismatches in user applications.

## Consequences

- Previewed web apps run on a separate `http://127.0.0.1:<preview_port>` origin with full HTTP + WebSocket HMR proxying across host, container, and federated peer sessions, while remaining cryptographically isolated from the operator's ConnectRPC bearer token.
- The Dock `"preview"` panel and `"Frontend"` workspace preset become first-class active views.

## Status

`Proposed`

## Date

`2026-12-10`
