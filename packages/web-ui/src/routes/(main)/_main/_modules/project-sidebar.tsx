// SPDX-License-Identifier: AGPL-3.0-or-later

import { Link } from "@tanstack/react-router";
import { useMemo, useState } from "react";
import type { ReactNode } from "react";
import ChevronRight from "~icons/solar/alt-arrow-right-linear";
import Folder from "~icons/solar/folder-2-linear";
import FolderPlus from "~icons/solar/add-folder-linear";
import PanelLeft from "~icons/solar/panel-left-linear";
import Plus from "~icons/solar/add-linear";
import Search from "~icons/solar/magnifer-linear";
import SquarePen from "~icons/solar/pen-new-square-linear";
import { usePendingAsks } from "../../../../api/asks";
import { describeConnectError } from "../../../../api/errors";
import { useSessions } from "../../../../api/sessions";
import { useProjects } from "../../../../api/workspace";
import { Badge } from "../../../../components/ui/badge";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import { Input } from "../../../../components/ui/input";
import { Kbd } from "../../../../components/ui/kbd";
import { Label } from "../../../../components/ui/label";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "../../../../components/ui/dropdown-menu";
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarHeader,
} from "../../../../components/ui/sidebar";
import { ScrollArea } from "../../../../components/ui/scroll-area";
import { Tooltip, TooltipContent, TooltipTrigger } from "../../../../components/ui/tooltip";
import { m } from "../../../../paraglide/messages.js";
import { buildSessionTree, type SessionTreeEntry, type SessionVisualStatus } from "./session-tree";
import { SidebarUtilityBar } from "./sidebar-utility-bar";

const STATUS_DOT: Record<SessionVisualStatus, string> = {
  running: "bg-success",
  attention: "bg-warning",
  stopped: "bg-status-idle",
};

function sessionTreeMatches(entry: SessionTreeEntry, query: string): boolean {
  return (
    entry.session.title.toLowerCase().includes(query) ||
    entry.children.some((child) => sessionTreeMatches(child, query))
  );
}

function SplitButton({
  label,
  icon,
  onClick,
  disabled,
}: {
  readonly label: string;
  readonly icon: ReactNode;
  readonly onClick: () => void;
  readonly disabled?: boolean;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label={label}
          title={label}
          onClick={onClick}
          disabled={disabled}
          className="text-muted-foreground hover:text-foreground"
        >
          {icon}
        </Button>
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  );
}

function SessionRow({
  entry,
  depth,
  selectedSessionId,
  collapsedSessions,
  onToggleSession,
}: {
  readonly entry: SessionTreeEntry;
  readonly depth: number;
  readonly selectedSessionId?: string;
  readonly collapsedSessions: ReadonlySet<string>;
  readonly onToggleSession: (sessionId: string) => void;
}) {
  const active = entry.session.sessionId === selectedSessionId;
  const hasChildren = entry.children.length > 0;
  const collapsed = collapsedSessions.has(entry.session.sessionId);
  const paddingLeft = 36 + depth * 14;
  return (
    <>
      <div className="flex items-center">
        {hasChildren ? (
          <button
            type="button"
            aria-label={m.subagent_toggle_children({
              count: entry.descendantCount,
            })}
            aria-expanded={!collapsed}
            onClick={() => onToggleSession(entry.session.sessionId)}
            className="flex size-5 shrink-0 items-center justify-center rounded text-muted-foreground/70 hover:bg-sidebar-accent hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none"
            style={{ marginLeft: paddingLeft - 20 }}
          >
            <ChevronRight
              className={cn("size-3 transition-transform", !collapsed && "rotate-90")}
            />
          </button>
        ) : (
          <span className="size-5 shrink-0" style={{ marginLeft: paddingLeft - 20 }} />
        )}
        <Link
          to="/session/$sessionId"
          params={{ sessionId: entry.session.sessionId }}
          className={cn(
            "flex h-7 min-w-0 flex-1 items-center gap-2 rounded-md pr-2 text-[13px] text-foreground/75 transition-colors hover:bg-sidebar-accent hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
            active && "bg-sidebar-accent text-foreground",
          )}
          style={{ paddingLeft }}
          title={entry.session.title || entry.session.sessionId}
        >
          <span
            className={cn(
              "size-1.5 shrink-0 rounded-full",
              STATUS_DOT[entry.status],
              entry.status === "running" && "pulse-dot",
            )}
            aria-hidden="true"
          />
          <span className="min-w-0 flex-1 truncate">
            {entry.session.title || m.session_untitled()}
          </span>
          {entry.runningChildCount > 0 ? (
            <Badge
              variant="success"
              aria-label={m.subagent_running_children({
                count: entry.runningChildCount,
              })}
              className="h-4 px-1.5 text-[10px]"
            >
              {entry.runningChildCount}
            </Badge>
          ) : null}
          {entry.status === "attention" ? (
            <span className="text-[10px] text-warning">{m.session_needs_input()}</span>
          ) : null}
        </Link>
      </div>
      {hasChildren && !collapsed
        ? entry.children.map((child) => (
            <SessionRow
              key={child.session.sessionId}
              entry={child}
              depth={depth + 1}
              {...(selectedSessionId === undefined ? {} : { selectedSessionId })}
              collapsedSessions={collapsedSessions}
              onToggleSession={onToggleSession}
            />
          ))
        : null}
    </>
  );
}

export function ProjectSidebar({
  collapsed,
  onToggle,
  onNewSession,
  onAddProject,
  onOpenQuota,
  selectedSessionId,
}: {
  readonly collapsed: boolean;
  readonly onToggle: () => void;
  readonly onNewSession: (projectId?: string) => void;
  readonly onAddProject: () => void;
  readonly onOpenQuota: () => void;
  readonly selectedSessionId?: string;
}) {
  const projects = useProjects();
  const sessions = useSessions(true);
  const asks = usePendingAsks();
  const [filter, setFilter] = useState("");
  const [collapsedProjects, setCollapsedProjects] = useState<ReadonlySet<string>>(new Set());
  const [collapsedSessions, setCollapsedSessions] = useState<ReadonlySet<string>>(new Set());

  const pendingAskSessionIds = useMemo(
    () => new Set((asks.data?.asks ?? []).map((ask) => ask.sessionId)),
    [asks.data?.asks],
  );

  const groups = useMemo(
    () =>
      buildSessionTree({
        projects: projects.data?.projects ?? [],
        sessions: sessions.data?.sessions ?? [],
        pendingAskSessionIds,
      }),
    [pendingAskSessionIds, projects.data?.projects, sessions.data?.sessions],
  );

  const filteredGroups = useMemo(() => {
    const query = filter.trim().toLowerCase();
    if (query.length === 0) {
      return groups;
    }
    return groups
      .map((group) => ({
        ...group,
        nameMatch: group.name.toLowerCase().includes(query),
        sessions: group.sessions.filter((entry) => sessionTreeMatches(entry, query)),
      }))
      .filter((group) => group.nameMatch || group.sessions.length > 0);
  }, [filter, groups]);

  const toggleProject = (projectId: string) => {
    setCollapsedProjects((current) => {
      const next = new Set(current);
      if (next.has(projectId)) {
        next.delete(projectId);
      } else {
        next.add(projectId);
      }
      return next;
    });
  };

  const toggleSession = (sessionId: string) => {
    setCollapsedSessions((current) => {
      const next = new Set(current);
      if (next.has(sessionId)) {
        next.delete(sessionId);
      } else {
        next.add(sessionId);
      }
      return next;
    });
  };

  if (collapsed) {
    return (
      <>
        {selectedSessionId === undefined ? (
          <div className="absolute top-3 left-3 z-20">
            <Tooltip>
              <TooltipTrigger asChild>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  aria-label={m.session_open_projects_sidebar()}
                  onClick={onToggle}
                  className="text-muted-foreground hover:bg-muted hover:text-foreground"
                >
                  <PanelLeft className="size-4" aria-hidden="true" />
                </Button>
              </TooltipTrigger>
              <TooltipContent>
                {m.session_projects_tooltip()} <Kbd>⌘B</Kbd>
              </TooltipContent>
            </Tooltip>
          </div>
        ) : null}
        <div className="pointer-events-none absolute bottom-3 left-3 z-20 flex justify-start">
          <div className="pointer-events-auto rounded-lg border border-border bg-sidebar/90 p-1 shadow-lg backdrop-blur">
            <SidebarUtilityBar onOpenQuota={onOpenQuota} className="flex-col items-stretch" />
          </div>
        </div>
      </>
    );
  }

  return (
    <Sidebar className="h-full">
      <SidebarHeader className="justify-between px-3">
        <SplitButton
          label={m.sidebar_projects_shortcut()}
          icon={<PanelLeft className="size-4" aria-hidden="true" />}
          onClick={onToggle}
        />
        <div className="flex items-center gap-0.5">
          <SplitButton
            label={m.sidebar_search_sessions_shortcut()}
            icon={<Search className="size-4" />}
            onClick={() => setFilter((current) => (current.length > 0 ? "" : " "))}
            disabled={false}
          />
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={m.sidebar_new_session_shortcut()}
                title={m.sidebar_new_session_shortcut()}
                className="text-muted-foreground hover:text-foreground"
              >
                <SquarePen className="size-4" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-48">
              <DropdownMenuLabel>{m.sidebar_start()}</DropdownMenuLabel>
              <DropdownMenuItem onSelect={() => onNewSession()}>
                <SquarePen />
                {m.sidebar_new_session()}
                <Kbd className="ml-auto">⌘N</Kbd>
              </DropdownMenuItem>
              <DropdownMenuSeparator />
              <DropdownMenuItem onSelect={onAddProject}>
                <Plus />
                {m.sidebar_open_project()}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      </SidebarHeader>

      {filter.length > 0 ? (
        <div className="px-3 pb-2">
          <Label className="sr-only" htmlFor="session-filter">
            {m.sidebar_filter_sessions()}
          </Label>
          <Input
            autoFocus
            id="session-filter"
            value={filter.trim()}
            onChange={(event) => setFilter(event.target.value)}
            placeholder={m.sidebar_filter_sessions_placeholder()}
            className="h-8 bg-card px-2.5 text-xs"
          />
        </div>
      ) : null}

      <div className="flex items-center justify-between px-4 pb-1">
        <span className="text-[11px] font-medium tracking-wide text-muted-foreground">
          {m.sidebar_projects()}
        </span>
        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={m.sidebar_add_project()}
              onClick={onAddProject}
              className="size-6 text-muted-foreground hover:text-foreground"
            >
              <Plus className="size-3.5" />
            </Button>
          </TooltipTrigger>
          <TooltipContent>{m.sidebar_add_project_tooltip()}</TooltipContent>
        </Tooltip>
      </div>

      <SidebarContent>
        <ScrollArea className="min-h-0 flex-1">
          <div className="flex flex-col gap-px px-2 pb-2">
            {projects.isPending || sessions.isPending ? (
              <p className="px-2 py-3 text-xs text-muted-foreground">
                {m.sidebar_loading_projects()}
              </p>
            ) : null}
            {projects.isError || sessions.isError ? (
              <p className="px-2 py-3 text-xs text-destructive">
                {describeConnectError(projects.error ?? sessions.error)}
              </p>
            ) : null}
            {!projects.isPending && !sessions.isPending && filteredGroups.length === 0 ? (
              <div className="px-2 py-6 text-center">
                <p className="text-xs font-medium text-muted-foreground">
                  {m.sidebar_no_projects()}
                </p>
                <p className="mt-1 text-[11px] text-muted-foreground/70">
                  {m.sidebar_no_projects_hint()}
                </p>
              </div>
            ) : null}

            {filteredGroups.map((group) => {
              const isCollapsed = collapsedProjects.has(group.projectId);
              const projectMissing = group.projectId.length === 0;
              const attentionCount = group.sessions.filter(
                (entry) => entry.status === "attention",
              ).length;
              return (
                <section key={group.projectId || "none"} aria-label={group.name}>
                  <button
                    type="button"
                    className="group flex h-8 w-full items-center gap-1.5 rounded-md px-2 text-left text-[13px] text-foreground/85 transition-colors hover:bg-sidebar-accent hover:text-foreground"
                    aria-expanded={!isCollapsed}
                    onClick={() => toggleProject(group.projectId)}
                  >
                    <ChevronRight
                      className={cn(
                        "size-3.5 shrink-0 text-muted-foreground transition-transform",
                        !isCollapsed && "rotate-90",
                      )}
                    />
                    <Folder className="size-4 shrink-0 text-muted-foreground" />
                    <span className="min-w-0 flex-1 truncate font-medium">{group.name}</span>
                    {attentionCount > 0 ? (
                      <Badge variant="warning" className="h-4 px-1.5 text-[10px]">
                        {attentionCount}
                      </Badge>
                    ) : (
                      <span className="text-[11px] text-muted-foreground/60">
                        {group.sessions.length}
                      </span>
                    )}
                  </button>

                  {!isCollapsed ? (
                    <div className="flex flex-col gap-px py-0.5">
                      {group.sessions.length === 0 ? (
                        <p className="py-1 pr-2 pl-9 text-[11px] text-muted-foreground/70">
                          {m.sidebar_no_sessions()}
                        </p>
                      ) : null}
                      {group.sessions.map((entry) => (
                        <SessionRow
                          key={entry.session.sessionId}
                          entry={entry}
                          depth={0}
                          {...(selectedSessionId === undefined ? {} : { selectedSessionId })}
                          collapsedSessions={collapsedSessions}
                          onToggleSession={toggleSession}
                        />
                      ))}
                      {!projectMissing ? (
                        <button
                          type="button"
                          onClick={() => onNewSession(group.projectId)}
                          className="flex h-7 items-center gap-2 rounded-md pr-2 pl-9 text-[12px] text-muted-foreground/80 transition-colors hover:bg-sidebar-accent hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none"
                        >
                          <FolderPlus className="size-3.5 shrink-0" />
                          <span className="truncate">
                            {m.sidebar_new_session_in({ name: group.name })}
                          </span>
                        </button>
                      ) : null}
                    </div>
                  ) : null}
                </section>
              );
            })}
          </div>
        </ScrollArea>
      </SidebarContent>

      <SidebarFooter className="px-2 py-2">
        <SidebarUtilityBar onOpenQuota={onOpenQuota} />
      </SidebarFooter>
    </Sidebar>
  );
}
