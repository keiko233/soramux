---
name: soramux-worktree
description: Use soramux worktree inspection and locking rules to keep isolated git checkouts clean and safe.
---

# soramux worktree

## Working boundary

Work only inside your assigned working directory. For isolated sessions that is
`<repo_root>/.worktree/<slug>/`; never create a worktree somewhere else. Do not
read, write, `cd` into, or run git commands in another session's worktree.

Treat the branch and checkout as borrowed state:

- Do not switch branches, rebase onto another branch, or force-push unless your
  task explicitly says so.
- Commit your own work on the current branch. Do not rewrite another session's
  commits.
- Leave the worktree clean enough for `prune` to reason about it; report
  uncommitted files instead of deleting them.

## Inspecting worktrees

Use `soramux worktree list --project ID` (MCP: `soramux_worktree_list`) for a
compact table and `soramux worktree analyze --project ID` (MCP:
`soramux_worktree_analyze`) for disk usage, dirty state, unmerged commits, and
orphans.

## Pruning

`soramux worktree prune --project ID` is a dry run. Review the reported
orphans, then re-run with `--apply` only when the task authorizes deletion.
Locked worktrees are never pruned. Pass `--include-dirty` only when you have
confirmed the dirty files are disposable.

## Locking

Use `soramux worktree lock SLUG --project ID [--reason TEXT]` (MCP:
`soramux_worktree_lock`) before long-running or expensive work that must
survive pruning. Unlock with `soramux worktree unlock SLUG --project ID`
(MCP: `soramux_worktree_unlock`) when the work is merged or abandoned. Never
lock a worktree belonging to another session.

## Build caches

Shared build caches are an optimization, not shared mutable state. Do not point
an agent at another worktree's `target/` directory. Use the repository's
configured shared cache mechanism; when the environment provides one, keep
absolute paths in generated output out of committed files.

## Reporting

Include the worktree path, branch, and `git status --short` result in your task
report. If you created commits, report their SHAs and whether the branch is
clean.

## Shared versus isolated sessions

A shared child session reuses the parent's working directory. In that mode,
coordinate file ownership before editing: two agents editing the same files in
parallel can overwrite each other's work. Prefer isolated worktrees for
independent implementation tasks.

An isolated worktree has its own branch. Do not assume the parent branch
contains your commits until the change is explicitly landed. Report the branch
and commit SHAs so the parent can integrate them.

## Conflict and cleanup rules

If the worktree is dirty with files you did not create, stop and inspect them
before modifying or deleting anything. Never run `git clean`, `git reset --hard`,
or `git checkout --` on a worktree you do not exclusively own.

When your task is complete:

1. Commit intentional changes.
2. Run the required verification.
3. Report remaining untracked or generated files.
4. Leave the worktree in place; the parent or operator decides whether to
   prune it.

Pruning an unmerged worktree loses work. Require explicit authorization before
`prune --apply` on a branch with unmerged commits.
