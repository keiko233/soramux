// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider, type Session } from "@soramux/proto-ts";
import ChevronDown from "~icons/solar/alt-arrow-down-linear";
import CodeSquare from "~icons/solar/code-square-linear";
import Folder from "~icons/solar/folder-2-linear";
import GitBranch from "~icons/solar/git-branch-linear";
import GitPullRequest from "~icons/solar/git-pull-request-linear";
import PanelRight from "~icons/solar/panel-right-linear";
import PieChart from "~icons/solar/pie-chart-2-linear";
import { useGitStatus } from "../../../../api/workspace";
import { AgentLogo } from "../../../../components/agent-logo";
import { Badge } from "../../../../components/ui/badge";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import { Kbd } from "../../../../components/ui/kbd";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "../../../../components/ui/dropdown-menu";
import { Tooltip, TooltipContent, TooltipTrigger } from "../../../../components/ui/tooltip";
import {
  sessionStatusPresentation,
  type SessionStatusPill,
} from "../../../../features/sessions/session-status";
import { describeSessionModel } from "../../../../features/transcript/session-model";
import type { DockPanelKind } from "../../../../features/dock/dock-types";
import { m } from "../../../../paraglide/messages.js";
import { SidebarCollapsedControls } from "./sidebar-collapsed-controls";

const PILL_TEXT: Record<SessionStatusPill, string> = {
  running: "text-success",
  attention: "text-warning",
  stopped: "text-tx2",
  error: "text-err",
};

const PILL_DOT: Record<SessionStatusPill, string> = {
  running: "bg-success",
  attention: "bg-warning",
  stopped: "bg-status-idle",
  error: "bg-err",
};

function providerLabel(provider: AgentProvider): string {
  switch (provider) {
    case AgentProvider.CLAUDE_CODE:
      return "Claude Code";
    case AgentProvider.CODEX:
      return "Codex";
    case AgentProvider.ANTIGRAVITY:
      return "Antigravity";
    case AgentProvider.OPENCODE:
      return "OpenCode";
    case AgentProvider.CURSOR:
      return "Cursor";
    case AgentProvider.CUSTOM:
      return m.transcript_custom_agent();
    default:
      return m.transcript_acp_agent();
  }
}

export function SessionStrip({
  session,
  projectName,
  sidebarCollapsed,
  inspectorOpen,
  onToggleSidebar,
  onToggleInspector,
  onOpenPanel,
  onNewSession,
}: {
  readonly session: Session;
  readonly projectName?: string;
  readonly sidebarCollapsed: boolean;
  readonly inspectorOpen: boolean;
  readonly onToggleSidebar: () => void;
  readonly onToggleInspector: () => void;
  readonly onOpenPanel?: (kind: DockPanelKind) => void;
  readonly onNewSession: (projectId?: string) => void;
}) {
  const status = sessionStatusPresentation(session.status);
  const gitStatus = useGitStatus(session.sessionId);
  const changeCount = gitStatus.data?.isGitRepo ? gitStatus.data.files.length : 0;
  const model = describeSessionModel(session);
  const modelLabel = [model.modelName, model.effortName].filter(
    (part): part is string => part !== undefined && part.length > 0,
  );
  const agent = providerLabel(session.provider);
  const agentModelTitle = modelLabel.length === 0 ? agent : `${agent} · ${modelLabel.join(" · ")}`;

  return (
    <header className="flex h-12 shrink-0 items-center gap-2 bg-side px-4">
      {sidebarCollapsed ? (
        <SidebarCollapsedControls onToggleSidebar={onToggleSidebar} onNewSession={onNewSession} />
      ) : null}

      <div className="flex min-w-0 flex-1 items-center gap-2">
        {projectName !== undefined ? (
          <>
            <span className="max-w-40 shrink-0 truncate text-[13px] text-tx3">{projectName}</span>
            <span className="shrink-0 text-[13px] text-tx3">/</span>
          </>
        ) : null}
        <span className="min-w-0 truncate text-[13px] font-medium text-tx">
          {session.title || session.sessionId}
        </span>
        <span
          className={cn(
            "inline-flex shrink-0 items-center gap-2 text-xs font-medium",
            PILL_TEXT[status.pill],
          )}
        >
          <span
            className={cn(
              "size-1.5",
              PILL_DOT[status.pill],
              status.pill === "running" && status.pulse && "pulse-dot",
            )}
            aria-hidden="true"
          />
          {status.label}
        </span>
      </div>

      <span
        className="hidden h-6 shrink-0 items-center gap-1 bg-s3 px-2 text-xs font-medium text-tx sm:inline-flex"
        title={agentModelTitle}
        aria-label={m.composer_choose_agent_model_effort()}
      >
        <AgentLogo providerId={session.providerId} provider={session.provider} className="size-4" />
        <span className="max-w-32 truncate">{agent}</span>
        {modelLabel.length > 0 ? (
          <>
            <span className="text-tx3">·</span>
            <span className="max-w-44 truncate text-tx2">{modelLabel.join(" · ")}</span>
          </>
        ) : null}
      </span>

      {session.gitBranch.length > 0 ? (
        <span
          className="hidden h-6 shrink-0 items-center gap-1 bg-s2 px-2 text-xs text-tx2 md:inline-flex"
          title={session.gitBranch}
        >
          <GitBranch className="size-3.5 shrink-0" aria-hidden="true" />
          <span className="max-w-50 truncate font-mono">{session.gitBranch}</span>
        </span>
      ) : null}

      {onOpenPanel !== undefined ? (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              variant="ghost"
              size="sm"
              aria-label={m.dock_panels()}
              title={m.dock_panels()}
              className="h-6 shrink-0 gap-1 px-1.5 text-tx2 hover:bg-s3 hover:text-tx"
            >
              <PanelRight className="size-4" aria-hidden="true" />
              <ChevronDown className="size-3" aria-hidden="true" />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="min-w-40">
            {DOCK_PANEL_MENU_ITEMS.map((item) => (
              <DropdownMenuItem key={item.kind} onSelect={() => onOpenPanel(item.kind)}>
                <item.icon className="size-3.5" />
                {item.label()}
              </DropdownMenuItem>
            ))}
          </DropdownMenuContent>
        </DropdownMenu>
      ) : null}

      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            variant="ghost"
            size="sm"
            aria-label={m.session_toggle_inspector()}
            aria-pressed={inspectorOpen}
            onClick={onToggleInspector}
            className={cn(
              "h-6 shrink-0 gap-1 px-1.5 text-tx2 hover:bg-s3 hover:text-tx",
              inspectorOpen && "bg-s4 text-tx",
            )}
          >
            <PanelRight className="size-4" aria-hidden="true" />
            {changeCount > 0 ? (
              <Badge variant="ac" aria-label={m.inspector_tab_changes()}>
                {changeCount}
              </Badge>
            ) : null}
          </Button>
        </TooltipTrigger>
        <TooltipContent>
          {m.session_inspector_tooltip()} <Kbd>⌘I</Kbd>
        </TooltipContent>
      </Tooltip>
    </header>
  );
}

const DOCK_PANEL_MENU_ITEMS: readonly {
  readonly kind: DockPanelKind;
  readonly label: () => string;
  readonly icon: typeof GitPullRequest;
}[] = [
  { kind: "changes", label: () => m.inspector_tab_changes(), icon: GitPullRequest },
  { kind: "context", label: () => m.inspector_tab_context(), icon: PieChart },
  { kind: "files", label: () => m.inspector_tab_files(), icon: Folder },
  { kind: "terminal", label: () => m.inspector_tab_terminal(), icon: CodeSquare },
];
