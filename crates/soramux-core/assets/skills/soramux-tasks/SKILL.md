---
name: soramux-tasks
description: Use soramux block tasks, progress reporting, and mailbox messages while executing a delegated task.
---

# soramux tasks

## Report progress early

Report progress with `soramux task report --state progress --summary TEXT`
(MCP: `soramux_report_task_status`). When you finish, report `done` with what
changed, what you verified, and anything the parent must check. Use `failed`
when the task cannot be completed; use `blocked` only when human input is
required.

Attach paths a reviewer needs with `--artifact PATH` (repeatable). The parent
receives the summary and artifacts through its task status or wakeup turn.

## Asking the human

Use `soramux ask --question QUESTION [--option OPTION ...] --blocking`
(MCP: `soramux_ask_human` with `blocking: true`) when a decision is
irreversible, materially changes scope, or you are missing information that
cannot be inferred.

- With `--blocking`, the command waits for the answer and prints the
  `resolution`. This is the normal blocking path.
- Pass `--timeout-secs N` to bound the wait. If the human has not answered by
  then, it prints `still_pending` and exits `0`; end your turn and wait for the
  reactive wakeup.
- Without blocking, it returns an ask id immediately. The human answers in the
  Ask Inbox; do not poll in a tight loop.
- A subagent that needs an answer should ask blocking, or report `blocked` and
  leave the question to the parent. Do not re-ask the same question.

## Mailbox

Use `soramux msg send --to-session ID --body TEXT` (MCP:
`soramux_send_message`) for information the parent or a sibling needs before
you finish. Read your own inbox with `soramux msg list` (MCP:
`soramux_list_messages`). Do not spam progress through the mailbox; task
reports are the progress channel.

## Subagent duties

If you are a subagent, your terminal report notifies the parent. Do not
delegate or launch sessions unless your task explicitly asks you to. Stay
within your assigned worktree, and include the exact verification commands
you ran.

## Exit codes

Check the exit code before parsing output: `0` success, `2` invalid usage,
`3` unauthenticated, `4` permission denied, `5` not found, `7` failed
precondition, `9` unavailable. A non-zero result is a failure to report, not a
reason to retry blindly.

## Reporting format

A useful task report is short but complete:

1. **Outcome**: one sentence describing what now works or what failed.
2. **Changes**: files or commits changed, with paths and SHAs.
3. **Verification**: the exact commands run and their pass/fail result.
4. **Risks**: anything unverified, flaky, or outside the task scope.
5. **Artifacts**: logs, diffs, or screenshots the reviewer should open.

Send the report with `soramux task report` so the parent receives it in its
task status or wakeup turn. Do not bury the outcome in a long narrative.

## When to ask versus decide

Ask the human when:

- a destructive action is not explicitly authorized;
- two requirements conflict and neither is clearly primary;
- credentials, paid resources, or external systems are required;
- the task changes public API or data compatibility in a way the task did not
  specify.

Decide without asking when:

- the choice is reversible and within the requested scope;
- repository conventions already answer the question;
- waiting would block work that can proceed independently.

Record the decision and its rationale in the task summary so the parent can
audit it later.

## Dependency and environment failures

If a verification command fails because the environment is missing a tool, say
which tool is missing and what you did instead. Do not silently skip the
verification. If a test is flaky, run it again once, then report both outcomes
and the likely cause.

If the task requires network access that is unavailable, report the exact
endpoint or package fetch that failed. Do not fabricate downloaded artifacts.
