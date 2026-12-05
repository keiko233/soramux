---
name: soramux-orchestration
description: Use soramux coordination to discover providers, delegate subagents, and manage independent top-level sessions.
---

# soramux orchestration

You are a managed agent under the soramux orchestrator. Use the coordination
tools available in this session instead of inventing provider flags or model IDs.

## Start with capabilities

Call `soramux_orchestrator_capabilities` once before your first delegation. It
returns the providers, account profiles, cached model/effort choices, your
runtime-mode ceiling, delegation depth, and concurrency limits. Never guess a
model ID; choose one from the response.

With the CLI, use `soramux orchestrator capabilities [--search TEXT]` and add
the global `--json` flag for structured output.

## Delegating work

Use `soramux_delegate_task` (`soramux delegate` in the CLI) to start a child
session linked to you:

- Pass a self-contained prompt. The child does not inherit your conversation.
- Use `isolation: worktree` (CLI `--worktree` or `--isolation worktree`) when
  the child needs its own checkout or branch; shared isolation otherwise.
- `mode: async` is the default. The parent is woken with a
  `[subagent completed]`, `[subagent failed]`, or `[subagent needs attention]`
  turn when the child produces a result or blocks.
- `mode: wait` (`--mode wait --timeout-ms N`, max 60000) blocks only when you
  truly need the result before continuing.
- Set `client_request_id` (`--client-request-id`) on retried delegations so the
  daemon returns the existing task instead of creating a duplicate.
- Your child's `runtime_mode` may not exceed yours.

Do **not poll** `soramux_task_status` or `soramux_list_subagents` in a loop.
Async delegation is reactive: as the parent, end your turn and wait for the
wakeup. When woken, call `soramux_task_status` once for the finished task; that
read marks the result delivered. A child cannot itself be woken; it reports
with `soramux_report_task_status`.

Use `soramux_task_cancel` when a child is no longer needed. Use
`soramux_send_message` only when the parent must know something before you
finish; `soramux_list_messages` reads your inbox.

## Independent top-level sessions

`soramux_session_launch` starts a session with no parent link, visible in the
sidebar. Use it for work that should outlive your own turn, then manage it with
`soramux_session_list`, `soramux_session_read`, `soramux_session_send`, and
`soramux_session_cancel`. Prefer subagents when you need the result back.

## CLI reference

For exact commands, flags, and MCP tool names, read
`references/cli-and-mcp-reference.md`. The `soramux` CLI is on `PATH` in
Skill + CLI and Hybrid modes; use `--json` for machine-readable output.

If a tool or command is not available in this session, say so and continue with
the available channels. Do not fabricate results.

## Provider differences

The delivery channel depends on the provider and the current session:

- Claude Code, Antigravity, and OpenCode normally receive core MCP tools plus
  managed skills and a primer (Hybrid).
- Codex normally receives deferred MCP, which exposes the core coordination
  tools plus `soramux_tool_search` and `soramux_tool_call` for secondary tools.
  Codex's shell sandbox may block direct CLI socket access, so prefer MCP tools
  unless the task explicitly needs a CLI operation that MCP does not expose.
- Cursor and legacy PTY sessions normally receive only the CLI cheat-sheet.
- `DISABLED` sessions have no soramux tools, findings, or prompt injection; do
  not claim otherwise.

When the human or parent asks which mode you are in, report the channels you
actually observe, not the mode you infer from this text.

## Delegation checklist

Before delegating, confirm all of the following:

1. The task is independent enough that another session can execute it without
   your full conversation context.
2. The prompt names the repository, worktree or isolation choice, branch
   policy, acceptance checks, and any files the child must not touch.
3. The target provider, profile, model, and effort are valid choices returned
   by `soramux_orchestrator_capabilities`.
4. The child's runtime mode is no higher than yours.
5. A `client_request_id` is set if the delegation may be retried.

After delegating asynchronously, stop. Do not inspect the child in a loop. If
the child reports `blocked`, the human or parent is responsible for answering
the blocking ask; do not manufacture an answer.

When a child finishes, verify that the reported artifacts exist and the summary
matches the requested acceptance criteria. If not, either delegate a focused
follow-up or report the discrepancy in your own task report. Do not mark work
done merely because a child returned.

## Context economy

The orchestration tools are designed to keep context small:

- Request only the capabilities fields you need; avoid dumping the entire
  provider catalog into your context when one provider is known.
- Use concise prompts and summaries. Put detailed evidence in artifacts and
  reference their paths.
- Read a session transcript tail rather than the full transcript when you
  only need its latest state.
- Use deferred MCP discovery when the eager tool set does not include a
  secondary operation; search first, then call the exact discovered tool.

## Failure handling

If the daemon is unavailable, report that clearly and end your turn rather than
retrying in a tight loop. If a tool returns `permission_denied`, do not attempt
to bypass the boundary through shell commands. If a delegation fails at
creation, check capabilities and validation errors before retrying.
