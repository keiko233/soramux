# AGENTS.md — soramux

Canonical instructions for coding agents working **on** this repository (`CLAUDE.md` is a symlink
to this file). Read this first, then the doc relevant to your change.

soramux is a distributed multi-agent coding orchestrator: a Rust daemon (`soramuxd`) that runs and
coordinates coding agents (Claude Code, Codex, Antigravity, OpenCode, …) in isolated git worktrees,
driving them **natively over ACP** (Agent Client Protocol) with a PTY fallback, plus a companion
CLI/MCP server (`soramux`) and a minimal Web UI.

- Repository: <https://github.com/keiko233/soramux> · License: AGPL-3.0-or-later
- Master spec: [docs/SPEC.md](docs/SPEC.md) — the source of truth for scope and phases.

## Map

| Path                                                                    | What                                                                              |
| :---------------------------------------------------------------------- | :-------------------------------------------------------------------------------- |
| `proto/soramux/v1/`                                                     | Canonical RPC contract (ConnectRPC). Single source of truth.                      |
| `crates/soramux-proto`                                                  | Generated Rust code (buffa + connect-rust). **Never hand-edit `src/generated/`.** |
| `crates/soramux-core`                                                   | Pure domain types & traits. No I/O, no async runtime, no network deps.            |
| `crates/soramux-{storage,transport,runtime}`                            | SQLite+redb / UDS+Named Pipe / ACP client, PTY, drivers, worktrees                |
| `crates/soramux-daemon`                                                 | `soramuxd` binary — the only crate wiring the layers together                     |
| `crates/soramux-sdk`, `crates/soramux-cli`                              | Typed client SDK; `soramux` CLI, `soramux mcp`, `soramux acp`                     |
| `xtask/`                                                                | `cargo xtask ledger` — architecture & prohibited-dependency checks                |
| `packages/proto-ts`                                                     | Generated TS (protobuf-es v2). **Never hand-edit `src/gen/`.**                    |
| `packages/tokens`, `packages/web-ui`                                    | DTCG design tokens; Phase 2 Web UI                                                |
| `docs/architecture/`, `docs/protocols/`, `docs/standards/`, `docs/adr/` | Design docs, wire protocols, coding standards, decisions                          |

## Commands (all must pass before you hand work back)

```sh
# One-shot: every CI gate below (`--no-test` skips tests, `--frontend` adds the pnpm gates)
cargo xtask check

# Rust (toolchain pinned by rust-toolchain.toml: stable 1.100.1)
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p soramux-daemon --features embed-web --all-targets -- -D warnings
cargo test --workspace                  # includes the real-`soramuxd`-binary boot smoke test
cargo xtask ledger                      # layering, core purity, prohibited crates/npm packages
cargo deny check licenses bans sources  # when Cargo.lock changes (advisories: see ci.md)

# Protobuf (after editing proto/)
pnpm proto:lint                         # buf lint + buf format check
pnpm proto:gen                          # regenerate Rust + TS; commit the output
pnpm proto:breaking                     # once main exists

# Frontend
pnpm install && pnpm build && pnpm typecheck && pnpm lint && pnpm knip && pnpm test && pnpm format:check
```

One-time setup for codegen: `cargo install --locked protoc-gen-buffa protoc-gen-buffa-packaging connectrpc-codegen`.

## Hard rules

1. **Community first.** Prefer mature crates/libraries (`ractor`, `sqlx`, `redb`, `bollard`, `gix`,
   `connectrpc`, `agent-client-protocol`, `rmcp`, …). Writing a custom replacement requires an ADR
   in `docs/adr/` first.
2. **Layering** ([architecture-ledger.md](docs/standards/architecture-ledger.md)): storage /
   transport / runtime depend only on core + proto, never on each other; only the daemon wires them.
   `cargo xtask ledger` enforces it.
3. **Errors**: libraries use `thiserror` enums; only `soramux-daemon`, `soramux-cli` and `xtask` may
   use `anyhow`. No `unwrap()` outside tests (`clippy::unwrap_used = deny`). Never swallow errors.
4. **ACP-native** ([ADR 0006](docs/adr/0006-acp-native-agent-integration.md)): agents with an ACP
   entrypoint are driven over ACP via the official SDK; never hand-roll ACP JSON-RPC, never
   re-model ACP payloads in protobuf (relay them verbatim in `AcpUpdate`), never infer agent state
   by scraping PTY output.
5. **Contract changes** go through `proto/` + `pnpm proto:gen` and are committed together with the
   generated code. After the first release, breaking changes need an ADR.
6. **Prohibited** (SPEC §4.2): `portable-pty 0.9`, `gxhash`, `mimalloc` v3, `chrono` (use `jiff`),
   `openapi-typescript`/`openapi-fetch`/`openapi-react-query`, `rspc`, nightly-only language features,
   1-second JSON WebSocket polling.
7. **Security**: default mode opens zero TCP ports (UDS / Named Pipe). ACP `fs/*` and `terminal/*`
   are confined to the session worktree/runtime. Never log tokens.
8. **Minimal human UX**: the primary Web UI shows only Active Sessions, Needs Attention, Quota and
   Transcript/Terminal/Diff. Power features go to the CLI/MCP or the Settings window.
9. **Frontend layering**: only `src/api/` talks to the daemon (connect-query hooks +
   `EventStreamManager`); no raw `fetch`/`WebSocket` in components.
10. **Frontend naming**: every hand-authored file and directory under `packages/` is lowercase
    kebab-case, including components, hooks, API modules, platform helpers, and tests
    (`account-quota-panel.tsx`, `use-window-lifecycle.ts`). Exported components/types stay
    PascalCase; hooks/functions/values stay camelCase. `oxlint` enforces filenames; only
    framework-required router names, route-private `_modules/` directories, and generated code are
    exempt
    ([frontend-style.md](docs/standards/frontend-style.md)).
11. **Route-local code** lives in `_modules/` next to its owning route (components, hooks, utils,
    schemas, constants) and is never imported across route subtrees.
    `routeFileIgnorePattern: "_modules"` keeps it out of TanStack Router generation; reusable
    code belongs in `features/<slice>/`.

## Working conventions

- Standards: [rust-style.md](docs/standards/rust-style.md), [frontend-style.md](docs/standards/frontend-style.md),
  [ci.md](docs/standards/ci.md) (CI layout, CI-safe test rules, what to do when `main` is red).
- Keep docs in sync: if you change behavior described in `docs/`, update the doc in the same change.
- Worktrees created by soramux live in `<repo>/.worktree/<slug>/` (git-ignored). Don't put
  worktrees elsewhere.
- Commit messages: Conventional Commits (`feat(runtime): …`, `fix(proto): …`, `docs(adr): …`).
- Every new source file starts with the SPDX header used across the repo where the language allows
  comments (`// SPDX-License-Identifier: AGPL-3.0-or-later` in `.proto`/TS; Rust crates inherit the
  workspace `license`).
