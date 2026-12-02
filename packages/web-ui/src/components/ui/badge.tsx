// SPDX-License-Identifier: AGPL-3.0-or-later

import type { HTMLAttributes } from "react";
import { cn } from "./cn";

type BadgeTone = "neutral" | "accent" | "running" | "warning" | "danger" | "info";

export interface BadgeProps extends HTMLAttributes<HTMLSpanElement> {
  readonly tone?: BadgeTone;
}

const TONE_CLASS: Record<BadgeTone, string> = {
  neutral: "border border-border text-text-muted",
  accent: "bg-accent/15 text-accent",
  running: "bg-status-running/15 text-status-running",
  warning: "bg-status-waiting-ask/15 text-status-waiting-ask",
  danger: "bg-status-failed/15 text-status-failed",
  info: "bg-status-completed/15 text-status-completed",
};

export function Badge({ tone = "neutral", className, ...props }: BadgeProps) {
  return (
    <span
      className={cn(
        "inline-flex items-center rounded-sm px-1.5 py-0.5 text-[10px] font-medium uppercase tracking-wide",
        TONE_CLASS[tone],
        className,
      )}
      {...props}
    />
  );
}
