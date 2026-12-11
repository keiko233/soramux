# Embedded Single-Binary Distribution, SSH Peer Bootstrap, Tauri 2 Desktop & Mobile Web-Push PWA

> Status: Proposed (ADR 0021) · Canonical source: `docs/SPEC.md` §1.1, §4.1, §6, §7, §8 (Phase 4) · Related: [ADR 0007](../adr/0007-multi-window-ui-architecture.md), [ADR 0013](../adr/0013-ml-kem-post-quantum-key-exchange.md), [ADR 0014](../adr/0014-flexible-multi-window-dock-architecture.md)

This specification completes `soramux`'s last-mile delivery, remote onboarding, and Phase 4 multi-device experience—matching **T3 Code**, **Orca**, **cmux**, and **Paseo** across packaging, SSH remote setup, desktop attention ergonomics, and phone approvals while preserving `soramux`'s **zero-port local security** and **zero centralized cloud relay** architecture.

---

## 1. Problem Statement & Current Gaps

1. **Zero prebuilt binaries or package-manager installs:**
   - Today, trying `soramux` requires installing Rust `1.100.1+`, Node `24+`, `pnpm 9+`, and `buf`, building from source, and pointing `soramuxd --web-static-dir` at `packages/web-ui/dist`. Both T3 Code (`curl -fsSL https://t3.codes/install.sh | sh`, `brew install --cask t3-code`, `winget`) and Orca ship zero-dependency signed installers.
2. **High-friction remote machine pairing:**
   - While `soramux`'s TLS 1.3 + `X25519MLKEM768` + Ed25519 mTLS federation (`ADR 0013`) is cryptographically superior to competitors, setting up a remote Linux dev box requires manually installing `soramuxd` on the remote host, starting `--peer-listen`, copying public keys/tokens, and running `RegisterPeer`. T3 Code and Orca let a user simply type `user@my-devbox` over SSH and bootstrap everything automatically.
3. **No Phase 4 native desktop shell or OS attention management:**
   - Running inside a browser tab lacks global summon hotkeys, `cmux`-style unread/attention cycling (`Cmd+Shift+U`), dock/taskbar pending-Ask badges, system tray custody of `soramuxd`, native OS notifications with inline **Allow / Reject** buttons, Finder/Explorer folder drag-to-open, `soramux open <dir>`, and voice dictation.
4. **No mobile approval experience:**
   - Operators away from their desk cannot receive push notifications on iOS/Android when an agent blocks on `SESSION_STATUS_WAITING_ASK` or review/approve asks comfortably on a 390 px phone screen.

---

## 2. Single-Binary Embedded Web UI (`soramuxd --web` Out of the Box)

### 2.1 Compile-Time Static Asset Embedding (`crates/soramux-daemon/src/rpc/web_static.rs`)

- Add Cargo feature `embed-web` on `soramux-daemon` (enabled in release builds; optional in `cargo test` dev loops so Rust backend iteration never blocks on `vite build`):
  - Uses `rust-embed` (or a zero-dependency `build.rs` manifest walking `packages/web-ui/dist` into `include_bytes!` + SHA-256 ETag lookup table, keeping transitive dependency count minimal and `cargo xtask ledger` clean).
  - Precedence: explicit `--web-dir <path>` CLI override (for custom frontend themes/hot-reload) → embedded bundle → clean `404` helpful developer message in unembedded debug builds.
  - Serves content-hashed `/assets/*` with `Cache-Control: public, max-age=31536000, immutable` and `index.html` / SPA fallback routes with `Cache-Control: no-store` + strict CSP (`default-src 'self'; connect-src 'self' ws://127.0.0.1:* wss:; frame-src 'self' http://*.localhost:* http://127.0.0.1:*; script-src 'self'; object-src 'none'`).

---

## 3. Cross-Platform Release CI & Package Ecosystem

Add `.github/workflows/release.yml` triggered on `v*.*.*` tags:

1. **Build Matrix (6 Release Targets, LTO + stripped):**
   - `x86_64-unknown-linux-gnu` & `aarch64-unknown-linux-gnu` (tar.gz + `.deb` + `.rpm` + AppImage)
   - `aarch64-apple-darwin` & `x86_64-apple-darwin` (tar.gz + signed/notarized `.dmg` bundling `Soramux.app` + `soramux` CLI symlink helper)
   - `x86_64-pc-windows-msvc` & `aarch64-pc-windows-msvc` (`.zip` + signed `.msi`/NSIS installer)
   - Rootless multi-arch OCI container image `ghcr.io/keiko233/soramux:vX.Y.Z` (`SelfContained` topology, `SPEC.md` §2.4).
2. **Cryptographic Provenance:**
   - Emit `SHA256SUMS` + GitHub Artifact Attestations (`actions/attest-build-provenance`).
3. **1-Line Installers & Package Managers:**
   - `scripts/install.sh` (POSIX `sh`, verifies `sha256sum`/`shasum`, installs `soramuxd` + `soramux` + `smux` alias into `~/.local/bin`, optional `soramux service install` for `systemd --user` / macOS `launchd` / Windows Task Scheduler background daemon custody).
   - `scripts/install.ps1` (Windows PowerShell), Homebrew formula/cask (`keiko233/tap/soramux`), Winget/Scoop manifests, Arch AUR `soramux-bin`, and `flake.nix` in repo root.

---

## 4. Zero-Config Remote SSH Peer Bootstrap (`soramux cluster ssh-bootstrap`)

Bridge the UX gap between Orca's "Add SSH Host" and `soramux`'s post-quantum mTLS federation without weakening security:

### 4.1 Workflow (`ClusterService.BootstrapSshPeer` & `soramux cluster ssh-bootstrap <target>`)

1. Operator runs `soramux cluster ssh-bootstrap dev@gpu-box.tailnet` (or clicks **Settings → Cluster & Peers → Add SSH Host**).
2. Local `soramuxd` (or `soramux` CLI) invokes the system `ssh` binary (`BatchMode=yes` by default, or interactive SSH AskPass prompt via `ASK_KIND_SECRET` if passphrase required—respecting `~/.ssh/config`, ProxyJump, YubiKey/SSH-Agent, and Tailscale SSH!):
   - Probes remote `(uname -s, uname -m)` and checks `~/.local/bin/soramuxd --version`.
   - If missing or version-mismatched, streams the matching release binary (verified against pinned `SHA256SUMS`) over the authenticated SSH pipe into `~/.local/share/soramux/bin/soramuxd` (or installs user `systemd --user` unit).
3. **Two Connection Topologies:**
   - **Mode A (`Direct mTLS` — preferred over Tailscale / LAN / VPN):** Starts remote `soramuxd --peer-listen <tailscale_ip>:<port>`, reads remote `ed25519_pubkey` + one-time pairing token over SSH stdout, registers mutual Ed25519 trust on both nodes (`X25519MLKEM768` mTLS), and verifies `ClusterService.Ping`.
   - **Mode B (`SSH Tunnel` — zero open remote ports!):** Remote `soramuxd` keeps **zero open TCP ports** (listening only on remote `$XDG_RUNTIME_DIR/soramux.sock`!). `PeerRegistryActor` maintains an auto-reconnecting `ssh -N -L` Unix-socket-to-Unix-socket stream (still wrapped in `soramux` peer Ed25519 identity verification), working seamlessly through corporate bastions and NATs where inbound TCP ports are blocked!

---

## 5. Phase 4 Native Desktop Shell (`apps/desktop` via Tauri 2 + Zero-Port IPC)

Aligned with `SPEC.md` §7 & §8 (Phase 4) and the maintainer's battle-tested Rust + Tauri 2 expertise:

### 5.1 Zero-Port `soramux://` Custom Protocol Bridge (No Loopback TCP Needed!)

- `apps/desktop/` wraps `@soramux/web-ui` inside a lightweight **Tauri 2** native shell (~8–12 MB binary, zero bundled Chromium overhead, reusing OS WebKit/WebView2/WebKitGTK).
- **Zero TCP Ports Even in GUI Mode:**
  - The Tauri Rust host spawns/attaches `soramuxd` over its default local UDS (`$XDG_RUNTIME_DIR/soramux.sock`) or Windows SDDL Named Pipe (`\\.\pipe\soramux-<user>`).
  - Registers a custom Tauri URI scheme `soramux://localhost/rpc/...` (and Tauri IPC channel bridge for `WatchEvents` + `/ws/pty` binary frames) routed through `soramux-sdk` in-process!
  - Result: **0 listening TCP ports on the user's laptop**, eliminating local firewall prompts and multi-user port snooping completely.
- **Native Multi-Window Parity (`WindowBridge` Adapter):**
  - `PopoutManager` (`ADR 0014`) detects Tauri runtime and opens native borderless/themed OS windows (`WebviewWindowBuilder`) for popped-out Dock panels and **Settings**, preserving cross-window tab drag-and-drop and single `WatchEvents` multiplexing!

### 5.2 `cmux`-Class Attention Management, CLI Integration & Voice Dictation

1. **Attention Surface & Global Shortcuts:**
   - Unread / `WAITING_ASK` ring indicators on sidebar session items + macOS Dock / Windows Taskbar / System Tray badge count (`3 asks`).
   - Global & in-app hotkeys:
     - `Cmd+Shift+U` / `Ctrl+Shift+U`: Jump immediately to the oldest `WAITING_ASK` or newly `turn_ended` unread session across all projects and clusters!
     - `Cmd+Alt+Space`: Summon quick-ask / floating scratch composer overlay from anywhere in the OS.
   - Native OS Notifications with actionable **Allow Once** / **Reject** / **Open Diff** buttons wired directly to `CoordinationService.ResolveAsk`.
2. **OS Shell Integration:**
   - Drag-and-drop folders from macOS Finder / Windows Explorer onto the sidebar to `RegisterProject`.
   - `soramux open [path]` CLI command focuses or launches the desktop app directly into a project/worktree.
3. **Privacy-First Voice Dictation (`Cmd+Shift+D`):**
   - Optional Web Speech / native OS Speech framework (`SFSpeechRecognizer` on macOS, Windows Speech, or local self-hosted Whisper HTTP endpoint configured alongside `TextGenerator`) streaming dictated text into `PromptEditor` and diff review comments, with optional custom project vocabulary list in `soramux.toml`.

---

## 6. Mobile Companion: Responsive Tailscale PWA + Daemon-Native VAPID Web Push

Rather than maintaining duplicate Swift and Kotlin codebases before v1.0, deliver 95% of T3 Code / Orca mobile remote-control utility directly from `soramuxd` + `packages/web-ui`:

### 6.1 Mobile-First Responsive Layout (`packages/web-ui`)

- When viewport `< 768px` (`use-mobile.ts` already exists at `packages/web-ui/src/hooks/use-mobile.ts`!):
  - Bottom navigation bar switching cleanly between **Inbox (Needs Attention)**, **Sessions**, **Transcript / Composer**, **Changes (Mobile Unified Diff)**, and **Terminal** (with virtual extra-key bar: `Esc`, `Tab`, `Ctrl`, `↑`, `↓`, `/`).
  - **1-Tap Pairing via Tailscale / WireGuard QR Code:** In **Settings → Remote & Mobile**, when Tailscale (`100.x.y.z` / `*.ts.net` HTTPS cert via `tailscale cert`) is detected, `soramuxd` displays a scannable QR code issuing a revocable, device-named mobile session cookie (30-day sliding expiry, revocable per device in Settings!).

### 6.2 Self-Hosted RFC 8030 / VAPID Web Push (`WebPushActor`)

- Add `manifest.webmanifest` and a minimal Service Worker (`sw.js`) handling `push` and `notificationclick` events (installable on iOS 16.4+ Home Screen PWA and Android Chrome/Firefox!).
- On first startup, `soramuxd` generates an ECDSA P-256 VAPID keypair via **`aws-lc-rs`** (stored in SQLite `0015_web_push_subscriptions.sql`).
- When a mobile PWA registers via `ClusterService.RegisterPushSubscription`, `EventBusActor` dispatches RFC 8291 (`aes128gcm` encrypted payload via `aws-lc-rs`) Web Push notifications via the daemon's existing `hyper-rustls` WebPKI client whenever:
  - A session enters `SESSION_STATUS_WAITING_ASK` (payload carries only truncated non-secret session title + ask kind; tapping opens straight into the Ask card!).
  - A long-running turn (> 60 s) or `AutomationBot` run completes or fails.
- **Zero T3/Orca relay servers involved**—push payloads are end-to-end encrypted (`aes128gcm`) between the user's `soramuxd` and their phone browser's push endpoint!

---

## 7. Additive Protobuf Contract (`proto/soramux/v1/cluster.proto`)

```protobuf
service ClusterService {
  // ... existing RPCs ...

  // Zero-config remote SSH peer bootstrap (operator only, ADR 0021).
  rpc BootstrapSshPeer(BootstrapSshPeerRequest) returns (PeerNode);

  // Mobile pairing & VAPID Web Push subscriptions (operator only, ADR 0021).
  rpc CreateMobilePairingInvite(CreateMobilePairingInviteRequest) returns (MobilePairingInvite);
  rpc ListPairedDevices(Empty) returns (ListPairedDevicesResponse);
  rpc RevokePairedDevice(RevokePairedDeviceRequest) returns (Empty);
  rpc GetVapidPublicKey(Empty) returns (VapidPublicKeyResponse);
  rpc RegisterPushSubscription(RegisterPushSubscriptionRequest) returns (Empty);
  rpc UnregisterPushSubscription(UnregisterPushSubscriptionRequest) returns (Empty);
}

enum SshPeerMode {
  SSH_PEER_MODE_UNSPECIFIED = 0; // Auto: SSH_TUNNEL by default; DIRECT_MTLS when peer_listen_addr set
  SSH_PEER_MODE_SSH_TUNNEL = 1; // Zero remote TCP ports; forwards remote UDS over ssh
  SSH_PEER_MODE_DIRECT_MTLS = 2; // Starts/connects remote --peer-listen over X25519MLKEM768 mTLS
}

message BootstrapSshPeerRequest {
  string ssh_destination = 1; // e.g. "keiko@devbox.tailnet"
  uint32 ssh_port = 2; // 0 = default (22 / ~/.ssh/config)
  string alias = 3;
  SshPeerMode mode = 4;
  string remote_peer_listen_addr = 5; // Used when mode == DIRECT_MTLS
  bool install_if_missing = 6;
}

message CreateMobilePairingInviteRequest {
  string device_label = 1;
  uint32 ttl_seconds = 2; // One-time pairing link TTL, default 300s, max 900s
}

message MobilePairingInvite {
  string invite_id = 1;
  string pairing_url = 2; // Tailscale https://<node>.ts.net/... one-time exchange URL
  int64 expires_unix_ms = 3;
}

message PairedDevice {
  string device_id = 1;
  string device_label = 2;
  int64 paired_unix_ms = 3;
  int64 last_seen_unix_ms = 4;
  bool push_enabled = 5;
}

message ListPairedDevicesResponse {
  repeated PairedDevice devices = 1;
}

message RevokePairedDeviceRequest {
  string device_id = 1;
}

message VapidPublicKeyResponse {
  string public_key_base64url = 1;
}

message RegisterPushSubscriptionRequest {
  string device_id = 1;
  string endpoint = 2;
  string p256dh_base64url = 3;
  string auth_base64url = 4;
}

message UnregisterPushSubscriptionRequest {
  string endpoint = 1;
}
```

---

## 8. Verification Gates

1. **Embedded Single-Binary Smoke Test:** Build `cargo build --release -p soramux-daemon --features embed-web`, copy `target/release/soramuxd` to an empty `/tmp` directory with no repo checkout, launch `soramuxd --web`, and assert `GET /` and hashed JS/CSS assets return `200 OK` with expected CSP and Host/Origin protections.
2. **SSH Tunnel Peer E2E Test:** Spin up a local `sshd` (or mock SSH transport wrapper) to a second `soramuxd` instance with **zero TCP listeners**; run `BootstrapSshPeer{mode: SSH_TUNNEL}` and assert `ListProjects`, `CreateSession`, and `/ws/pty` proxy across the UDS-over-SSH tunnel cleanly.
3. **Desktop Zero-Port Assertion:** Launch `apps/desktop` (Tauri 2) and assert `ss -tulpn` / `lsof -iTCP -sTCP:LISTEN` shows **zero** TCP sockets owned by `soramux` or `soramuxd`.
4. **RFC 8291 Web Push Encryption Test:** Verify P-256 ECDH + `aes128gcm` payload encryption and ES256 VAPID JWT generation on `aws-lc-rs` against standard RFC 8291 test vectors without introducing `ring` or `chrono`.
