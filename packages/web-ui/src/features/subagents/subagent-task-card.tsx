// SPDX-License-Identifier: AGPL-3.0-or-later

import { Link } from "@tanstack/react-router";
import Square from "~icons/solar/stop-linear";
import type { DelegatedTask } from "@soramux/proto-ts";
import { useCancelTask, useTaskStatus } from "../../api/coordination";
import { describeConnectError } from "../../api/errors";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { m } from "../../paraglide/messages.js";
import { subagentStateDisplay, type SubagentTone } from "./task-state";

const TONE_CLASS: Record<SubagentTone, { readonly dot: string; readonly text: string }> = {
  running: { dot: "bg-ok pulse-dot", text: "text-ok" },
  waiting: { dot: "bg-warn", text: "text-warn" },
  success: { dot: "bg-ok", text: "text-ok" },
  failed: { dot: "bg-err", text: "text-err" },
  muted: { dot: "bg-status-idle", text: "text-tx3" },
};

function TaskMeta({ task }: { readonly task: DelegatedTask }) {
  return (
    <p className="truncate font-mono text-[10px] leading-4 text-tx3">
      {m.subagent_meta({
        provider: task.providerId || "—",
        model: task.modelId || "—",
        effort: task.reasoningEffort || "—",
      })}
    </p>
  );
}

export function SubagentTaskCard({ task }: { readonly task: DelegatedTask }) {
  const cancelTask = useCancelTask();
  const initialDisplay = subagentStateDisplay(task.workState);
  const status = useTaskStatus(task.parentSessionId, task.taskId, !initialDisplay.terminal);
  const currentTask =
    status.data !== undefined && status.data.updatedUnixMs >= task.updatedUnixMs
      ? status.data
      : task;
  const display = subagentStateDisplay(currentTask.workState);
  const title = currentTask.title.trim().length > 0 ? currentTask.title : m.subagent_untitled();
  const canOpen = currentTask.childSessionId.length > 0;
  const tone = TONE_CLASS[display.tone];
  return (
    <section aria-label={title} className="flex flex-col gap-2 bg-s1 px-4 py-3">
      <div className="flex items-start gap-2">
        <div className="min-w-0 flex-1">
          <p className="truncate text-[13px] font-medium text-foreground">{title}</p>
          <p className="truncate text-[11px] leading-4 text-tx2">
            {task.role.length > 0 ? task.role : m.subagent_section_title()}
          </p>
          <TaskMeta task={currentTask} />
        </div>
        <span
          className={cn(
            "inline-flex shrink-0 items-center gap-1.5 text-[12px] leading-4 font-medium",
            tone.text,
          )}
        >
          <span className={cn("size-1.5", tone.dot)} aria-hidden="true" />
          {display.label}
        </span>
        {display.terminal ? null : (
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={m.subagent_cancel()}
            title={m.subagent_cancel()}
            disabled={cancelTask.isPending}
            onClick={() => {
              void cancelTask
                .mutateAsync({
                  sessionId: currentTask.parentSessionId,
                  taskId: currentTask.taskId,
                  reason: m.subagent_cancel_reason(),
                  cleanupWorktree: false,
                })
                .catch(() => undefined);
            }}
            className="-my-1 text-tx3 hover:text-err"
          >
            <Square className="size-3.5" />
          </Button>
        )}
      </div>

      {currentTask.summary.trim().length > 0 ? (
        <p className="line-clamp-3 text-[12px] leading-[18px] whitespace-pre-wrap text-tx2">
          {currentTask.summary}
        </p>
      ) : null}

      <div className="flex items-center gap-2">
        {canOpen ? (
          <Link
            to="/session/$sessionId"
            params={{ sessionId: currentTask.childSessionId }}
            className="text-[11px] font-medium text-foreground underline-offset-4 hover:underline"
          >
            {m.subagent_open_child()}
          </Link>
        ) : null}
        {cancelTask.error ? (
          <span className="truncate text-[10px] text-err">
            {describeConnectError(cancelTask.error)}
          </span>
        ) : null}
      </div>
    </section>
  );
}
