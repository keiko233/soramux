# Worktree Management

> Status: Draft (Phase 1 scaffolding) · Canonical source: docs/SPEC.md §3

Managed worktrees are the isolation unit for agent sessions. Every soramux-created worktree lives under the registered repository's `.worktree/` directory, is bound one-to-one to a session, and is serialized through `WorktreeManagerActor` for all mutations.

## Directory Standard

For a registered project with canonical root `<repo_root>`, worktrees are strictly:

```text
<repo_root>/.worktree/<session-slug>/
```

Rules:

- `<repo_root>` is the canonical Git repository root, not a worktree path. Resolve symlinks and relative paths before registration.
- A worktree path is always exactly one level below `.worktree/`; no nested session directories.
- Paths are absolute in storage and in `Session.working_dir`; relative paths are accepted only at the CLI boundary and canonicalized immediately.
- A worktree is bound to at most one active session. Reuse requires explicit unlock and re-registration.
- The daemon never creates worktrees in `/tmp`, sibling directories, or inside the main working tree.
- `Session.working_dir` is either the worktree path or the repository root when `is_worktree` is false.

## ACP File and Terminal Confinement

ACP worktree interactions stay inside the bound session directory, enforced by the ACP client (`AcpClientActor`) and the runtime driver:

- `fs/read_text_file` / `fs/write_text_file` paths are canonicalized and must resolve inside `Session.working_dir` (the bound `.worktree/<slug>`); symlink escapes are rejected with a JSON-RPC error, never silently redirected (SPEC §6.5).
- `terminal/*` requests run through `RuntimeDriver::exec_helper` in the same isolation boundary, so their cwd and mounts are the worktree (and `/workspace` in container mode), not the daemon's own environment.
- ACP writes are ordinary worktree file changes, so the Diff view (`WorkspaceService.GetGitDiff`) reflects them; soramux keeps no separate agent-write log.

## Exclude File

On first initialization for each project, `WorktreeManagerActor` appends `.worktree/` to `<repo_root>/.git/info/exclude`. It must:

- edit the common gitdir's `info/exclude`, never the tracked `.gitignore`;
- be idempotent: check for an existing line before appending;
- preserve existing content and line endings;
- create `info/` only when the repository has no exclude file;
- re-verify after repository operations such as clone or `git worktree repair`.

The operation never dirties tracked files and never stages changes.

## Slug Rules (Proposed)

The spec requires `<session-slug>` but does not define its normalization. This proposal keeps paths portable across Linux, macOS, Windows, and containers:

- Derive from the session title, or `session-<id>` when the title is empty or non-ASCII.
- Lowercase ASCII letters, digits, and `-` only: `[a-z0-9-]`.
- Collapse runs of `-`; trim leading and trailing `-`.
- Maximum 48 characters, including any collision suffix.
- If the normalized slug is empty, use `session`.
- On collision, append `-2`, `-3`, and so on, truncating the base as needed.
- The slug is allocated atomically by `WorktreeManagerActor` after checking the filesystem and the `worktrees` table.
- Branch names are separate from slugs; a branch may use a more descriptive name but must be valid for `git`.
- Reserved names such as `.` and `..`, Windows device names, and names ending in `.git` are rejected.

Slugs are stable for the lifetime of the worktree. Renaming a session does not move the path.

## Serialization and Ownership

All create, analyze, lock, unlock, prune, and cleanup operations for a project pass through a single mailbox:

```rust
enum WorktreeMsg {
    Create {
        project_id: String,
        session_id: String,
        branch_name: Option<String>,
        reply: RpcReplyPort<WorktreeInfo>,
    },
    Analyze {
        project_id: String,
        reply: RpcReplyPort<AnalyzeWorktreesResponse>,
    },
    Prune {
        project_id: String,
        dry_run: bool,
        include_dirty: bool,
        reply: RpcReplyPort<PruneWorktreesResponse>,
    },
    Lock {
        path: String,
        session_id: String,
        reply: RpcReplyPort<()>,
    },
    Unlock {
        path: String,
        reply: RpcReplyPort<()>,
    },
}
```

Serialization prevents concurrent `git worktree add`/`remove` races, branch conflicts, and duplicate slug allocation. The actor may run read-only analysis concurrently with the Git adapter, but mutations for one project are ordered. Lock records are persisted in SQLite and mirrored in memory so a daemon restart can recover ownership.

`SessionActor` requests creation and cleanup through this mailbox. It never shells out to `git worktree` itself.

## Rust Build Cache Modes

Parallel Rust agents can otherwise create multiple multi-gigabyte target directories.

### Mode A: `sccache` plus per-worktree `target/`

- One shared `sccache` directory across host sessions and containers.
- Each worktree keeps its own `target/` directory to avoid Cargo lock contention during concurrent tests.
- Set `RUSTC_WRAPPER=sccache` and a shared `SCCACHE_DIR`.
- Safest default for concurrent `cargo test`.

### Mode B: Shared `CARGO_TARGET_DIR`

- Point all worktrees at `<repo_root>/.worktree/.shared-target`.
- Rely on Cargo's built-in file locking.
- Optionally use Copy-on-Write reflinks (`cp --reflink=auto`) on Btrfs, XFS, or APFS.
- Intended for projects that prefer artifact reuse over maximum build concurrency.

Mode B is opt-in per project. The selected mode is stored on the project and surfaced in `Project.share_rust_build_cache`/`build_cache_mode`. The `.shared-target` directory is excluded from worktree analysis and pruning.

## Node and pnpm

Share the host `PNPM_STORE_DIR` across worktrees and containers. The store is content-addressed and safe to share; `node_modules` remains per-worktree. Do not mount a shared `node_modules` or a shared `.pnpm` virtual store into multiple worktrees.

## Agent CLI Surface

The CLI exposes management commands primarily to agents, with matching ConnectRPC methods where the proto already defines them:

```text
soramux worktree list --project <id>
soramux worktree analyze --project <id>
soramux worktree prune --project <id> --dry-run
soramux worktree prune --project <id> --apply [--include-dirty]
soramux worktree lock --session <session_id>
soramux worktree unlock --session <session_id>
```

- `list` shows path, branch, bound session, disk bytes, dirty state, unmerged commits, and lock state.
- `analyze` reports per-worktree disk usage, dirty files, unmerged commits, orphaned worktrees, `target/` bloat, and branch conflict risk.
- `prune` defaults to dry-run; `--apply` is explicit.
- `lock`/`unlock` control whether the worktree can be cleaned up.
- The CLI maps these to `WorkspaceService.AnalyzeWorktrees` / `PruneWorktrees` / `LockWorktree` / `UnlockWorktree`. Locks use native `git worktree lock --reason` and are mirrored in SQLite.

## Safety Rules

- Prune never deletes a dirty worktree unless `include_dirty` is true. The default is false.
- Prune is dry-run by default; `--apply` or `dry_run: false` is required to mutate.
- Never prune the main working tree, a locked worktree, a worktree bound to a running session, or a path outside `<repo_root>/.worktree/`.
- Verify the target is a registered worktree and that its path canonicalizes under `.worktree/` before deletion.
- Reject a symlinked or non-directory `.worktree/` container itself; the daemon only treats paths whose canonical parent is the canonical `.worktree/` directory as managed.
- Run a fresh analyzer pass immediately before an apply; stale metadata is not sufficient.
- Report every removal and reclaimed bytes; on partial failure, stop and leave remaining worktrees untouched.
- Automatic cleanup on session archive/merge follows the same rules and skips dirty, locked, or unmerged worktrees unless explicitly configured.
- A worktree with unmerged commits is reported but not deleted unless the operator explicitly opts in.

## Cleanup Flow

```mermaid
flowchart TD
    Start["Prune request"] --> Validate["Validate project and worktree set"]
    Validate --> Analyze["Analyze disk, dirty, unmerged, locks"]
    Analyze --> Dry{"dry_run?"}
    Dry -->|"yes"| Report["Report candidates only"]
    Dry -->|"no"| Dirty{"dirty and not include_dirty?"}
    Dirty -->|"yes"| Skip["Skip and report"]
    Dirty -->|"no"| Unmerged{"unmerged commits?"}
    Unmerged -->|"yes"| Skip
    Unmerged -->|"no"| Remove["git worktree remove"]
    Remove --> Reclaim["Record reclaimed bytes"]
    Report --> End["Return summary"]
    Skip --> End
    Reclaim --> End
```

## Testing Rules

- Use temporary repositories; never run worktree tests against the soramux checkout.
- Assert exact paths under `<repo_root>/.worktree/`.
- Verify `.git/info/exclude` is edited idempotently and `.gitignore` is untouched.
- Cover slug normalization, 48-character truncation, collisions, reserved names, and non-ASCII titles.
- Verify serialization by racing concurrent create requests for the same project.
- Verify prune defaults, dirty protection, lock protection, and unmerged protection.
- Assert that container mounts use the worktree path and matching gitdir, not the repository root.

## Open Questions

- **Proposed:** Slug normalization and the 48-character limit are proposals; the spec does not define them.
- **Proposed:** Whether lock/unlock are ConnectRPC methods or CLI-only local operations is unresolved; the proto currently has no lock RPC.
- **Proposed:** The exact auto-cleanup policy on merge/archive, including unmerged-commit handling, needs product confirmation.
- **Proposed:** Mode A versus Mode B as the default is described as safe-optional; the default should be recorded in an ADR.
- **Proposed:** WorktreeID allocation and branch naming conventions are not specified.
