# Architecture Ledger

> Status: Accepted · Canonical source: docs/SPEC.md §1.2 · Enforced by: `cargo xtask ledger` (CI)

The ledger is the machine-checked set of dependency rules that keeps soramux's layers honest.
Implementation: [`xtask/src/main.rs`](../../xtask/src/main.rs). Changing a rule means changing the
code **and** this document in the same PR, plus an ADR if it loosens a boundary.

## 1. Internal layering

```mermaid
flowchart TD
    proto["soramux-proto (generated)"]
    core["soramux-core (pure)"]
    storage["soramux-storage"]
    transport["soramux-transport"]
    runtime["soramux-runtime"]
    sdk["soramux-sdk"]
    daemon["soramux-daemon (soramuxd)"]
    cli["soramux-cli (soramux)"]
    core --> proto
    storage --> core
    transport --> core
    runtime --> core
    sdk --> core
    sdk --> transport
    daemon --> storage
    daemon --> transport
    daemon --> runtime
    cli --> sdk
```

| Crate               | May depend on (internal)                                                                   |
| :------------------ | :----------------------------------------------------------------------------------------- |
| `soramux-proto`     | —                                                                                          |
| `soramux-core`      | `soramux-proto` (default features **off**: messages only, no ConnectRPC)                   |
| `soramux-storage`   | `soramux-core`, `soramux-proto`                                                            |
| `soramux-transport` | `soramux-core`, `soramux-proto`                                                            |
| `soramux-runtime`   | `soramux-core`, `soramux-proto`                                                            |
| `soramux-sdk`       | `soramux-core`, `soramux-proto`, `soramux-transport` (client-side connectors)              |
| `soramux-daemon`    | `soramux-core`, `soramux-proto`, `soramux-storage`, `soramux-transport`, `soramux-runtime` |
| `soramux-cli`       | `soramux-core`, `soramux-proto`, `soramux-sdk`                                             |
| `xtask`             | —                                                                                          |

Storage, transport and runtime never depend on each other; only the daemon wires them. The CLI
never links the daemon — it talks to it over the socket via the SDK. A new workspace crate fails the
ledger until it is added to the table.

## 2. Error-handling boundary

`anyhow` may only be a (non-dev) dependency of `soramux-daemon`, `soramux-cli` and `xtask`.
Everything else uses `thiserror`.

## 3. Core purity

`soramux-core`'s **normal** dependency closure — as resolved by `cargo tree -p soramux-core`, i.e.
building core alone, without workspace feature unification — must not contain any of:
`tokio`, `async-std`, `smol`, `mio`, `socket2`, `hyper`, `hyper-util`, `axum`, `tower`,
`connectrpc`, `reqwest`, `sqlx`, `redb`, `bollard`, `ractor`, `agent-client-protocol`,
`pty-process`, `conpty`, `portable-pty`, `windows`.

CI additionally runs `cargo check -p soramux-core` on its own so core cannot accidentally rely on
features that other crates enable.

## 4. Prohibited dependencies (SPEC §4.2)

| Ecosystem | Banned                                                                          | Reason                                  |
| :-------- | :------------------------------------------------------------------------------ | :-------------------------------------- |
| Rust      | `chrono`                                                                        | use `jiff`                              |
| Rust      | `gxhash`                                                                        | needs `+aes`; breaks non-AES ARM        |
| Rust      | `portable-pty` 0.9.x                                                            | Windows ConPTY DSR hang                 |
| Rust      | `mimalloc` / `libmimalloc-sys` with feature `v3`                                | >4 GiB upstream memory bug              |
| Rust      | `rspc`                                                                          | unmaintained                            |
| npm       | `openapi-typescript`, `openapi-fetch`, `openapi-react-query`, `rspc`, `@rspc/*` | unmaintained / superseded by ConnectRPC |

The Rust checks scan every crate that can actually be compiled — `cargo tree --workspace
--all-features --target all -e normal,build,dev` (including transitive deps). `Cargo.lock` alone is
not used because it also lists optional dependencies reachable only through weak `dep?/feature`
edges that are never built (e.g. `serde_with`'s optional `chrono`, pulled into the lockfile by
`agent-client-protocol`). The npm check scans the root and `packages/*/package.json`.

## 5. Frontend layering (review + lint)

Within `packages/web-ui`: `src/api/` is the only place that talks to the daemon;
`src/components/ui/` has no domain logic; `src/features/*` never import each other's internals.
See [frontend-style.md](frontend-style.md). (Automated import-boundary linting is a follow-up.)

## Running

```sh
cargo xtask ledger     # prints "architecture ledger: OK" or the list of violations, exit 1
```
