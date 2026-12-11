# Dev-Server Port Tunneling, Sandboxed Preview Dock & Visual DOM Design Mode

> Status: Proposed (ADR 0018) · Canonical source: `docs/SPEC.md` §1.3, §2.4, §5, §6 · Related: [ADR 0013](../adr/0013-ml-kem-post-quantum-key-exchange.md), [ADR 0014](../adr/0014-flexible-multi-window-dock-architecture.md), [ADR 0016](./source-control-diff-review-and-editor.md)

This specification promotes `soramux`'s reserved `"iframe"` Dock panel (`packages/web-ui/src/features/dock/dock-types.ts:21`) into a production **Live Preview & Visual Design Mode** subsystem—enabling operators to preview web apps running inside rootless Podman/Docker containers, Apple Containers, WSL2, or federated remote machines, click any live UI element to send its DOM/CSS/source-location/screenshot straight into the agent composer (matching **Orca Design Mode**), and annotate screenshots with freehand arrows and callouts (matching **T3 Code**).

---

## 1. Problem Statement & Security Hazards

1. **Container & Remote Localhost Unreachability:**
   - When an agent runs inside `OciDriver` (rootless Podman/Docker with isolated network or dynamic port mapping), `AppleContainerDriver` (microVM), or a remote federated `ClusterId` peer and starts `vite` on `127.0.0.1:5173`, the operator's browser cannot reach `localhost:5173`.
2. **Reserved but Dead `iframe` Dock Surface:**
   - `dock-types.ts` defines `DockPanelKind = ... | "iframe"`, yet `USER_DOCK_PANEL_KINDS` explicitly excludes `"iframe"` (`"no future-only iframe"`), leaving zero built-in browser verification surface.
3. **Same-Origin Token Theft Hazard (Critical Security Requirement):**
   - `soramuxd --web` serves the admin Web UI at `http://127.0.0.1:<admin_port>` and stores the loopback bearer token in `sessionStorage` / `WindowBridge` memory.
   - **If `soramuxd` reverse-proxied an untrusted dev server under a path on the same origin (e.g., `http://127.0.0.1:<admin_port>/preview/<session_id>/`), any JavaScript inside the previewed project could access `window.parent` / same-origin storage and hijack operator ConnectRPC admin endpoints (`ApplyProviderIntegration`, `UpsertCustomAgent`, `WriteFile`)!**
4. **No Visual DOM-to-Prompt Loop:**
   - Frontend iteration currently requires manually taking external screenshots, inspecting CSS in Chrome DevTools, finding the `.tsx` file, and pasting everything by hand.

---

## 2. Security Architecture: Strict Cross-Origin Loopback Preview Isolation

To make preview tunneling both zero-config and immune to XSS / same-origin escalation:

1. **Dedicated Ephemeral Preview Listener (`127.0.0.1:<preview_port>`):**
   - When `--web` (or future desktop bridge) is active and at least one preview tunnel is opened, `soramux-transport` binds a **second, separate loopback listener** `127.0.0.1:0` (`preview_port != admin_port`).
   - Per RFC 6454, a different port (`http://127.0.0.1:<preview_port>`) or per-tunnel subdomain (`http://p-<tunnel_id>.127.0.0.1.nip.io` / `http://<tunnel_id>.localhost:<preview_port>`, universally resolved to `127.0.0.1` by Chromium, Firefox, and Safari per RFC 6761!) constitutes a **completely separate Web Origin** from `http://127.0.0.1:<admin_port>`.
2. **HttpOnly Scoped Preview Cookie (No Admin Token Exposure):**
   - Opening a preview tunnel mints a **preview-only** HMAC cookie (`soramux_preview_<tunnel_id>`, `HttpOnly; SameSite=Lax`, scoped exclusively to `(session_id, target_port)`).
   - That cookie grants **zero** access to ConnectRPC or `/ws/pty` on `admin_port`. Even malicious JavaScript inside the previewed app cannot read the admin bearer token or escape its sandboxed `<iframe sandbox="allow-scripts allow-forms allow-same-origin allow-popups">`.
3. **Transparent Multi-Runtime & Federated Tunneling:**
   - **`HostDriver` & `WslDriver`**: Proxies HTTP/1.1 + WebSocket (HMR!) to `127.0.0.1:<target_port>` on the host.
   - **`OciDriver` (Rootless Podman / Docker) & `AppleContainerDriver`**: Without requiring static `-p` port bindings at container creation time, `soramux-runtime` tunnels traffic directly into the container's network namespace via a lightweight `exec_helper` stdio/UDS relay (or container IP bridge), so **any port an agent starts mid-session becomes previewable instantaneously without restarting the container!**
   - **Federated Remote Cluster (`x-cluster-id != "local"`)**: Local `soramuxd` forwards preview HTTP + HMR WebSocket frames over a multiplexed HTTP/2 stream through `PeerRegistryActor`'s existing `X25519MLKEM768` mTLS connection (`ADR 0013`) to the remote peer's `PreviewTunnelService`. Zero SSH manual `-L` flags required!

---

## 3. Automatic Port Discovery (`PortScanner`)

`SessionActor` runs an event-driven + low-frequency (every 3 s only while a turn or `OperatorTerminalActor` is active, 0% CPU when idle; compliant with `SPEC.md` §4.2 anti-polling rule) port detector inside `soramux-runtime::ports`:

1. **Passive output detection (instant, zero overhead):** Scans `AcpTerminalActor` and `OperatorTerminalActor` output chunks for common dev-server ready URLs (`http://localhost:\d+`, `http://127.0.0.1:\d+`, `[::1]:\d+`) using a linear-time byte scanner.
2. **OS socket table verification:** Confirms the port is actually `LISTEN`ing inside the session's process group / container netns (`/proc/<pid>/net/tcp` on Linux, `lsof`/`proc_pidinfo` on macOS, `GetExtendedTcpTable` on Windows) so stale log lines don't surface dead ports.
3. Emits `DaemonEvent.preview_endpoint_updated` (`tag = 27`) whenever a session port opens or closes. The Web UI session strip shows a subtle live pill (`● :5173 Preview`) that opens the `preview` Dock panel in 1 click.

---

## 4. Orca-Class Visual "Design Mode" (DOM + Styles + Source + Screenshot)

### 4.1 Opt-In Inspector Bridge (`soramux-design-inspector.js`)

When the operator toggles **Design Mode (`Inspect Element`)** in the `preview` Dock panel header:

1. For HTML responses (`Content-Type: text/html`) flowing through the local preview proxy while `design_mode_enabled == true`, the proxy appends a tiny (`< 6 KiB`, zero dependencies, CSP-nonce-aware) `<script src="/__soramux_inspector.js" defer></script>` before `</body>`.
2. When active (`inspect:arm` sent from host `WindowUi` → `iframe.contentWindow.postMessage`), hovering highlights elements in the preview iframe with a crisp dimensions tooltip (`<button.btn-primary> · 142 × 36`).
3. Clicking an element captures a sanitized, bounded JSON payload (`max 32 KiB`) posted back to the parent `PreviewPanel` (verified against the preview origin and random per-mount `nonce`):
   - `selector`: shortest unique CSS selector (`form.checkout > button[type="submit"]`).
   - `outerHtmlExcerpt`: sanitized outer HTML of the target element (truncated to `4 KiB`, `<input type="password">` values stripped).
   - `computedStyles`: key layout/visual properties (`display`, `position`, `flex/grid`, `width/height`, `padding/margin`, `color`, `backgroundColor`, `font`, `borderRadius`, `gap`, `zIndex`).
   - `accessibility`: computed ARIA `role`, `name`, and text content.
   - `frameworkSource` _(best-effort)_: reads Vite/React/Vue/Svelte dev metadata when present on fiber/vnode (`fileName` relative to `working_dir` + `lineNumber`, e.g., `src/checkout/AddressForm.tsx:48`)!
   - `boundingRect` + `viewportSize`: device pixel coordinates.
4. **Element Screenshot & Freehand Markup:**
   - If browser Screen/Tab Capture or same-tunnel DOM-to-Canvas rasterization succeeds (or via optional headless Chromium helper when installed), `PreviewPanel` crops the exact element (plus 24 px context padding), uploads it via `SessionService.UploadAttachment`, and inserts a rich composer chip:
     `[UI Element: <button> in src/checkout/AddressForm.tsx:48; ref=att_019...]`
   - Clicking any image attachment in `ComposerAttachmentTray` opens the upgraded **`AttachmentMarkupDialog`** (`attachment-preview-dialog.tsx`), adding pure HTML5 `<canvas>` tools: **Arrow**, **Rectangle**, **Freehand Pen**, and **Text Callout** (rasterized client-side into a new immutable `Attachment` on Save).

---

## 5. Additive Protobuf Contract (`proto/soramux/v1/workspace.proto`)

```protobuf
service WorkspaceService {
  // ... existing RPCs ...

  // Live dev-server preview tunnels (operator only, ADR 0018).
  rpc ListPreviewEndpoints(ListPreviewEndpointsRequest) returns (ListPreviewEndpointsResponse);
  rpc OpenPreviewTunnel(OpenPreviewTunnelRequest) returns (PreviewEndpoint);
  rpc ClosePreviewTunnel(ClosePreviewTunnelRequest) returns (Empty);
}

message PreviewEndpoint {
  string tunnel_id = 1;
  string session_id = 2;
  uint32 target_port = 3; // Listening port inside session host/container/peer
  string label = 4; // e.g. "vite", "next-server", or manual label
  string local_preview_url = 5; // Isolated-origin loopback URL ready for browser / Dock iframe
  bool design_mode_enabled = 6; // Injects /__soramux_inspector.js on HTML responses
  bool active = 7;
  int64 detected_unix_ms = 8;
}

message ListPreviewEndpointsRequest {
  string session_id = 1;
}

message ListPreviewEndpointsResponse {
  repeated PreviewEndpoint endpoints = 1;
}

message OpenPreviewTunnelRequest {
  string session_id = 1;
  uint32 target_port = 2; // 1..=65535
  string label = 3;
  bool design_mode_enabled = 4;
}

message ClosePreviewTunnelRequest {
  string session_id = 1;
  string tunnel_id = 2;
}

message PreviewEndpointUpdated {
  string session_id = 1;
  repeated PreviewEndpoint endpoints = 2;
}

// Additive DaemonEvent.payload tag in session.proto:
//   PreviewEndpointUpdated preview_endpoint_updated = 27;
```

---

## 6. Web UI Dock Integration (`packages/web-ui/src/features/dock/` & `src/features/preview/`)

1. Update `USER_DOCK_PANEL_KINDS` in `dock-types.ts` to expose `"preview"` (aliasing legacy `"iframe"` deserialization seamlessly for schema version 1 compatibility) and add a built-in **"Frontend / Design"** workspace preset (`Transcript 40% | Preview 40% / Changes 20%`).
2. Build `packages/web-ui/src/features/preview/`:
   - `preview-panel.tsx`: Address bar (port selector, path input, reload, responsive viewport presets `Desktop / Tablet 768 / Mobile 390`, **Inspect Element** toggle, and **Open in External Browser** button).
   - `design-element-chip.tsx`: Formats captured DOM/CSS/source metadata into a compact XML block `<selected_ui_element selector="..." source="src/..." styles="...">` appended cleanly alongside the cropped screenshot `Attachment` when `SendPrompt` runs.
   - `attachment-markup-canvas.tsx`: Zero-dependency `<canvas>` vector overlay inside `attachment-preview-dialog.tsx` supporting arrows, bounding boxes, and text labels, plus automatic HEIC/HEIF fallback detection.

---

## 7. Verification Gates

1. **Cross-Origin Security Negative E2E Test (`crates/soramux-daemon/tests/web_security_e2e.rs`):**
   - Verify `local_preview_url` never shares `(scheme, host, port)` with the `--web` admin origin.
   - Verify presenting a `soramux_preview_<tunnel_id>` cookie to `SessionService` or `AccountService` on `admin_port` returns `401 Unauthorized`, and requests to `preview_port` without a valid preview cookie return `403 Forbidden`.
2. **Container & Federated WebSocket HMR Test:**
   - Start a mock HTTP + WebSocket server inside a `RUNTIME_KIND_PODMAN` container (and across a 2-node `federation_e2e` peer), open a preview tunnel, and verify both HTML responses and bidirectional WebSocket HMR frames stream cleanly through `local_preview_url`.
3. **Design Mode Payload Sanitization Test:**
   - Verify `<input type="password" value="secret123">` and `data-token` attributes are scrubbed by `soramux-design-inspector.js` and double-scrubbed by `design-element-chip.ts` before entering `PromptEditor`.
