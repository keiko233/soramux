# soramux CLI and MCP reference

All commands read `SORAMUX_SOCKET`, `SORAMUX_SESSION_TOKEN`,
`SORAMUX_SESSION_ID`, and `SORAMUX_CLUSTER_ID` from the environment. Never print
the token. Use the global `--json` flag for agent parsing.

## Coordination

```sh
soramux orchestrator capabilities [--search TEXT] [--json]
soramux delegate --prompt TEXT [--provider-id ID] [--profile ID] \
  [--model ID] [--effort ID] [--role ROLE] [--isolation shared|worktree] \
  [--worktree] [--runtime RUNTIME] [--project ID] [--target-cluster ID] \
  [--mode async|wait] [--timeout-ms N] \
  [--runtime-mode MODE] [--title TEXT] [--client-request-id KEY] [--json]
soramux delegate --input-json JSON|-
soramux task status TASK_ID [--json]
soramux task cancel TASK_ID [--reason TEXT] [--cleanup-worktree] [--json]
soramux task list [--include-finished] [--json]
soramux msg send --to-session ID --body TEXT [--to-cluster ID] [--json]
soramux msg list [--limit N] [--json]
soramux orchestrator session launch PROMPT [--project ID] [--provider-id ID] \
  [--profile ID] [--model ID] [--effort ID] [--runtime-mode MODE] \
  [--interaction-mode inherit|default|plan] \
  [--workspace current|worktree] [--base-branch BRANCH] [--title TEXT] \
  [--client-request-id KEY] [--json]
soramux orchestrator session list [--project ID] [--include-stopped] \
  [--include-subagents] [--json]
soramux orchestrator session read SESSION_ID [--max-transcript-chars N] [--json]
soramux orchestrator session send SESSION_ID TEXT [--json]
soramux orchestrator session cancel SESSION_ID [--stop] [--json]
soramux orchestrator session runtime-mode SESSION_ID MODE [--json]
```

## Block tasks

```sh
soramux ask --question QUESTION [--option OPTION ...] [--blocking] \
  [--timeout-secs N] [--input-json JSON|-] [--json]
soramux task report --state progress|done|blocked|failed \
  --summary TEXT [--artifact PATH ...] [--input-json JSON|-] [--json]
soramux msg send --to-session ID --body TEXT [--input-json JSON|-] [--json]
```

Explicit CLI flags win over `--input-json` fields on `delegate`, `ask`,
`task report`, `msg send`, and `session launch`, using MCP field names.

`--blocking` waits for the answer. `--timeout-secs` bounds it; on deadline the
command prints `still_pending` and exits `0` — end your turn and wait for the
wakeup.
Without blocking, the command returns an ask id immediately; the human answers
in the Ask Inbox. Async delegation wakes the parent when a child blocks; a
subagent reports with `soramux task report`.

## Worktrees

```sh
soramux worktree list --project ID [--json]
soramux worktree analyze --project ID [--json]
soramux worktree prune --project ID [--dry-run|--apply] [--include-dirty] [--json]
soramux worktree lock SLUG --project ID [--reason TEXT] [--json]
soramux worktree unlock SLUG --project ID [--json]
```

Worktrees live under `<repo_root>/.worktree/<slug>/`. Never create one
elsewhere. Prune is a dry run unless `--apply` is passed.

## MCP tools

`soramux mcp` exposes a subset of the CLI surface over stdio. The complete
catalog is:

- `soramux_orchestrator_capabilities`
- `soramux_delegate_task`
- `soramux_task_status`
- `soramux_task_cancel`
- `soramux_list_subagents`
- `soramux_ask_human`
- `soramux_report_task_status`
- `soramux_send_message`
- `soramux_list_messages`
- `soramux_session_launch`
- `soramux_session_list`
- `soramux_session_read`
- `soramux_session_send`
- `soramux_session_cancel`
- `soramux_worktree_list`
- `soramux_worktree_analyze`
- `soramux_worktree_prune`
- `soramux_worktree_lock`
- `soramux_worktree_unlock`

Deferred MCP surfaces add `soramux_tool_search` and `soramux_tool_call`:
call search first, then call a discovered secondary tool by its exact name with
its arguments object.

## Exit codes

`0` success (including a `still_pending` wait), `1` generic/RPC error,
`2` invalid argument or usage, `3` unauthenticated, `4` permission denied,
`5` not found, `6` resource exhausted, `7` failed precondition,
`8` out of range, `9` unreachable/unavailable.
