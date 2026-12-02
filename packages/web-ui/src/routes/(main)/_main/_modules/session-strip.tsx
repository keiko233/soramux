// SPDX-License-Identifier: AGPL-3.0-or-later

import { PanelRight, SquarePen } from "lucide-react";
import type { Session } from "@soramux/proto-ts";
import { Button } from "../../../../components/ui/button";
import { Badge } from "../../../../components/ui/badge";
import { cn } from "../../../../components/ui/cn";
import { STATUS_LABEL, statusTone } from "../../../../features/sessions/labels";
import { StatusDot } from "../../../../components/ui/status-dot";

const STATUS_TONE_STYLES = {
  running: { badge: "border-success/40 bg-success/10 text-success" },
  waiting: { badge: "border-warning/40 bg-warning/10 text-warning" },
  "rate-limited": { badge: "border-warning/40 bg-warning/10 text-warning" },
  failed: { badge: "border-destructive/40 bg-destructive/10 text-destructive" },
  completed: {
    badge: "border-status-completed/40 bg-status-completed/10 text-status-completed",
  },
  idle: { badge: "border-border bg-muted text-muted-foreground" },
} as const;

export function SessionStrip({
  session,
  projectName,
  onToggleSidebar,
  onNewSession,
}: {
  readonly session: Session;
  readonly projectName?: string;
  readonly onToggleSidebar: () => void;
  readonly onNewSession: () => void;
}) {
  const tone = STATUS_TONE_STYLES[statusTone(session.status)];
  return (
    <header className="flex h-14 shrink-0 items-center gap-2 px-3">
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="Projects (⌘B)"
        onClick={onToggleSidebar}
        className="text-muted-foreground hover:text-foreground"
      >
        <SidebarToggleIcon />
      </Button>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="New session (⌘N)"
        onClick={onNewSession}
        className="text-muted-foreground hover:text-foreground"
      >
        <SquarePen className="size-4" />
      </Button>
      <div className="flex min-w-0 flex-1 items-center justify-center gap-2 text-[13px]">
        {projectName !== undefined ? (
          <>
            <span className="truncate text-muted-foreground">{projectName}</span>
            <span className="text-muted-foreground/40">/</span>
          </>
        ) : null}
        <span className="min-w-0 truncate font-medium text-foreground">
          {session.title || session.sessionId}
        </span>
        <Badge
          variant="outline"
          className={cn("h-[22px] gap-1.5 rounded-full px-2 text-xs font-normal", tone.badge)}
        >
          <StatusDot
            tone={statusTone(session.status)}
            label={STATUS_LABEL[session.status]}
            className="size-1.5"
          />
          {STATUS_LABEL[session.status]}
        </Badge>
      </div>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="Inspector (⌘I)"
        title="Inspector arrives in wave 2"
        disabled
        className="text-muted-foreground"
      >
        <PanelRight className="size-4" />
      </Button>
    </header>
  );
}

function SidebarToggleIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <rect width="18" height="18" x="3" y="3" rx="2" />
      <path d="M9 3v18" />
    </svg>
  );
}
