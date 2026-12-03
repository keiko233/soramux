// SPDX-License-Identifier: AGPL-3.0-or-later

import { cn } from "./cn";

type StatusTone = "running" | "idle" | "waiting" | "rate-limited" | "failed" | "completed";

const TONE_CLASS: Record<StatusTone, string> = {
  running: "bg-success pulse-dot",
  idle: "bg-status-idle",
  waiting: "bg-warning",
  "rate-limited": "bg-warning",
  failed: "bg-destructive",
  completed: "bg-status-completed",
};

export interface StatusDotProps {
  readonly tone: StatusTone;
  readonly label: string;
  readonly className?: string;
}

export function StatusDot({ tone, label, className }: StatusDotProps) {
  return (
    <span
      role="status"
      aria-label={label}
      title={label}
      data-tone={tone}
      className={cn("inline-block size-1.5 shrink-0", TONE_CLASS[tone], className)}
    />
  );
}
