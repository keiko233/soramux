# ADR 0017: Turn Checkpoints, Persistent Prompt Queue, Cross-Provider Session Forking, and Ephemeral Secret Asks

## Context

Long-running coding sessions need four recovery and steering primitives missing in `v0.1.0`: (1) turn-level filesystem + transcript rewind without polluting user Git commit/stash history, (2) a server-persisted prompt queue supporting mid-turn steering and bounded `/goal` verification loops, (3) cross-provider session forking and read-only `/side` chats (`ForkSession`), and (4) zero-disk secret elicitation (`ASK_KIND_SECRET`) so runtime API keys or tokens requested mid-turn are never written to SQLite or `redb` transcripts.

## Decision

We will implement zero-pollution Git tree checkpoints using a temporary index (`GIT_INDEX_FILE`) and `git write-tree` pinned under `refs/soramux/checkpoints/<session_id>/<turn>-<phase>`, persist checkpoint metadata and per-session FIFO prompt queues in SQLite (`0012_turn_checkpoints_and_prompt_queue.sql`), expose `ListCheckpoints`, `RewindSession`, `EnqueuePrompt`, `UpdateQueuedPrompt`, `DeleteQueuedPrompt`, `GetPromptQueue`, `SetSessionGoal`, `ForkSession`, and `GenerateSessionText` on `SessionService`, and add `ASK_KIND_SECRET` to `AskKind` in `coordination.proto` with mandatory `[REDACTED]` scrubbing in SQLite and `redb`, as specified in [`docs/architecture/turn-checkpoints-prompt-queue-and-session-branching.md`](../architecture/turn-checkpoints-prompt-queue-and-session-branching.md).

## Alternatives considered

- **Use `git stash` or commits on the active branch for turn checkpoints**: Rejected because modifying `HEAD` or the user's stash stack corrupts active rebases, confuses agents inspecting `git log`, and leaks temporary snapshots into `git push`.
- **Client-only prompt queue in browser `localStorage`**: Rejected because closing a browser tab or switching between desktop and mobile clients loses queued prompts and cannot dispatch automatically on `PromptTurnEnded`.
- **Store `ASK_KIND_SECRET` answers in `asks.resolution_json`**: Rejected because `soramux.db` and `events.redb` are plaintext operational stores (`docs/SPEC.md` §6) and must never persist raw credentials.

## Consequences

- Every ACP prompt turn in a Git workspace captures fast pre/post tree OIDs (`O(changed files)`) and creates a `pre_rewind` safety snapshot before destructive file restores.
- Server-side `PromptQueue` and `/goal` loops survive browser reloads and broadcast `DaemonEvent.prompt_queue_updated` (`26`) and `checkpoint_created` (`25`).
- `ForkSession` enables switching providers mid-investigation via structured portable handoff bundles while preserving the parent worktree.

## Status

`Proposed`

## Date

`2026-12-10`
