# ADR 0021: Embedded Web UI Single-Binary Distribution, 1-Click SSH Peer Bootstrap, and Mobile PWA Web Push

## Context

`soramux` Phase 4 (`docs/SPEC.md` §7–§8) targets frictionless distribution and ubiquitous access across web, remote devboxes, and mobile devices. Currently, running the Web UI requires serving an external `packages/web-ui/dist` directory alongside `soramuxd`, pairing a remote Linux/macOS devbox requires manual binary installation and certificate/token exchange, and mobile operators receive no push alerts when sessions hit `SESSION_STATUS_WAITING_ASK`. Early development focuses on Web + PWA, deferring any native desktop client to Phase 4 (framework-agnostic).

## Decision

We will add an opt-in `embed-web` feature to `soramux-daemon` that bundles hashed `packages/web-ui/dist` assets + strict CSP into `soramuxd`, ship cross-platform release pipelines (`.github/workflows/release.yml`, `scripts/install.sh`, `scripts/install.ps1`, `flake.nix`), extend `ClusterService` with `BootstrapSshPeer` (supporting zero-port UDS-over-SSH and `X25519MLKEM768` direct mTLS) plus QR mobile pairing and `aws-lc-rs` ECDSA P-256 VAPID + RFC 8291 `aes128gcm` Web Push (`0015_web_push_subscriptions.sql`), and upgrade `packages/web-ui` into an installable responsive mobile PWA (`<768px` navigation + virtual terminal keybar + `Cmd+Shift+U` attention jump), as specified in [`docs/architecture/native-desktop-mobile-pwa-ssh-bootstrap-and-distribution.md`](../architecture/native-desktop-mobile-pwa-ssh-bootstrap-and-distribution.md). A native desktop shell (previously planned on Tauri 2) is intentionally deferred so early development stays focused on Web + PWA before choosing a native desktop framework in Phase 4.

## Alternatives considered

- **Early Tauri 2 desktop wrapper**: Removed to avoid maintaining a WebView desktop shell during early Web + PWA development; native desktop clients will be built directly in Phase 4 against `soramux-sdk` / `proto-ts` and local UDS/Named Pipe IPC without locking into Tauri.
- **Third-party cloud relay for mobile push payloads**: Rejected because sending prompt/ask text through an external relay violates `soramux`'s self-hosted privacy model; RFC 8291 `aes128gcm` encrypts push payloads end-to-end with the browser's P-256 key using `aws-lc-rs`.

## Consequences

- `soramuxd --web` works out-of-the-box from a single static binary when compiled with `--features embed-web`, while retaining `--web-static-dir` override for frontend hot reload.
- `BootstrapSshPeer` pairs remote SSH hosts in one command without requiring public inbound firewall ports.
- All Web Push cryptography reuses `aws-lc-rs` (`ADR 0013`), adding zero `ring` or OpenSSL dependencies.

## Status

`Proposed`

## Date

`2026-12-10`
