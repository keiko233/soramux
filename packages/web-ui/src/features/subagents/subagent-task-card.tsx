// SPDX-License-Identifier: AGPL-3.0-or-later

import { Link } from "@tanstack/react-router";
import Square from "~icons/solar/stop-linear";
import type { DelegatedTask } from "@soramux/proto-ts";
import { useCancelTask, useTaskStatus } from "../../api/coordination";
import { describeConnectError } from "../../api/errors";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { m } from "../../paraglide/messages.js";
import { subagentStateDisplay, type SubagentTone } from "./task-state";

const TONE_CLASS: Record<SubagentTone, string> = {
  running: "border-success/40 bg-success/10 text-success",
  waiting: "border-warning/40 bg-warning/10 text-warning",
  success: "border-status-completed/40 bg-status-completed/10 text-status-completed",
  failed: "border-destructive/40 bg-destructive/10 text-destructive",
  muted: "border-border bg-muted text-muted-foreground",
};

function TaskMeta({ task }: { readonly task: DelegatedTask }) {
  return (
    <p className="truncate font-mono text-[10px] text-muted-foreground">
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
  return (
    <section
      aria-label={title}
      className="flex flex-col gap-2 rounded-xl border border-border bg-card px-3.5 py-3"
    >
      <div className="flex items-start gap-2">
        <div className="min-w-0 flex-1 space-y-0.5">
          <p className="truncate text-[13px] font-medium text-foreground">{title}</p>
          <p className="truncate text-[11px] text-muted-foreground">
            {task.role.length > 0 ? task.role : m.subagent_section_title()}
          </p>
          <TaskMeta task={currentTask} />
        </div>
        <Badge
          variant="outline"
          className={cn("h-5 shrink-0 px-1.5 text-[10px] font-normal", TONE_CLASS[display.tone])}
        >
          {display.label}
        </Badge>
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
            className="text-muted-foreground hover:text-destructive"
          >
            <Square className="size-3.5" />
          </Button>
        )}
      </div>

      {currentTask.summary.trim().length > 0 ? (
        <p className="line-clamp-3 text-[11px] leading-relaxed whitespace-pre-wrap text-muted-foreground">
          {currentTask.summary}
        </p>
      ) : null}

      <div className="flex items-center gap-2">
        {canOpen ? (
          <Link
            to="/session/$sessionId"
            params={{ sessionId: currentTask.childSessionId }}
            className="text-[11px] font-medium text-status-completed underline-offset-3 hover:underline"
          >
            {m.subagent_open_child()}
          </Link>
        ) : null}
        {cancelTask.error ? (
          <span className="truncate text-[10px] text-destructive">
            {describeConnectError(cancelTask.error)}
          </span>
        ) : null}
      </div>
    </section>
  );
}
