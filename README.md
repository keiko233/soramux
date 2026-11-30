# soramux

**Distributed multi-agent coding orchestrator.** soramux runs many coding agents — Claude Code,
Codex, Antigravity, OpenCode and any [ACP](https://agentclientprotocol.com/) agent — in isolated git
worktrees and accounts, on one machine or across a federation of machines, and gives you one calm
place to watch them, answer their questions and approve their actions.

> Status: **Phase 1 scaffolding.** Nothing is usable yet. See [docs/SPEC.md](docs/SPEC.md).

## Highlights (planned)

- **ACP-native**: agents are driven over the Agent Client Protocol — structured transcripts, tool
  calls, plans and permission requests — with a PTY fallback for TUI-only tools. `soramux acp` lets
  ACP editors (Zed, JetBrains, …) drive soramux sessions too.
- **Zero-port local daemon** (`soramuxd`) over a Unix socket / Windows named pipe; optional hardened
  loopback Web UI.
- **Worktree-native**: every session gets `<repo>/.worktree/<slug>/`, with shared Rust/pnpm caches.
- **Multi-account isolation** on the host or in rootless Podman/Docker containers.
- **Human-in-the-loop inbox** for agent questions and ACP permission requests.
- **Multi-cluster federation** with Ed25519 peering (Phase 3).

## Layout

```text
proto/soramux/v1/   ConnectRPC contract (source of truth)
crates/             Rust workspace: proto, core, storage, transport, runtime, daemon, sdk, cli
xtask/              cargo xtask ledger (architecture checks)
packages/           proto-ts, tokens, web-ui (pnpm workspace)
docs/               SPEC, architecture, protocols, standards, ADRs
```

## Development

Requirements: Rust (pinned via `rust-toolchain.toml`), Node ≥ 24, pnpm ≥ 9, `buf`.

```sh
cargo install --locked protoc-gen-buffa protoc-gen-buffa-packaging connectrpc-codegen  # once
pnpm install
pnpm proto:gen
cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo xtask ledger
```

Contributors and coding agents: read [AGENTS.md](AGENTS.md).

## License

[AGPL-3.0-or-later](LICENSE) © The soramux Authors
