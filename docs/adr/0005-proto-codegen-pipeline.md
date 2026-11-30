# ADR 0005: Proto codegen pipeline

> Status: Accepted · Date: 2026-12-01

## Context

`proto/soramux/v1/` is the canonical contract (docs/SPEC.md §5). It must
produce:

- Rust message types/service traits for `soramux-proto`, used by daemon,
  SDK, and CLI (`connect-rust` + `buffa` per ADR 0001),
- TypeScript types and Connect service descriptors for `packages/proto-ts`,
  consumed by `@connectrpc/connect-web` and `@connectrpc/connect-query` v2.

Hard requirements:

- **One pipeline for both languages** so the contract cannot drift.
- **Generated code is checked in** so agents and reviewers can read it, CI can
  diff it, and builds do not require `protoc` at compile time.
- **Deterministic, reproducible output** across machines (CI runs on Linux,
  contributors on macOS/Windows).
- **Gated by `buf`**: lint, breaking-change checks against `main`, and a
  regenerate-then-verify step.
- `buf.yaml` (v2) already excepts `RPC_REQUEST_STANDARD_NAME`,
  `RPC_RESPONSE_STANDARD_NAME`, `RPC_REQUEST_RESPONSE_UNIQUE` because the
  canonical v1 contract deliberately reuses `Empty` and shared domain
  messages as RPC inputs/outputs.

## Decision

A **single root `buf.gen.yaml`** drives both languages via `buf generate`,
invoked from the root script **`pnpm proto:gen`**. All generated output is
**checked in**. Plugin binaries are installed locally, not via remote plugins.
The config sets `clean: true` so stale outputs from removed protos cannot
survive a regeneration, and `inputs: [{ directory: proto }]` so only the
canonical tree is an input.

### Rust (`crates/soramux-proto/src/generated/`)

Two plugin passes:

1. **`protoc-gen-buffa`** with `opt: views=true,json=true`, then
   **`protoc-gen-buffa-packaging`** with `strategy: all` (one packaging pass
   covers all files) into `crates/soramux-proto/src/generated/buffa`.
2. **`protoc-gen-connect-rust`** with `opt: buffa_module=crate::proto`, then
   **`protoc-gen-buffa-packaging`** with `strategy: all` and
   `opt: filter=services` into `crates/soramux-proto/src/generated/connect`.

`protoc-gen-buffa` emits message types and view/JSON helpers; the packaging
plugin emits the `mod.rs` files that wire the generated modules together.
The `buffa_module=crate::proto` option makes connect service traits refer to
crate-local message types rather than an external path.

Install:

```sh
cargo install --locked protoc-gen-buffa protoc-gen-buffa-packaging connectrpc-codegen
```

Binary names resolve as `protoc-gen-buffa`, `protoc-gen-buffa-packaging`,
and `protoc-gen-connect-rust` (from the `connectrpc-codegen` crate).

### TypeScript (`packages/proto-ts/src/gen`)

One plugin: **`protoc-gen-es` 2.x**, resolved from `node_modules`, with
`opt: [target=ts, import_extension=js]` (relative imports must carry `.js`
under Node ESM; TS resolves them). `include_imports: false`; the canonical
contract has no cross-file service imports beyond `common.proto`, and the
generator already emits imported message modules. Service descriptors come
from `@connectrpc/connect-query` v2 consuming the generated `GenService`
descriptors directly. Therefore `protoc-gen-connect-query` is **not** used;
there is no separate hook/codegen step.

### CI gates

```sh
buf lint
buf format --diff --exit-code
buf breaking --against '.git#branch=main'
pnpm proto:gen
git diff --exit-code   # generated output must match the committed output
```

`pnpm proto:lint` already runs `buf lint && buf format --diff --exit-code`;
`pnpm proto:breaking` runs the breaking check. CI should invoke the same
scripts, not hand-copied command lines.

`buf.gen.yaml` and `buf.yaml` are root-level and versioned (v2 schemas).
`buf generate` needs a local `protoc` (or `buf`'s bundled parser) in addition
to the plugins; plugin versions are pinned in CI install scripts, not
floating.

## Alternatives considered

- **`connectrpc-build` / `buffa-build` in `build.rs`.** Plausible: types
  regenerate during `cargo build`, so a proto edit and a build are one step.
  Rejected because it requires `protoc` and the plugins at **every** build on
  every machine, including `cargo check` in constrained containers; it hides
  generated code from agents/reviewers (nothing to read in-tree); and it
  makes the build non-hermetic and slow. Checked-in code with an explicit
  regenerate step is more debuggable and CI-diffable.
- **BSR remote plugins (`remote: buf.build/...`).** Plausible: no local plugin
  installs, consistent versions. Rejected because CI then depends on BSR
  network availability and authentication, which the spec's zero-network
  build goal does not want; local plugins via `cargo install --locked` are
  pinned and auditable.
- **Separate per-language pipelines (e.g. `cargo xtask` for Rust,
  `ts-proto` for TS).** Rejected: two configs drift, two commands to run, and
  the TS side would use a different IDL generator than the Rust side. One
  root `buf.gen.yaml` keeps the contract single-sourced.
- **`protoc-gen-connect-query` for TS.** Rejected because connect-query v2
  can consume `GenService` descriptors directly; the extra plugin/output
  would duplicate descriptors and complicate the diff gate.
- **Not checking in generated code.** Rejected: reviewers and agents could
  not inspect the actual wire types; CI would need the toolchain to compile.

## Consequences

- Positive: one command (`pnpm proto:gen`) regenerates both languages;
  generated code is reviewable and diffable; CI catches drift before merge.
- Positive: builds without `protoc` for normal `cargo build`/`pnpm build`; only
  the codegen step needs the toolchain.
- Negative: generated files are large and inflate diffs; reviews must
  distinguish hand-written from generated code (directory boundaries make this
  obvious: everything under `src/generated/` and `src/gen/` is generated).
- Negative: contributors need the three Rust plugins plus Node deps
  installed before regenerating; CI installs them explicitly.
- Negative: `views=true` doubles some generated surface (owned + view types);
  it is enabled deliberately for zero-copy decode paths and must be kept in
  sync when upgrading buffa.
- Obligation: `buf breaking --against '.git#branch=main'` requires a `main`
  ref in the local clone; CI checks out `main` or fetches it before breaking.
  Contract changes also require an ADR per docs/adr/README.md.

## Status

`Accepted` (2026-12-01). Binding for `crates/soramux-proto` and
`packages/proto-ts`; a change of generator or output layout requires a
superseding ADR.

## Date

2026-12-01

## Open Questions

- The exact `protoc-gen-es` 2.x minor and whether its `target=ts` output is
  stable enough for the `v2` connect-query descriptor types; pin a version in
  `packages/proto-ts/package.json` and verify with `tsc --noEmit`.
- Should the `buffa` views output live in its own directory to keep the
  default surface small? Current decision puts views and owned types in one
  `buffa` tree; revisit if compile times regress.
- `buf generate` requires a `protoc` binary or buf's bundled parser; the spec
  does not pin which. Pin it in the CI script and document locally.
