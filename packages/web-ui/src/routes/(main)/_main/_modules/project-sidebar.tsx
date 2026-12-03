// SPDX-License-Identifier: AGPL-3.0-or-later

import { Link, useNavigate } from "@tanstack/react-router";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import AddFolder from "~icons/solar/add-folder-linear";
import Plus from "~icons/solar/add-linear";
import AltArrowDown from "~icons/solar/alt-arrow-down-linear";
import AltArrowRight from "~icons/solar/alt-arrow-right-linear";
import Folder from "~icons/solar/folder-2-linear";
import Search from "~icons/solar/magnifer-linear";
import PanelLeft from "~icons/solar/panel-left-linear";
import SquarePen from "~icons/solar/pen-new-square-linear";
import Gauge from "~icons/solar/pie-chart-2-linear";
import Settings2 from "~icons/solar/settings-linear";
import { usePendingAsks } from "../../../../api/asks";
import { describeConnectError } from "../../../../api/errors";
import {
  useArchivedSessions,
  useArchiveSession,
  useCancelPrompt,
  useDeleteSession,
  useRenameSession,
  useSessions,
} from "../../../../api/sessions";
import { useProjects } from "../../../../api/workspace";
import { AgentLogo } from "../../../../components/agent-logo";
import { Badge } from "../../../../components/ui/badge";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "../../../../components/ui/context-menu";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "../../../../components/ui/dropdown-menu";
import { Kbd } from "../../../../components/ui/kbd";
import { ScrollArea } from "../../../../components/ui/scroll-area";
import { Sidebar } from "../../../../components/ui/sidebar";
import { Tooltip, TooltipContent, TooltipTrigger } from "../../../../components/ui/tooltip";
import { m } from "../../../../paraglide/messages.js";
import { useWindowHost } from "../../../../platform/window-host-provider";
import {
  buildSessionTree,
  type SessionTreeEntry,
  type SessionTreeGroup,
  type SessionVisualStatus,
} from "./session-tree";
import {
  SessionContextMenu,
  SessionContextMenuContent,
  type SessionMenuActions,
} from "./session-context-menu";
import { SessionManageDialog, type SessionManageTarget } from "./session-manage-dialogs";
import { SidebarUtilityBar } from "./sidebar-utility-bar";

const STATUS_DOT: Record<SessionVisualStatus, string> = {
  running: "bg-success pulse-dot",
  attention: "bg-warning",
  stopped: "bg-status-idle",
};

interface FlatSessionEntry {
  readonly entry: SessionTreeEntry;
  readonly groupName: string;
}

function flattenEntries(groups: readonly SessionTreeGroup[]): readonly FlatSessionEntry[] {
  const entries: FlatSessionEntry[] = [];
  const walk = (group: SessionTreeGroup, entry: SessionTreeEntry) => {
    entries.push({ entry, groupName: group.name });
    for (const child of entry.children) {
      walk(group, child);
    }
  };
  for (const group of groups) {
    for (const entry of group.sessions) {
      walk(group, entry);
    }
  }
  return entries;
}

function sessionTreeMatches(entry: SessionTreeEntry, query: string): boolean {
  return (
    entry.session.title.toLowerCase().includes(query) ||
    entry.children.some((child) => sessionTreeMatches(child, query))
  );
}

function formatSessionRecency(lastUpdatedUnixMs: bigint, nowMs: number): string {
  const timestamp = Number(lastUpdatedUnixMs);
  if (!Number.isFinite(timestamp) || timestamp <= 0) {
    return "";
  }
  const minutes = Math.floor(Math.max(0, nowMs - timestamp) / 60_000);
  if (minutes < 1) {
    return m.session_recency_now();
  }
  if (minutes < 60) {
    return m.session_recency_minutes({ count: minutes });
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 24) {
    return m.session_recency_hours({ count: hours });
  }
  const days = Math.floor(hours / 24);
  if (days < 7) {
    return m.session_recency_days({ count: days });
  }
  return m.session_recency_weeks({ count: Math.floor(days / 7) });
}

function SessionRow({
  entry,
  depth,
  selectedSessionId,
  collapsedSessions,
  onToggleSession,
  nowMs,
  actions,
}: {
  readonly entry: SessionTreeEntry;
  readonly depth: number;
  readonly selectedSessionId?: string;
  readonly collapsedSessions: ReadonlySet<string>;
  readonly onToggleSession: (sessionId: string) => void;
  readonly nowMs: number;
  readonly actions: SessionMenuActions;
}) {
  const active = entry.session.sessionId === selectedSessionId;
  const hasChildren = entry.children.length > 0;
  const collapsed = collapsedSessions.has(entry.session.sessionId);
  const paddingLeft = 34 + depth * 14;
  const meta =
    entry.status === "attention"
      ? m.session_needs_input()
      : formatSessionRecency(entry.session.updatedUnixMs, nowMs);

  return (
    <>
      <div className="relative flex items-center">
        {hasChildren ? (
          <button
            type="button"
            aria-label={m.subagent_toggle_children({ count: entry.descendantCount })}
            aria-expanded={!collapsed}
            onClick={() => onToggleSession(entry.session.sessionId)}
            className="absolute z-10 flex size-4 items-center justify-center text-tx3 transition-colors hover:text-tx"
            style={{ left: paddingLeft - 18 }}
          >
            <AltArrowRight
              className={cn("size-3 transition-transform", !collapsed && "rotate-90")}
              aria-hidden="true"
            />
          </button>
        ) : null}
        <SessionContextMenu entry={entry} actions={actions}>
          <Link
            to="/session/$sessionId"
            params={{ sessionId: entry.session.sessionId }}
            className={cn(
              "flex min-h-8 w-full min-w-0 items-center gap-2 pr-2 text-[12.5px] leading-5 transition-colors",
              active ? "bg-s3 text-tx" : "text-tx2 hover:bg-s2 hover:text-tx",
            )}
            style={{ paddingLeft }}
            title={entry.session.title || entry.session.sessionId}
          >
            <span
              className={cn("size-1.5 shrink-0", STATUS_DOT[entry.status])}
              aria-hidden="true"
            />
            <span className="min-w-0 flex-1 truncate">
              {entry.session.title || m.session_untitled()}
            </span>
            {entry.runningChildCount > 0 ? (
              <Badge
                variant="success"
                aria-label={m.subagent_running_children({ count: entry.runningChildCount })}
                className="h-4 min-w-4 px-1 text-[10px]"
              >
                {entry.runningChildCount}
              </Badge>
            ) : null}
            <span
              className={cn(
                "shrink-0 text-[11px] tabular-nums",
                entry.status === "attention" ? "text-warning" : "text-tx3",
              )}
            >
              {meta}
            </span>
          </Link>
        </SessionContextMenu>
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
              nowMs={nowMs}
              actions={actions}
            />
          ))
        : null}
    </>
  );
}

function RailButton({
  label,
  onClick,
  children,
}: {
  readonly label: string;
  readonly onClick: () => void;
  readonly children: ReactNode;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          variant="ghost"
          size="icon"
          aria-label={label}
          onClick={onClick}
          className="text-tx2 hover:bg-s3 hover:text-tx"
        >
          {children}
        </Button>
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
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
  const cancelPromptMutation = useCancelPrompt();
  const renameMutation = useRenameSession();
  const archiveMutation = useArchiveSession();
  const deleteMutation = useDeleteSession();
  const navigate = useNavigate();
  const [manageTarget, setManageTarget] = useState<SessionManageTarget | null>(null);
  const [manageError, setManageError] = useState<string | null>(null);
  const [showArchived, setShowArchived] = useState(false);
  const archivedSessions = useArchivedSessions(showArchived);
  const [actionError, setActionError] = useState<string | null>(null);
  const copyText = useCallback((value: string) => {
    setActionError(null);
    globalThis.navigator.clipboard
      .writeText(value)
      .catch((error: unknown) => setActionError(describeConnectError(error)));
  }, []);
  const actions = useMemo<SessionMenuActions>(
    () => ({
      cancelPrompt: (sessionId) => {
        setActionError(null);
        cancelPromptMutation.mutate(
          { sessionId },
          { onError: (error) => setActionError(describeConnectError(error)) },
        );
      },
      copy: copyText,
      rename: (session) => {
        setManageError(null);
        setManageTarget({ kind: "rename", session });
      },
      remove: (session) => {
        setManageError(null);
        setManageTarget({ kind: "delete", session });
      },
      setArchived: (session, archived) => {
        setActionError(null);
        archiveMutation.mutate(
          { sessionId: session.sessionId, archived },
          { onError: (error) => setActionError(describeConnectError(error)) },
        );
      },
    }),
    [cancelPromptMutation, copyText, archiveMutation],
  );
  const manageBusy = renameMutation.isPending || deleteMutation.isPending;
  const closeManage = useCallback(() => {
    setManageTarget(null);
    setManageError(null);
  }, []);
  const manageDialog = (
    <SessionManageDialog
      target={manageTarget}
      busy={manageBusy}
      error={manageError}
      onClose={closeManage}
      onRename={(sessionId, title) => {
        setManageError(null);
        renameMutation.mutate(
          { sessionId, title },
          {
            onSuccess: () => setManageTarget(null),
            onError: (error) => setManageError(describeConnectError(error)),
          },
        );
      }}
      onDelete={(sessionId) => {
        setManageError(null);
        deleteMutation.mutate(
          { sessionId },
          {
            onSuccess: () => {
              setManageTarget(null);
              if (sessionId === selectedSessionId) {
                void navigate({ to: "/" });
              }
            },
            onError: (error) => setManageError(describeConnectError(error)),
          },
        );
      }}
    />
  );
  const { openWindow } = useWindowHost();
  const [filter, setFilter] = useState("");
  const [collapsedProjects, setCollapsedProjects] = useState<ReadonlySet<string>>(new Set());
  const [collapsedSessions, setCollapsedSessions] = useState<ReadonlySet<string>>(new Set());
  const [nowMs, setNowMs] = useState(() => Date.now());
  const filterInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const interval = globalThis.setInterval(() => {
      setNowMs(Date.now());
    }, 60_000);
    return () => globalThis.clearInterval(interval);
  }, []);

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
      return groups.map((group) => ({ ...group, nameMatch: true }));
    }
    return groups
      .map((group) => ({
        ...group,
        nameMatch: group.name.toLowerCase().includes(query),
        sessions: group.name.toLowerCase().includes(query)
          ? group.sessions
          : group.sessions.filter((entry) => sessionTreeMatches(entry, query)),
      }))
      .filter((group) => group.nameMatch || group.sessions.length > 0);
  }, [filter, groups]);

  const allEntries = useMemo(() => flattenEntries(groups), [groups]);
  const attentionEntries = useMemo(() => {
    const query = filter.trim().toLowerCase();
    return allEntries
      .filter(
        ({ entry, groupName }) =>
          entry.status === "attention" &&
          (query.length === 0 ||
            entry.session.title.toLowerCase().includes(query) ||
            groupName.toLowerCase().includes(query)),
      )
      .sort((left, right) =>
        Number(right.entry.session.updatedUnixMs - left.entry.session.updatedUnixMs),
      );
  }, [allEntries, filter]);

  const topLevelEntries = useMemo(
    () =>
      groups
        .flatMap((group) => group.sessions)
        .slice()
        .sort((left, right) => Number(right.session.updatedUnixMs - left.session.updatedUnixMs)),
    [groups],
  );

  const empty =
    !projects.isPending && !sessions.isPending && !projects.isError && !sessions.isError
      ? groups.length === 0
      : false;
  const hasProjects = groups.length > 0;

  const focusFilter = useCallback(() => {
    if (collapsed) {
      onToggle();
      globalThis.setTimeout(() => filterInputRef.current?.focus(), 50);
      return;
    }
    filterInputRef.current?.focus();
  }, [collapsed, onToggle]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        focusFilter();
      }
    };
    globalThis.window?.addEventListener("keydown", onKeyDown);
    return () => {
      globalThis.window?.removeEventListener("keydown", onKeyDown);
    };
  }, [focusFilter]);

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
      <Sidebar collapsible="icon">
        <div className="flex h-full flex-col items-center gap-2 py-3">
          <span className="flex size-6 shrink-0 items-center justify-center bg-ac text-[12px] leading-none font-bold text-ac-ink">
            s
          </span>
          <RailButton label={m.session_projects_tooltip()} onClick={onToggle}>
            <PanelLeft className="size-4" aria-hidden="true" />
          </RailButton>
          <RailButton label={m.sidebar_search_sessions_shortcut()} onClick={focusFilter}>
            <Search className="size-4" aria-hidden="true" />
          </RailButton>
          <RailButton label={m.session_new()} onClick={() => onNewSession()}>
            <SquarePen className="size-4" aria-hidden="true" />
          </RailButton>
          <div className="my-1.5 h-px w-7 bg-background" aria-hidden="true" />
          <div className="flex min-h-0 w-full flex-1 flex-col items-center gap-2 overflow-y-auto px-2">
            {topLevelEntries.map((entry) => (
              <ContextMenu key={entry.session.sessionId}>
                <Tooltip>
                  <TooltipTrigger asChild>
                    <ContextMenuTrigger asChild>
                      <Link
                        to="/session/$sessionId"
                        params={{ sessionId: entry.session.sessionId }}
                        aria-label={entry.session.title || entry.session.sessionId}
                        className={cn(
                          "relative flex size-8 shrink-0 items-center justify-center transition-colors",
                          entry.session.sessionId === selectedSessionId ? "bg-s4" : "hover:bg-s3",
                        )}
                      >
                        <AgentLogo
                          providerId={entry.session.providerId}
                          provider={entry.session.provider}
                          className="size-5"
                        />
                        <span
                          className={cn(
                            "absolute right-0.5 bottom-0.5 size-2 ring-2 ring-side",
                            STATUS_DOT[entry.status],
                          )}
                          aria-hidden="true"
                        />
                      </Link>
                    </ContextMenuTrigger>
                  </TooltipTrigger>
                  <TooltipContent>{entry.session.title || m.session_untitled()}</TooltipContent>
                </Tooltip>
                <SessionContextMenuContent entry={entry} actions={actions} />
              </ContextMenu>
            ))}
          </div>
          <RailButton label={m.sidebar_usage_quota()} onClick={onOpenQuota}>
            <Gauge className="size-4" aria-hidden="true" />
          </RailButton>
          <RailButton
            label={m.sidebar_settings()}
            onClick={() => openWindow({ kind: "settings", path: "/settings" })}
          >
            <Settings2 className="size-4" aria-hidden="true" />
          </RailButton>
        </div>
        {manageDialog}
      </Sidebar>
    );
  }

  return (
    <Sidebar collapsible="icon">
      <div className="flex h-[52px] shrink-0 items-center gap-2 pr-2.5 pl-3.5">
        <span className="flex size-6 shrink-0 items-center justify-center bg-ac text-[12px] leading-none font-bold text-ac-ink">
          s
        </span>
        <span className="min-w-0 flex-1 truncate text-sm font-semibold text-tx">soramux</span>
        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={m.sidebar_search_sessions_shortcut()}
              onClick={focusFilter}
              className="text-tx2 hover:bg-s3 hover:text-tx"
            >
              <Search className="size-4" aria-hidden="true" />
            </Button>
          </TooltipTrigger>
          <TooltipContent>
            {m.sidebar_search_sessions_shortcut()} <Kbd>⌘K</Kbd>
          </TooltipContent>
        </Tooltip>
        <DropdownMenu>
          <Tooltip>
            <TooltipTrigger asChild>
              <DropdownMenuTrigger asChild>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  aria-label={m.sidebar_new_session_shortcut()}
                  className="text-tx2 hover:bg-s3 hover:text-tx"
                >
                  <SquarePen className="size-4" aria-hidden="true" />
                </Button>
              </DropdownMenuTrigger>
            </TooltipTrigger>
            <TooltipContent>{m.sidebar_new_session_shortcut()}</TooltipContent>
          </Tooltip>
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
        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={m.session_projects_tooltip()}
              onClick={onToggle}
              className="text-tx2 hover:bg-s3 hover:text-tx"
            >
              <PanelLeft className="size-4" aria-hidden="true" />
            </Button>
          </TooltipTrigger>
          <TooltipContent>
            {m.session_projects_tooltip()} <Kbd>⌘B</Kbd>
          </TooltipContent>
        </Tooltip>
      </div>

      {!empty ? (
        <div className="shrink-0 px-3 pb-2.5">
          <label className="flex h-8 items-center gap-2 bg-s1 px-2.5">
            <Search className="size-3.5 shrink-0 text-tx3" aria-hidden="true" />
            <input
              ref={filterInputRef}
              value={filter}
              onChange={(event) => setFilter(event.target.value)}
              placeholder={m.sidebar_filter_sessions_placeholder()}
              aria-label={m.sidebar_filter_sessions()}
              className="min-w-0 flex-1 bg-transparent text-[13px] text-tx outline-none placeholder:text-tx3"
            />
            <Kbd>⌘K</Kbd>
          </label>
        </div>
      ) : null}

      <ScrollArea className="min-h-0 flex-1">
        <div className="flex min-h-full flex-col gap-3.5 px-2 pb-2">
          {projects.isPending || sessions.isPending ? (
            <p className="px-2 py-3 text-xs text-tx3">{m.sidebar_loading_projects()}</p>
          ) : null}
          {projects.isError || sessions.isError ? (
            <p className="px-2 py-3 text-xs text-err">
              {describeConnectError(projects.error ?? sessions.error)}
            </p>
          ) : null}
          {actionError !== null ? (
            <p className="px-2 py-3 text-xs text-err">{actionError}</p>
          ) : null}

          {empty ? (
            <>
              <div className="flex h-[34px] shrink-0 items-center justify-between pr-1 pl-3.5">
                <span className="text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
                  {m.sidebar_projects()}
                </span>
                <Tooltip>
                  <TooltipTrigger asChild>
                    <Button
                      variant="ghost"
                      size="icon-xs"
                      aria-label={m.sidebar_add_project()}
                      onClick={onAddProject}
                      className="text-tx3 hover:bg-s3 hover:text-tx"
                    >
                      <Plus className="size-3.5" aria-hidden="true" />
                    </Button>
                  </TooltipTrigger>
                  <TooltipContent>{m.sidebar_add_project_tooltip()}</TooltipContent>
                </Tooltip>
              </div>
              <div className="flex flex-1 flex-col items-center justify-center gap-2 px-6 pb-6 text-center">
                <span className="mb-2 flex size-10 items-center justify-center bg-s3 text-tx2">
                  <AddFolder className="size-5" aria-hidden="true" />
                </span>
                <h3 className="text-sm font-semibold text-tx">{m.sidebar_no_projects()}</h3>
                <p className="max-w-[240px] text-[13px] leading-5 text-tx3">
                  {m.sidebar_no_projects_hint()}
                </p>
                <Button size="sm" className="mt-2" onClick={onAddProject}>
                  <Plus className="size-3.5" aria-hidden="true" />
                  {m.sidebar_open_project()}
                </Button>
              </div>
            </>
          ) : (
            <>
              {attentionEntries.length > 0 ? (
                <section className="flex flex-col gap-0.5" aria-label={m.sidebar_needs_attention()}>
                  <div className="flex h-6 items-center gap-2 px-2">
                    <span className="text-[11px] font-semibold tracking-[0.06em] text-warning uppercase">
                      {m.sidebar_needs_attention()}
                    </span>
                    <Badge variant="warning" className="h-4 min-w-4 px-1">
                      {attentionEntries.length}
                    </Badge>
                  </div>
                  {attentionEntries.map(({ entry, groupName }) => (
                    <SessionContextMenu
                      key={entry.session.sessionId}
                      entry={entry}
                      actions={actions}
                    >
                      <Link
                        to="/session/$sessionId"
                        params={{ sessionId: entry.session.sessionId }}
                        className={cn(
                          "flex min-h-11 w-full items-start gap-2.5 px-2.5 py-1.5 transition-colors",
                          entry.session.sessionId === selectedSessionId
                            ? "bg-s3 text-tx"
                            : "text-tx2 hover:bg-s2 hover:text-tx",
                        )}
                      >
                        <span
                          className="mt-[7px] size-1.5 shrink-0 bg-warning"
                          aria-hidden="true"
                        />
                        <span className="flex min-w-0 flex-1 flex-col gap-px">
                          <span className="truncate text-[13px] text-tx">
                            {entry.session.title || m.session_untitled()}
                          </span>
                          <span className="truncate text-[11px] text-tx3">
                            {groupName} ·{" "}
                            {pendingAskSessionIds.has(entry.session.sessionId)
                              ? m.session_status_needs_approval()
                              : m.session_needs_input()}
                          </span>
                        </span>
                      </Link>
                    </SessionContextMenu>
                  ))}
                </section>
              ) : null}

              <section className="flex flex-col gap-0.5" aria-label={m.sidebar_projects()}>
                <div className="flex h-[26px] items-center justify-between pr-1 pl-2">
                  <span className="text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
                    {m.sidebar_projects()}
                  </span>
                  <Tooltip>
                    <TooltipTrigger asChild>
                      <Button
                        variant="ghost"
                        size="icon-xs"
                        aria-label={m.sidebar_add_project()}
                        onClick={onAddProject}
                        className="text-tx3 hover:bg-s3 hover:text-tx"
                      >
                        <Plus className="size-3.5" aria-hidden="true" />
                      </Button>
                    </TooltipTrigger>
                    <TooltipContent>{m.sidebar_add_project_tooltip()}</TooltipContent>
                  </Tooltip>
                </div>

                {filteredGroups.map((group) => {
                  const isCollapsed = collapsedProjects.has(group.projectId);
                  const projectMissing = group.projectId.length === 0;
                  return (
                    <div key={group.projectId || "none"} className="mb-1.5 flex flex-col gap-px">
                      <ContextMenu>
                        <ContextMenuTrigger asChild>
                          <button
                            type="button"
                            className="flex min-h-[30px] w-full items-center gap-2 px-1.5 text-left text-[13px] text-tx transition-colors hover:bg-s2"
                            aria-expanded={!isCollapsed}
                            onClick={() => toggleProject(group.projectId)}
                          >
                            {isCollapsed ? (
                              <AltArrowRight
                                className="size-3.5 shrink-0 text-tx3"
                                aria-hidden="true"
                              />
                            ) : (
                              <AltArrowDown
                                className="size-3.5 shrink-0 text-tx3"
                                aria-hidden="true"
                              />
                            )}
                            <Folder className="size-4 shrink-0 text-tx3" aria-hidden="true" />
                            <span className="min-w-0 flex-1 truncate font-medium">
                              {group.name}
                            </span>
                            <span className="shrink-0 text-[11px] tabular-nums text-tx3">
                              {group.sessions.length}
                            </span>
                          </button>
                        </ContextMenuTrigger>
                        <ContextMenuContent className="w-52">
                          {projectMissing ? null : (
                            <ContextMenuItem onSelect={() => onNewSession(group.projectId)}>
                              <SquarePen />
                              {m.sidebar_new_session_in({ name: group.name })}
                            </ContextMenuItem>
                          )}
                          <ContextMenuItem
                            disabled={group.path === undefined}
                            onSelect={() => {
                              if (group.path !== undefined) {
                                actions.copy(group.path);
                              }
                            }}
                          >
                            {m.sidebar_context_copy_repo_path()}
                          </ContextMenuItem>
                          <ContextMenuSeparator />
                          <ContextMenuItem onSelect={() => toggleProject(group.projectId)}>
                            {isCollapsed
                              ? m.sidebar_context_expand_project()
                              : m.sidebar_context_collapse_project()}
                          </ContextMenuItem>
                        </ContextMenuContent>
                      </ContextMenu>

                      {!isCollapsed ? (
                        <>
                          {group.sessions.length === 0 ? (
                            <p className="py-1 pr-2 pl-[34px] text-[11px] text-tx3">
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
                              nowMs={nowMs}
                              actions={actions}
                            />
                          ))}
                          {!projectMissing ? (
                            <button
                              type="button"
                              onClick={() => onNewSession(group.projectId)}
                              className="flex min-h-7 w-full items-center gap-2 pr-2 pl-[34px] text-left text-xs text-tx3 transition-colors hover:bg-s2 hover:text-tx"
                            >
                              <Plus className="size-3.5 shrink-0" aria-hidden="true" />
                              <span className="truncate">
                                {m.sidebar_new_session_in({ name: group.name })}
                              </span>
                            </button>
                          ) : null}
                        </>
                      ) : null}
                    </div>
                  );
                })}
              </section>

              <section className="flex flex-col gap-0.5" aria-label={m.sidebar_archived()}>
                <button
                  type="button"
                  className="flex h-[26px] items-center gap-2 pr-1 pl-2 text-left text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase transition-colors hover:text-tx"
                  aria-expanded={showArchived}
                  onClick={() => setShowArchived((current) => !current)}
                >
                  {showArchived ? (
                    <AltArrowDown className="size-3" aria-hidden="true" />
                  ) : (
                    <AltArrowRight className="size-3" aria-hidden="true" />
                  )}
                  {m.sidebar_archived()}
                </button>
                {showArchived
                  ? (archivedSessions.data?.sessions ?? [])
                      .filter((session) => session.archived)
                      .map((session) => {
                        const entry: SessionTreeEntry = {
                          session,
                          status: "stopped",
                          children: [],
                          descendantCount: 0,
                          runningChildCount: 0,
                        };
                        return (
                          <SessionContextMenu
                            key={session.sessionId}
                            entry={entry}
                            actions={actions}
                          >
                            <Link
                              to="/session/$sessionId"
                              params={{ sessionId: session.sessionId }}
                              className={cn(
                                "flex min-h-7 w-full min-w-0 items-center gap-2 px-2.5 text-[12.5px] text-tx2 transition-colors hover:bg-s2 hover:text-tx",
                                session.sessionId === selectedSessionId && "bg-s3 text-tx",
                              )}
                            >
                              <span className="min-w-0 flex-1 truncate">
                                {session.title || m.session_untitled()}
                              </span>
                            </Link>
                          </SessionContextMenu>
                        );
                      })
                  : null}
              </section>
            </>
          )}
        </div>
      </ScrollArea>

      <SidebarUtilityBar onOpenQuota={onOpenQuota} showQuota={hasProjects} />
      {manageDialog}
    </Sidebar>
  );
}
