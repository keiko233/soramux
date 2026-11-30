# ADR 0004: `.worktree/` directory standard

> Status: Accepted · Date: 2026-12-01

## Context

`soramux` spawns many coding agents in parallel, each ideally in its own git
worktree. Ad-hoc worktrees under `/tmp` or sibling folders have real costs
(docs/SPEC.md §3):

- Rust `target/` directories can reach tens of gigabytes per worktree and are
  invisible to cleanup tooling when scattered.
- Container volume mounts become path-dependent and fragile when the host
  layout is arbitrary.
- Humans lose the mental model of "which sessions own which checkouts".

Requirements:

- Worktrees live in a predictable per-repo location so `WorktreeManagerActor`
  and `soramux worktree analyze|prune` can reason about them.
- Creating worktrees must never dirty the repository's tracked files.
- In `OciDriver` mode, `<repo_root>/.worktree/<slug>` mounts at `/workspace`
  and `<repo_root>/.git` mounts at its matching path so `git commit`/`diff`
  work inside the container.

## Decision

All `soramux`-created worktrees live at:

```text
<repo_root>/.worktree/<session-slug>/
```

On first initialization for a project, `WorktreeManagerActor` appends
`.worktree/` to **`<repo_root>/.git/info/exclude`** — never to the tracked
`.gitignore`. Exclude entries are idempotent and scoped to that clone; a new
clone gets its own entry on first use.

- Session creation with `create_worktree = true`
  (`CreateSessionRequest.create_worktree`) places the session's `working_dir`
  under this directory and binds a branch.
- `WorktreeInfo.path` in `WorkspaceService` is this path.
- Pruning (`PruneWorktrees`) is allowed to delete only directories under
  `<repo_root>/.worktree/` that the manager recognizes.
- The repository's own `.gitignore` keeps `/.worktree/` as a defense-in-depth
  ignore for the common case (see repo root `.gitignore`), but that is a repo
  convenience, not the mechanism. The authoritative, per-clone mechanism is
  `.git/info/exclude`, which avoids requiring a tracked-file change.

## Alternatives considered

- **Tracked `.gitignore` entry.** Easiest to review, but every managed
  project would get a dirty tracked file the first time `soramux` touched it;
  users would commit or revert it, creating churn and merge conflicts across
  branches. Rejected because "first use must not dirty the repo" is a hard
  UX constraint.
- **`/tmp/soramux-worktrees/<repo>/<slug>`.** Avoids repo changes but scatters
  gigabytes of Rust `target/` outside any project, is cleared by OS temp
  cleaners, and breaks predictable container mounts. Rejected.
- **Sibling `../<repo>.worktrees/<slug>`.** Discoverable but outside
  `<repo_root>`, so it breaks the `OciDriver` mount contract
  (`<repo_root>/.worktree/<slug>:/workspace`) and the project-scoped analyzer
  can reach outside its canonical root. Rejected.
- **No worktree management (agents share the main checkout).** Rejected:
  concurrent agents would collide on index/HEAD; the spec's
  `Session.is_worktree` and per-branch binding require real worktrees.
- **`git worktree add --no-checkout` bare layouts.** Plausible for speed, but
  agents need a checked-out tree; rejected for Phase 1.

## Consequences

- Positive: one predictable path per project; analyzer and pruner have a
  bounded search root; container mounts are mechanical.
- Positive: no tracked-file churn; `.git/info/exclude` is per-clone and
  merged-branch-safe.
- Negative: `.git/info/exclude` is invisible to code review and does not
  travel with `git clone`; a fresh clone relies on first-use initialization.
  Tests must assert idempotent exclude writing and that a second run adds no
  duplicate line.
- Negative: existing repos may already have a user-managed `.worktree/`
  directory; the manager must detect and refuse to prune unknown entries.
- Obligation: Rust/pnpm build-cache strategy (sccache vs shared
  `CARGO_TARGET_DIR` at `<repo_root>/.worktree/.shared-target`) is documented
  in docs/SPEC.md §3.2 and must not place shared caches inside a per-session
  worktree the pruner may delete. Docs in docs/architecture/
  worktree-management.md cover the details.

## Status

`Accepted` (2026-12-01). Binding for `WorktreeManagerActor` and the
`WorkspaceService` worktree tools.

## Date

2026-12-01

## Open Questions

- `<session-slug>` format is not specified: is it derived from session title,
  `session_id` (UUIDv7), or branch name, and what sanitization applies for
  Windows path rules? Needs a decision before Phase 1 ends.
- Should `.shared-target` be a reserved child name the manager refuses to
  treat as a session worktree, or should it live outside `.worktree/`?
- Does `git worktree add` on a repo with `core.worktree` or submodules need
  special handling? Not covered by the spec.
