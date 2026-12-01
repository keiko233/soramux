// SPDX-License-Identifier: AGPL-3.0-or-later

import { cn } from "./cn";

export type StatusTone = "running" | "idle" | "waiting" | "rate-limited" | "failed" | "completed";

const TONE_CLASS: Record<StatusTone, string> = {
  running: "bg-status-running",
  idle: "bg-status-idle",
  waiting: "bg-status-waiting-ask",
  "rate-limited": "bg-status-rate-limited",
  failed: "bg-status-failed",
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
      className={cn("inline-block size-2 shrink-0 rounded-full", TONE_CLASS[tone], className)}
    />
  );
}
