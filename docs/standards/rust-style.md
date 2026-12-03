# Rust Style

> Status: Accepted · Canonical source: docs/SPEC.md §1.2, §4

All Rust code follows the [Google Rust Style Guide](https://google.github.io/styleguide/rustguide.html)
plus the `clash-nyanpasu`-inspired workspace conventions below. Tooling enforces most of it; review
enforces the rest.

## Toolchain

- Stable **1.100.1**, pinned in `rust-toolchain.toml` (with `rustfmt` + `clippy`). Edition 2024,
  resolver 3 (the edition default; MSRV-aware resolution).
- No nightly-only language features in workspace crates (`gen_blocks`, `ergonomic_rc`, …).
  Stable 1.100 features (`let` chains, `if let` guards, async closures, `core::mem::DropGuard`, …)
  are welcome.
- Dev-only speedups (`rust-lld`, `wild`, `cranelift`, `-Z polonius=next`) go in your personal
  `~/.cargo/config.toml`, never in the repo.

## Formatting & lints

- `cargo fmt --all` with `rustfmt.toml` (`style_edition = "2024"`, `max_width = 100`).
- Every crate has `[lints] workspace = true`. Workspace lints (root `Cargo.toml`):
  - rust: `unsafe_code = deny`, `unsafe_op_in_unsafe_fn = deny`, `rust_2018_idioms`,
    `missing_debug_implementations`, `unused_qualifications`.
  - clippy: `pedantic = warn`, `unwrap_used = deny`, `expect_used = warn`, `dbg_macro = deny`,
    `todo`/`unimplemented = warn`, `undocumented_unsafe_blocks = deny`,
    `allow_attributes_without_reason = warn`, `mem_forget = deny`, `large_futures = warn`.
  - cargo: `unused_workspace_dependencies` (default warn) — only list crates in
    `[workspace.dependencies]` once something uses them.
- CI runs clippy with `-D warnings`, so every warning is an error.
- `clippy.toml`: unwrap/expect allowed in tests; `std::sync::RwLock` and `std::time::SystemTime`
  are disallowed (use actors / `jiff`); project vocabulary for `doc_markdown`.
- Suppressions must be scoped and justified: `#[expect(clippy::xyz, reason = "…")]` preferred over
  `#[allow]`; crate-wide allows need review.

## Unsafe

`unsafe_code` is denied workspace-wide. Platform code that needs it (Windows SDDL named pipes,
`SO_PEERCRED`) opts in **per module** with `#![allow(unsafe_code, reason = "…")]`, and every block
carries a `// SAFETY:` comment (`undocumented_unsafe_blocks = deny`). Prefer safe wrappers
(`rustix`, `windows` safe APIs) first.

## Errors

- Library crates (`core`, `storage`, `transport`, `runtime`, `sdk`, `proto`): typed `thiserror`
  enums, one per crate (or per module when large). Wrap lower layers with `#[from]`.
- Binaries (`soramux-daemon`, `soramux-cli`) and `xtask`: `anyhow` with `.context(...)`.
- Never swallow errors: log with `tracing` _and_ propagate, or handle explicitly.
- RPC handlers map domain errors to Connect codes in one place per service (see
  docs/protocols/connectrpc-and-pty.md).

## Async, concurrency & state

- Tokio runtime; shared mutable daemon state lives inside `ractor` actors, not
  `Arc<RwLock<HashMap>>` (ADR 0002). Handlers are thin and talk to actors via `call!`/`cast!`.
- Traits with async methods use `fn … -> impl Future<Output = …> + Send` so they work with
  multi-threaded executors; avoid `async-trait` unless dyn-dispatch is required.
- Never block in async code; use `spawn_blocking` for blocking I/O.

## Time, IDs, hashing, allocation

- Time: `jiff` only (`chrono` is banned). Wire format: `*_unix_ms: i64`.
- IDs: UUIDv7 via `soramux_core::ids` newtypes; parse at the boundary, pass typed ids inside.
- Hash maps: std or `foldhash`; never `gxhash`.
- Global allocator (daemon only): `mimalloc 0.1.x` without the `v3` feature.

## Testing

- Unit tests next to the code (`#[cfg(test)] mod tests`); integration tests in `crates/*/tests/`.
- Use temp dirs for any database or worktree; no shared global state between tests.
- Pure logic belongs in `soramux-core` where it is trivially testable.

## Dependencies

- Add versions to root `[workspace.dependencies]` and reference with `foo.workspace = true`.
- Before adding a crate, check the community-first rule and the prohibited list; custom
  replacements of established crates need an ADR.
- `default-features = false` where the default pulls unneeded I/O/TLS stacks.

### Approved crates

Verified versions for upcoming work (add to the workspace catalogue when first used):

| Area       | Crate                                                                                       | Version                 |
| :--------- | :------------------------------------------------------------------------------------------ | :---------------------- |
| HTTP / RPC | `axum`                                                                                      | 0.8.9                   |
|            | `tower`                                                                                     | 0.5.3                   |
|            | `tower-http` (`fs`: `ServeDir` for `--web` assets)                                          | 0.7.1                   |
|            | `hyper-util`                                                                                | 0.1.21                  |
|            | `connectrpc` (+ `buffa`)                                                                    | 0.9.x                   |
| Actors     | `ractor`                                                                                    | 0.16.6                  |
| Storage    | `sqlx` (sqlite, WAL)                                                                        | 0.9.1                   |
|            | `redb`                                                                                      | 5.0.0                   |
| Containers | `bollard`                                                                                   | 0.22.0                  |
| Agents     | `agent-client-protocol`                                                                     | 5.6.1 (protocol v1)     |
| MCP        | `rmcp`                                                                                      | 3.12.0                  |
| PTY        | `pty-process` (Unix) / `conpty` (Windows)                                                   | 0.5.4 / 0.7.0           |
| Windows    | `windows`                                                                                   | 0.62.2                  |
| Time       | `jiff`                                                                                      | 1.0.3                   |
| Federation | `ed25519-dalek` (`pkcs8`, `pem`; peer identity)                                             | 3.0.0                   |
|            | `rustls` / `tokio-rustls` (`ring` provider only, TLS 1.3 mTLS; never `aws_lc_rs`)           | 0.23.46 / 0.26.6        |
|            | `hyper-rustls` (`default-features = false`, `ring` + `webpki-tokio`) / `webpki-roots`       | 0.27.10 / 1.0.12        |
|            | `rcgen` (`ring`; self-signed Ed25519 peer certificates)                                     | 0.14.10                 |
| Archives   | `tar` (`default-features = false`), `flate2`, `zip` (`default-features = false`, `deflate`) | 0.4.46 / 1.1.11 / 9.9.0 |
| Misc       | `foldhash` 0.2.0, `mimalloc` 0.1.52, `directories` 6.0.0, `toml` 1.2.3, `tempfile` 3.27.0   |                         |

## Documentation

- Every public item has a doc comment; module docs explain the "why" and link to the relevant
  `docs/` page.
- Use backticks for identifiers; keep comments current — stale docs are bugs.
