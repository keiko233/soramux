# Continuous Integration

> Status: Accepted · Workflows: `.github/workflows/{ci,audit,release}.yml`

CI enforces the same gates that [AGENTS.md](../../AGENTS.md) requires before handing work back. If
something passes locally, it must pass in CI, and the reverse. A red `main` is a P0: fix it or
revert the change before landing anything else.

## The rule: one entrypoint, run locally first

```sh
cargo xtask check              # what the CI "Rust" job runs: fmt, clippy (workspace + embed-web),
                               # soramux-core standalone, cargo test (incl. soramuxd boot smoke), ledger
cargo xtask check --no-test    # quick pre-commit pass
cargo xtask check --frontend   # also pnpm build/typecheck/lint/knip/test/format:check
cargo deny check licenses bans sources   # only when Cargo.lock changed
```

The gate list lives in one place: `RUST_GATES` / `TEST_GATE` / `FRONTEND_GATES` in
`xtask/src/main.rs`. The Linux Rust job calls `cargo xtask check` and does not repeat the commands.
To add, remove or change a Rust gate, edit xtask, not the workflow. Do not add CI-only Rust gates.
The only exceptions are things a single Linux machine cannot do, listed below.

Never push code that you built only with `--lib`, `-p <crate>`, or without `--all-targets`. These
narrower builds skip binaries, integration tests and feature-gated code, which is how compile errors
have reached `main` before.

## Workflows

| Workflow      | Trigger                                            | Blocks merge? | Purpose                                                         |
| :------------ | :------------------------------------------------- | :------------ | :-------------------------------------------------------------- |
| `ci.yml`      | every PR, push to `main`, merge queue              | yes (`CI OK`) | all deterministic gates                                         |
| `audit.yml`   | PRs/pushes that touch `Cargo.*`/`deny.toml`, daily | no            | RustSec advisories                                              |
| `release.yml` | tag `v*` (publishes); PRs touching release tooling | n/a           | multi-OS binaries + provenance; PR runs build but don't publish |

### `ci.yml` jobs

| Job          | Runs when (on PRs)                         | What                                                           |
| :----------- | :----------------------------------------- | :------------------------------------------------------------- |
| `rust`       | Rust, proto or toolchain files changed     | `cargo xtask check` on Linux                                   |
| `rust-cross` | same                                       | `cargo clippy --workspace --all-targets` on macOS + Windows    |
| `cargo-deny` | same                                       | `cargo deny check licenses bans sources` (policy: `deny.toml`) |
| `proto`      | `proto/`, buf config, generated code       | `buf lint`/format, `buf breaking` vs `main`, codegen drift     |
| `frontend`   | `packages/`, `apps/`, `proto/`, pnpm files | build, typecheck, oxlint, knip, vitest                         |
| `format`     | always                                     | `prettier --check .` (covers docs, YAML, JSON)                 |
| `CI OK`      | always                                     | fails if any job above failed or was cancelled                 |

On pushes to `main` and in the merge queue, every job runs regardless of paths. Branch protection
requires only **`CI OK`**, so adding or renaming jobs never needs a settings change. Add every new
job to `ci-ok.needs`.

## Writing CI-safe tests

The runner is a clean Linux, macOS or Windows VM with network access, `git` and an
**unauthenticated** `gh`, and no agent CLIs.

- **Hermetic.** Tests must not depend on the host's `gh`, `docker`, agent CLIs, `$HOME` contents
  or network services. Inject a fake binary through `PATH` in a temp dir, or treat "tool missing /
  unauthenticated" as a normal outcome. A test that passes only on a developer machine is a bug.
- **Platform-gated, not platform-broken.** Gate Unix-only code and tests with `#[cfg(unix)]`, and
  gate the constants, helpers and imports they use the same way. `rust-cross` builds with
  `-D warnings`, so an item that is unused on Windows fails the build. A `cfg(not(unix))` stub must
  keep the same signature as its Unix counterpart, including `async`.
- **PTY / process output.** Wait on the expanded result (`TAG=value`), never on text that also
  appears in the echoed command line.
- **No sleeps for synchronization.** Poll with a deadline.
- **Flaky = broken.** Never add retries or `#[ignore]` to make CI green. Fix the test, or gate it
  with a tracking issue linked in the attribute's reason.

## Security advisories

`audit.yml` runs `cargo deny check advisories`. It does not gate `CI OK`, because the RustSec
database changes independently of our code. When it goes red:

1. `cargo update -p <crate>` to a patched version, then commit `Cargo.lock` as
   `fix(deps): bump <crate> for RUSTSEC-YYYY-NNNN`.
2. If no patch exists and the issue is unreachable, add an `ignore` entry to `deny.toml` with a
   `reason` and a tracking issue.

A PR that touches `Cargo.lock` must leave `audit.yml` green.

## Workflow conventions

- `permissions: contents: read` at the top; grant more only to the job that needs it (see
  `release.yml` → `publish-release`).
- Every job sets `timeout-minutes`.
- Pin actions to a **major tag** of a Node 24 release (`actions/checkout@v7`, …). Dependabot
  (`.github/dependabot.yml`) proposes bumps weekly. Prefer `taiki-e/install-action` for prebuilt Rust tools over `cargo install`.
- Use the toolchain pinned in `rust-toolchain.toml`, installed with
  `rustup show active-toolchain || rustup toolchain install`. Never use `dtolnay/rust-toolchain@stable` or a containerized action, because they
  ignore or fight the pin.
- Only `main` writes the Rust cache (`save-if`), so PRs cannot evict it.
- No `RUSTFLAGS` in workflows. Lint strictness comes from `-D warnings` in the clippy gate and the
  workspace `[lints]` table, so local and CI builds share one cache configuration.
- Lint workflow edits with [`actionlint`](https://github.com/rhysd/actionlint) before pushing.
