# ADR 0021: Embedded Web UI Single-Binary Distribution, 1-Click SSH Peer Bootstrap, Mobile PWA Web Push, and Tauri 2 Shell

## Context

`soramux` Phase 4 (`docs/SPEC.md` §7–§8) targets frictionless distribution and ubiquitous access across desktop, remote devboxes, and mobile devices. Currently, running the Web UI requires serving an external `packages/web-ui/dist` directory alongside `soramuxd`, pairing a remote Linux/macOS devbox requires manual binary installation and certificate/token exchange, mobile operators receive no push alerts when sessions hit `SESSION_STATUS_WAITING_ASK`, and desktop users lack a native zero-port OS window shell.

## Decision

We will add an opt-in `embed-web` feature to `soramux-daemon` that bundles hashed `packages/web-ui/dist` assets + strict CSP into `soramuxd`, ship cross-platform release pipelines (`.github/workflows/release.yml`, `scripts/install.sh`, `scripts/install.ps1`, `flake.nix`), extend `ClusterService` with `BootstrapSshPeer` (supporting zero-port UDS-over-SSH and `X25519MLKEM768` direct mTLS) plus QR mobile pairing and `aws-lc-rs` ECDSA P-256 VAPID + RFC 8291 `aes128gcm` Web Push (`0015_web_push_subscriptions.sql`), upgrade `packages/web-ui` into an installable responsive mobile PWA (`<768px` navigation + virtual terminal keybar + `Cmd+Shift+U` attention jump), and scaffold `apps/desktop` on Tauri 2 over local UDS/Named Pipe IPC without opening TCP ports, as specified in [`docs/architecture/native-desktop-mobile-pwa-ssh-bootstrap-and-distribution.md`](../architecture/native-desktop-mobile-pwa-ssh-bootstrap-and-distribution.md).

## Alternatives considered

- **Electron desktop wrapper over `--web` TCP loopback**: Rejected because Electron ships a redundant ~150 MB Chromium bundle and relies on local TCP ports rather than OS-authenticated UDS/Named Pipe IPC.
- **Third-party cloud relay for mobile push payloads**: Rejected because sending prompt/ask text through an external relay violates `soramux`'s self-hosted privacy model; RFC 8291 `aes128gcm` encrypts push payloads end-to-end with the browser's P-256 key using `aws-lc-rs`.

## Consequences

- `soramuxd --web` works out-of-the-box from a single static binary when compiled with `--features embed-web`, while retaining `--web-static-dir` override for frontend hot reload.
- `BootstrapSshPeer` pairs remote SSH hosts in one command without requiring public inbound firewall ports.
- All Web Push cryptography reuses `aws-lc-rs` (`ADR 0013`), adding zero `ring` or OpenSSL dependencies.

## Status

`Proposed`

## Date

`2026-12-10`
