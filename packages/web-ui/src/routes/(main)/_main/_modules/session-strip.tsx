// SPDX-License-Identifier: AGPL-3.0-or-later

import { PanelRight, SquarePen } from "lucide-react";
import type { Session } from "@soramux/proto-ts";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import {
  sessionStatusPresentation,
  type SessionStatusPill,
} from "../../../../features/sessions/session-status";
import { Tooltip, TooltipContent, TooltipTrigger } from "../../../../components/ui/tooltip";
import { m } from "../../../../paraglide/messages.js";

const PILL_STYLES: Record<SessionStatusPill, string> = {
  running: "border-success/40 bg-success/10 text-success",
  attention: "border-warning/40 bg-warning/10 text-warning",
  stopped: "border-border bg-muted text-muted-foreground",
  error: "border-destructive/40 bg-destructive/10 text-destructive",
};

const DOT_STYLES: Record<SessionStatusPill, string> = {
  running: "bg-success",
  attention: "bg-warning",
  stopped: "bg-status-idle",
  error: "bg-destructive",
};

export function SessionStrip({
  session,
  projectName,
  sidebarCollapsed,
  inspectorOpen,
  onToggleSidebar,
  onToggleInspector,
  onNewSession,
}: {
  readonly session: Session;
  readonly projectName?: string;
  readonly sidebarCollapsed: boolean;
  readonly inspectorOpen: boolean;
  readonly onToggleSidebar: () => void;
  readonly onToggleInspector: () => void;
  readonly onNewSession: (projectId?: string) => void;
}) {
  const status = sessionStatusPresentation(session.status);
  return (
    <header className="flex h-14 shrink-0 items-center gap-2 px-3">
      {sidebarCollapsed ? (
        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={m.session_open_projects_sidebar()}
              onClick={onToggleSidebar}
              className="text-muted-foreground hover:bg-muted hover:text-foreground"
            >
              <SidebarToggleIcon />
            </Button>
          </TooltipTrigger>
          <TooltipContent>
            {m.session_projects_tooltip()}{" "}
            <span className="ml-1 font-mono text-[10px] opacity-70">⌘B</span>
          </TooltipContent>
        </Tooltip>
      ) : null}
      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={m.session_new()}
            onClick={() => onNewSession()}
            className="text-muted-foreground hover:text-foreground"
          >
            <SquarePen className="size-4" />
          </Button>
        </TooltipTrigger>
        <TooltipContent>
          {m.session_new()} <span className="ml-1 font-mono text-[10px] opacity-70">⌘N</span>
        </TooltipContent>
      </Tooltip>
      <div className="flex min-w-0 flex-1 items-center justify-center gap-2 text-[13px]">
        {projectName !== undefined ? (
          <>
            <span className="max-w-48 truncate text-muted-foreground">{projectName}</span>
            <span className="text-muted-foreground/40">/</span>
          </>
        ) : null}
        <span className="min-w-0 truncate font-medium text-foreground">
          {session.title || session.sessionId}
        </span>
        <span
          className={cn(
            "inline-flex h-[22px] shrink-0 items-center gap-1.5 rounded-full border px-2 text-xs font-normal",
            PILL_STYLES[status.pill],
          )}
        >
          <span
            className={cn(
              "size-1.5 rounded-full",
              DOT_STYLES[status.pill],
              status.pulse && "pulse-dot",
            )}
            aria-hidden="true"
          />
          {status.label}
        </span>
      </div>
      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={m.session_toggle_inspector()}
            aria-pressed={inspectorOpen}
            onClick={onToggleInspector}
            className={cn(
              "text-muted-foreground hover:bg-muted hover:text-foreground",
              inspectorOpen && "text-foreground",
            )}
          >
            <PanelRight className="size-4" />
          </Button>
        </TooltipTrigger>
        <TooltipContent>
          {m.session_inspector_tooltip()}{" "}
          <span className="ml-1 font-mono text-[10px] opacity-70">⌘I</span>
        </TooltipContent>
      </Tooltip>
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
