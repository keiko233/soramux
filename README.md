# soramux

**Distributed multi-agent coding orchestrator.** Runs Claude Code, Codex, Antigravity, OpenCode,
and [ACP](https://agentclientprotocol.com/) agents in isolated worktrees and accounts via
`soramuxd`, `soramux` CLI/MCP, and Web UI. See [docs/SPEC.md](docs/SPEC.md).

## Highlights

- **ACP-native**: structured transcripts, tool calls, and permissions, with PTY fallback and
  `soramux acp`.
- **Zero-port daemon**: `soramuxd` over Unix socket / named pipe, with optional loopback Web UI.
- **Worktree-native**: isolated `<repo>/.worktree/<slug>/` per session with shared caches.
- **Multi-account & quota**: isolated profiles (host or rootless containers) with quota tracking.
- **Human-in-the-loop inbox**: centralized queue for agent questions and permission approvals.
- **Multi-cluster federation**: peer-to-peer orchestration across machines.

## Layout

```text
proto/soramux/v1/   ConnectRPC contract (source of truth)
crates/             Rust workspace (proto, core, storage, transport, runtime, daemon, sdk, cli)
xtask/              cargo xtask ledger & dev runner
packages/           pnpm workspace (proto-ts, tokens, web-ui)
docs/               SPEC, architecture, protocols, standards, ADRs
```

## Development

Requires Rust (`rust-toolchain.toml`), Node ≥ 24, pnpm ≥ 9, and `buf`.

```sh
pnpm install
pnpm dev            # start soramuxd + web-ui
```

Checks:

```sh
cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo xtask ledger
pnpm build && pnpm typecheck && pnpm lint && pnpm knip && pnpm test && pnpm format:check
```

Contributors and coding agents: read [AGENTS.md](AGENTS.md).

## License

[AGPL-3.0-or-later](LICENSE) © The soramux Authors
