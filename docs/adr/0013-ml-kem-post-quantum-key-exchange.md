# ADR 0013: Migrate TLS key exchange to hybrid ML-KEM (`X25519MLKEM768`) via `aws-lc-rs`

## Context

`soramux` currently relies on `rustls 0.23.x` with the `ring` crypto provider across all three TLS surfaces:

1. **Multi-cluster federation mTLS** (`crates/soramux-transport/src/peer/tls.rs`): TLS 1.3-only mutual authentication with Ed25519 key pinning (`PeerListener` and `PeerClient`).
2. **ACP Registry HTTPS client** (`crates/soramux-daemon/src/registry.rs`, ADR 0010 §4.2): WebPKI `hyper-rustls` client for fetching `registry.json` and adapter archives.
3. **Quota probe HTTPS client** (`crates/soramux-daemon/src/quota/mod.rs`, ADR 0011): WebPKI `hyper-rustls` client for live usage probing.

Additionally, `crates/soramux-transport/src/peer/identity.rs` uses `rcgen` (with its `ring` feature) to generate self-signed Ed25519 X.509 certificates for peer mTLS.

Today, every TLS handshake uses classical ECDHE (`X25519` / `SECP256R1`), leaving recorded federation traffic vulnerable to "harvest now, decrypt later" (HNDL) quantum adversaries. The workspace previously adopted a `ring`-only convention (`Cargo.toml`, `docs/standards/rust-style.md`, `docs/architecture/acp-provider-resolution-and-terminal-mode.md`) to avoid `aws-lc-rs` / CMake build complexity. However, `ring` does not support ML-KEM (FIPS 203) or hybrid post-quantum TLS 1.3 key exchange (`X25519MLKEM768`), and has no committed roadmap to add it.

We need a production-grade, standards-compliant migration to hybrid ML-KEM key exchange while keeping federation upgrades smooth and preserving compatibility with public HTTPS servers.

## Decision

We will migrate `soramux`'s TLS cryptographic provider from `ring` to `aws-lc-rs` and enable hybrid post-quantum key exchange (**`X25519MLKEM768`**) with **prefer-PQ + classical fallback** as the default policy:

1. **Single Workspace Crypto Provider (`aws-lc-rs`):**
   - Switch `rustls`, `tokio-rustls`, `hyper-rustls`, and `rcgen` in workspace `Cargo.toml` (and member manifests) from the `ring` feature to `aws_lc_rs` (`aws-lc-rs`).
   - Remove `ring` from direct workspace TLS/cert dependencies so binaries do not link two parallel C/assembly crypto stacks.
   - Centralize `rustls::crypto::CryptoProvider` construction in `soramux-transport` (e.g., `peer_crypto_provider(policy)` and `webpki_crypto_provider()`) rather than scattering `default_provider()` calls across `soramux-transport` and `soramux-daemon`.
   - `soramux-core` remains strictly free of crypto/TLS/I/O dependencies (`cargo xtask ledger` unchanged).

2. **Federation mTLS Key-Exchange Policy (`Preferred` + Fallback, with `Required` Strict Switch):**
   - Introduce a `PeerPqPolicy` enum (`Preferred` | `Required`), defaulting to **`Preferred`**:
     - `Preferred` (default): offers `kx_groups = [X25519MLKEM768, X25519]` (with `X25519MLKEM768` first). Two upgraded daemons always negotiate `X25519MLKEM768`; an older classical-only peer can still complete a TLS 1.3 handshake via `X25519` during rolling upgrades.
     - `Required` (opt-in strict mode): restricts `kx_groups = [X25519MLKEM768]` only, rejecting any peer that cannot negotiate hybrid ML-KEM.
   - Expose the policy on the daemon CLI / environment (e.g., `--peer-pq-policy preferred|required`, `SORAMUXD_PEER_PQ_POLICY`) and thread it into `PeerListener` and `PeerClient`.
   - Retain TLS 1.3-only, mandatory Ed25519 client certificates, Ed25519 key pinning, ALPN (`h2` / `http/1.1`), and `x-soramux-peer-*` signed headers unchanged.

3. **Public WebPKI HTTPS Clients (`registry.rs` and `quota/mod.rs`):**
   - Use the shared `webpki_crypto_provider()` (`aws-lc-rs` default provider with `X25519MLKEM768` preferred ahead of `X25519`, `SECP256R1`, and `SECP384R1`).
   - Public HTTPS clients **must always retain classical fallback** so upstream registries, CDNs, and API endpoints without PQ TLS continue to work seamlessly.

4. **Observability & Verification Gates:**
   - Log `conn.negotiated_key_exchange_group()` at `tracing::debug!` after federation handshakes in `PeerListener` and `PeerClient` (never logging secrets or keys).
   - Add unit and integration tests asserting:
     - Default (`Preferred`) peer-to-peer handshakes negotiate `NamedGroup::X25519MLKEM768`.
     - `Preferred` mode falls back to `X25519` when talking to a classical-only peer.
     - `Required` mode rejects a classical-only peer at the TLS handshake layer.
     - All existing Phase 3 federation E2E checks (`crates/soramux-daemon/tests/federation_e2e.rs`) pass.

5. **Explicit Non-Goals (Scope Boundary):**
   - **Post-quantum signatures (ML-DSA / FIPS 204)** for peer identity certificates (`peer_identity.key`) and `x-soramux-peer-sig` headers are deferred to a future ADR; Ed25519 remains the authentication primitive.
   - **Session tokens** (`crates/soramux-transport/src/tokens.rs`, HMAC-SHA256) and **local IPC** (UDS / Named Pipe, no TLS) are unaffected.

## Alternatives considered

1. **Keep `ring` and implement a custom `SupportedKxGroup` combining `ring` X25519 with a pure-Rust `ml-kem` crate.**
   - _Why it was plausible:_ Avoids `aws-lc-rs` / CMake build dependencies and preserves the existing `ring`-only convention.
   - _Why it lost:_ Violates the Community-First Rule (`docs/SPEC.md` §1.2, `AGENTS.md` Rule #1) by introducing custom cryptographic protocol glue (IETF `draft-ietf-tls-ecdhe-mlkem` wire encoding, hybrid shared-secret concatenation, and key zeroization) when `rustls` + `aws-lc-rs` already ships an audited, spec-compliant `X25519MLKEM768` implementation.

2. **Enforce `X25519MLKEM768`-only immediately on federation mTLS with no fallback.**
   - _Why it was plausible:_ Simplest possible configuration with zero downgrade surface.
   - _Why it lost:_ Breaks rolling upgrades across multi-cluster deployments where peers cannot all restart simultaneously. Offering `Preferred` by default plus an explicit `Required` strict switch gives operators both safe rollouts and a zero-downgrade enforcement option.

3. **Do nothing (stay on classical ECDHE with `ring`).**
   - _Why it lost:_ Leaves cross-cluster traffic (source diffs, agent transcripts, PTY streams) exposed to harvest-now-decrypt-later attacks despite `rustls 0.23.46` already supporting hybrid ML-KEM out of the box.

## Consequences

- **Positive:**
  - Federation mTLS and PQ-capable public HTTPS connections gain FIPS 203 hybrid post-quantum confidentiality (`X25519MLKEM768`) with zero custom cryptographic code.
  - Consolidates TLS `CryptoProvider` setup into one audited location instead of three ad-hoc `ring::default_provider()` calls.
  - Supports both zero-downtime rolling upgrades (`preferred`) and strict PQ enforcement (`required`).
- **Negative / Obligations:**
  - Amends the previous `ring`-only / no-`aws-lc-rs` notes in `Cargo.toml`, `docs/standards/rust-style.md`, `docs/architecture/multi-cluster-mesh.md`, `docs/architecture/acp-provider-resolution-and-terminal-mode.md`, and `docs/SPEC.md` — all must be updated in the implementation PR.
  - Introduces `aws-lc-sys` native build requirements; CI (`.github/workflows/ci.yml` across `ubuntu-latest`, `macos-latest`, and `windows-latest`) must be verified to build cleanly without regressions, and `cargo deny check advisories` must pass.
  - `ClientHello` / `ServerHello` handshake messages grow by ~1.2 KiB due to ML-KEM-768 public keys and ciphertexts (negligible on persistent HTTP/2 peer pools and `/ws/pty` connections).

## Status

`Accepted` — amends the `ring`-only TLS provider policy in [ADR 0010](./0010-acp-provider-resolution-and-terminal-mode.md) §4.2 and `docs/architecture/multi-cluster-mesh.md`.

## Date

`2026-12-04`
