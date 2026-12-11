# ADR 0016: Deterministic Git Write Loop, Multi-Scope Diff Review, and Optimistic-Locked File Editing

## Context

Today `soramux` exposes read-only Git status, unified diff (`GetGitDiff` with only a `staged` boolean), and `ReadFile` on `WorkspaceService` (`docs/SPEC.md` §5), while the Web UI delegates staging, committing, pushing, and pull-request creation to an LLM prompt (`buildCommitPrompt`). That prompt-mediated flow burns model tokens on deterministic Git operations, cannot guarantee hunk-level staging accuracy, lacks optimistic concurrency on inline operator edits, and prevents multi-scope code review (`UNSTAGED`, `STAGED`, `ALL_UNCOMMITTED`, `BRANCH_BASE`, `COMMIT_RANGE`) with inline line-range review comments and persistent viewed-file tracking.

## Decision

We will extend `WorkspaceService` with operator-only deterministic Git write RPCs (`StageGitChanges`, `UnstageGitChanges`, `DiscardGitChanges`, `GitCommit`, `GitPush`, `CreatePullRequest`), multi-scope `GetGitDiff` (`GitDiffScope`), SHA-256 optimistic-locked `WriteFile`, and content-hash-keyed `SetFileViewed`/`ListViewedFiles` persisted in SQLite (`0011_diff_review_viewed_files.sql`), as specified in [`docs/architecture/source-control-diff-review-and-editor.md`](../architecture/source-control-diff-review-and-editor.md). All write paths execute inside the session's confined working tree without invoking `/bin/sh -c`, reject scoped agent tokens (`Caller::Agent`), serialize per-worktree mutations, and emit `WorkspaceInvalidated` events so connected Web and native clients refresh deterministically.

## Alternatives considered

- **Keep prompt-delegated Git actions (`buildCommitPrompt`)**: Rejected because LLM turns are non-deterministic, slow, and token-expensive for routine staging, hunk unstaging, pushing, and PR creation, and fail completely on terminal-only or rate-limited sessions.
- **Embed `libgit2` / `git2` directly for hunk patching and pushing**: Rejected for write operations because user SSH agents, credential helpers, commit signing (`gpg`/`ssh`), and worktree hooks rely on the host/container `git` and `gh`/`glab` CLI environment already mandated by ADR 0004 and ADR 0008.
- **Unconditional `WriteFile` without `expected_sha256`**: Rejected because concurrent agent file edits during an active ACP turn would silently clobber or be clobbered by operator edits in the inline editor.

## Consequences

- Operators gain a zero-token, hunk-capable Git & PR write loop, split/unified diff viewer with inline line-range review annotations, content-hash viewed-file tracking, and optimistic-locked inline editing.
- `buf breaking --against '.git#branch=main'` continues to pass because all new RPCs, messages, and `GetGitDiffRequest` / `ReadFileResponse` fields are strictly additive.
- Scoped agent tokens remain denied at the RPC boundary for `WriteFile` and Git write RPCs, preserving runtime sandbox boundaries.

## Status

`Proposed`

## Date

`2026-12-10`
