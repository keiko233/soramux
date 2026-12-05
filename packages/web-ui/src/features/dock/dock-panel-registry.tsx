// SPDX-License-Identifier: AGPL-3.0-or-later

import type {
  DockviewApi,
  DockviewGroupPanel,
  IDockviewHeaderActionsProps,
  IDockviewPanelHeaderProps,
  IDockviewPanelProps,
} from "dockview-react";
import { createContext, useContext, useEffect, useState, type ReactNode } from "react";
import ChatSquare from "~icons/solar/chat-square-linear";
import CloseIcon from "~icons/solar/close-linear";
import CodeSquare from "~icons/solar/code-square-linear";
import Folder from "~icons/solar/folder-2-linear";
import GitPullRequest from "~icons/solar/git-pull-request-linear";
import MaximizeIcon from "~icons/solar/maximize-square-2-linear";
import MinimizeIcon from "~icons/solar/minimize-square-2-linear";
import PieChart from "~icons/solar/pie-chart-2-linear";
import PopoutIcon from "~icons/solar/square-share-line-linear";
import WindowIcon from "~icons/solar/window-frame-linear";
import { useGitStatus } from "../../api/workspace";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { m } from "../../paraglide/messages.js";
import { ChangesPanel } from "../inspector/changes-panel";
import { ContextPanel } from "../inspector/context-panel";
import { SessionTerminalPanel } from "../inspector/session-terminal-panel";
import { WorktreeFileTree } from "../inspector/worktree-file-tree";
import {
  DOCK_ITEM_MIME,
  toDockPanelParams,
  type DockDragPayload,
  type DockPanelKind,
  type DockPanelParams,
} from "./dock-types";

/**
 * Host-provided render context. `transcript` returns the host's rendered
 * transcript for the panel params so the dock slice never imports the `(main)`
 * route tree. `onDragPayload` publishes the cross-window drag payload.
 */
export interface DockPanelRenderContext {
  readonly transcript: (params: DockPanelParams) => ReactNode;
  readonly onPopoutPanel?: ((panelId: string, groupId: string) => void) | undefined;
  readonly onPopoutGroup?: ((groupId: string) => void) | undefined;
  readonly onDragPayload?: ((payload: DockDragPayload) => void) | undefined;
  readonly workspaceId?: string | undefined;
  readonly windowId?: string | undefined;
}

const DockPanelContext = createContext<DockPanelRenderContext | undefined>(undefined);

function useDockPanelContext(): DockPanelRenderContext {
  const context = useContext(DockPanelContext);
  if (context === undefined) {
    throw new Error("Dock panel rendered outside DockPanelProvider");
  }
  return context;
}

export function DockPanelProvider({
  context,
  children,
}: {
  readonly context: DockPanelRenderContext;
  readonly children: ReactNode;
}) {
  return <DockPanelContext.Provider value={context}>{children}</DockPanelContext.Provider>;
}

function requireParams(params: unknown): DockPanelParams {
  const value = toDockPanelParams(params);
  if (value === undefined) {
    throw new Error("Dock panel is missing valid DockPanelParams");
  }
  return value;
}

function makePanelComponent(kind: DockPanelKind) {
  return function DockPanelComponent(props: IDockviewPanelProps<Record<string, unknown>>) {
    const params = requireParams(props.params);
    switch (kind) {
      case "transcript": {
        const context = useDockPanelContext();
        return (
          <div className="flex h-full min-h-0 w-full min-w-0 flex-1 flex-col overflow-hidden bg-background">
            {context.transcript(params)}
          </div>
        );
      }
      case "changes":
        return (
          <div className="flex h-full min-h-0 w-full min-w-0 flex-1 flex-col overflow-hidden bg-side">
            <ChangesPanel sessionId={params.sessionId} />
          </div>
        );
      case "context":
        return (
          <div className="flex h-full min-h-0 w-full min-w-0 flex-1 flex-col overflow-hidden bg-side">
            <ContextPanel sessionId={params.sessionId} />
          </div>
        );
      case "files":
        return (
          <div className="flex h-full min-h-0 w-full min-w-0 flex-1 flex-col overflow-hidden bg-side">
            <WorktreeFileTree sessionId={params.sessionId} />
          </div>
        );
      case "terminal":
        return (
          <div className="flex h-full min-h-0 w-full min-w-0 flex-1 flex-col overflow-hidden bg-side">
            <SessionTerminalPanel sessionId={params.sessionId} />
          </div>
        );
      case "iframe":
        if (params.iframeUrl === undefined || params.iframeUrl.length === 0) {
          return (
            <div className="flex h-full min-h-0 w-full flex-1 items-center justify-center bg-side p-6 text-xs text-tx3">
              {m.dock_iframe_unavailable()}
            </div>
          );
        }
        return (
          <iframe
            title={params.title ?? m.dock_iframe_title()}
            src={params.iframeUrl}
            className="block h-full w-full flex-1 border-0 bg-background"
            sandbox="allow-same-origin allow-forms"
          />
        );
    }
  };
}

export const DOCK_PANEL_COMPONENTS: Record<
  DockPanelKind,
  (props: IDockviewPanelProps<Record<string, unknown>>) => ReactNode
> = {
  transcript: makePanelComponent("transcript"),
  changes: makePanelComponent("changes"),
  context: makePanelComponent("context"),
  files: makePanelComponent("files"),
  terminal: makePanelComponent("terminal"),
  iframe: makePanelComponent("iframe"),
};

const DOCK_PANEL_ICONS: Record<DockPanelKind, (props: { className?: string }) => ReactNode> = {
  transcript: ChatSquare,
  changes: GitPullRequest,
  context: PieChart,
  files: Folder,
  terminal: CodeSquare,
  iframe: WindowIcon,
};

export function dockPanelIcon(
  kind: DockPanelKind,
): (props: { readonly className?: string }) => ReactNode {
  return DOCK_PANEL_ICONS[kind];
}

function renderDockPanelIcon(kind: DockPanelKind, className: string): ReactNode {
  const Icon = DOCK_PANEL_ICONS[kind];
  return <Icon className={className} />;
}

export function dockPanelTitle(kind: DockPanelKind): string {
  switch (kind) {
    case "transcript":
      return m.dock_panel_transcript();
    case "changes":
      return m.inspector_tab_changes();
    case "context":
      return m.inspector_tab_context();
    case "files":
      return m.inspector_tab_files();
    case "terminal":
      return m.inspector_tab_terminal();
    case "iframe":
      return m.dock_panel_iframe();
  }
}

function useChangesBadge(kind: DockPanelKind, sessionId: string | undefined): number | undefined {
  const enabled = kind === "changes" && typeof sessionId === "string" && sessionId.length > 0;
  const query = useGitStatus(enabled ? sessionId : undefined);
  return query.data?.isGitRepo === true && query.data.files.length > 0
    ? query.data.files.length
    : undefined;
}

/**
 * Custom Dockview tab: icon, localized title, git changed-file badge for
 * `changes`, close button, and cross-window drag payload publication.
 */
export function DockTabHeader(props: IDockviewPanelHeaderProps) {
  const context = useDockPanelContext();
  const params = toDockPanelParams(props.params);
  const kind = params?.kind ?? "transcript";
  const title = params?.title ?? dockPanelTitle(kind);
  const changedFileCount = useChangesBadge(kind, params?.sessionId);

  return (
    <div
      data-testid="soramux-dock-tab"
      data-panel-kind={kind}
      draggable
      onDragStart={(event) => {
        if (params === undefined) {
          return;
        }
        const payload: DockDragPayload = {
          workspaceId: context.workspaceId ?? "workspace",
          sourceWindowId: context.windowId ?? "window",
          panelId: props.api.id,
          params,
        };
        event.dataTransfer.setData(DOCK_ITEM_MIME, JSON.stringify(payload));
        context.onDragPayload?.(payload);
      }}
      className="dv-default-tab flex h-full min-w-0 items-center gap-1.5 pr-1"
    >
      {renderDockPanelIcon(kind, "size-3.5 shrink-0 text-tx3")}
      <span className="dv-default-tab-content min-w-0 truncate text-[12.5px] font-medium">
        {title}
      </span>
      {changedFileCount !== undefined ? (
        <span className="inline-flex h-4 min-w-4 shrink-0 items-center justify-center bg-ac px-1 text-[10.5px] leading-none font-medium text-ac-ink tabular-nums">
          {changedFileCount}
        </span>
      ) : null}
      <button
        type="button"
        className="dv-default-tab-action inline-flex size-5 shrink-0 items-center justify-center text-tx3 hover:bg-s3 hover:text-foreground"
        aria-label={m.dock_close_tab()}
        onPointerDown={(event) => event.preventDefault()}
        onClick={(event) => {
          event.preventDefault();
          props.api.close();
        }}
      >
        <CloseIcon className="size-3.5" />
      </button>
    </div>
  );
}

function HeaderIconButton({
  label,
  onClick,
  children,
}: {
  readonly label: string;
  readonly onClick: () => void;
  readonly children: ReactNode;
}) {
  return (
    <Button
      variant="ghost"
      size="icon-xs"
      aria-label={label}
      title={label}
      onClick={onClick}
      className="size-5 shrink-0 text-tx3 hover:text-foreground"
    >
      {children}
    </Button>
  );
}

function dockGroupBackToGrid(group: DockviewGroupPanel, containerApi: DockviewApi): void {
  const reference = containerApi.groups.find(
    (candidate) => candidate.id !== group.id && candidate.api.location.type === "grid",
  );
  if (reference === undefined) {
    return;
  }
  group.api.moveTo({ group: reference, position: "center" });
}

/**
 * Group header actions rendered at the top-right of every dock group:
 * Float/Dock, Pop out, Maximize/Restore.
 */
function DockGroupHeaderActions({ header }: { readonly header: IDockviewHeaderActionsProps }) {
  const { api, containerApi, group, isGroupActive } = header;
  const context = useDockPanelContext();
  const [isMaximized, setIsMaximized] = useState(() => api.isMaximized());
  const [floating, setFloating] = useState(() => api.location.type === "floating");

  useEffect(() => {
    const maximizedDisposable = containerApi.onDidMaximizedGroupChange(() => {
      setIsMaximized(api.isMaximized());
    });
    const locationDisposable = api.onDidLocationChange((event) => {
      setFloating(event.location.type === "floating");
    });
    return () => {
      maximizedDisposable.dispose();
      locationDisposable.dispose();
    };
  }, [api, containerApi]);
  const activePanel = group.activePanel;

  return (
    <div className={cn("flex items-center gap-0.5 pr-1", !isGroupActive && "opacity-60")}>
      <HeaderIconButton
        label={floating ? m.dock_dock() : m.dock_float()}
        onClick={() => {
          if (floating) {
            dockGroupBackToGrid(group, containerApi);
          } else {
            containerApi.addFloatingGroup(group);
          }
        }}
      >
        <MinimizeIcon className="size-3.5" />
      </HeaderIconButton>
      <HeaderIconButton
        label={m.dock_popout()}
        onClick={() => {
          if (context.onPopoutGroup !== undefined) {
            context.onPopoutGroup(group.id);
          } else if (activePanel !== undefined && context.onPopoutPanel !== undefined) {
            context.onPopoutPanel(activePanel.id, group.id);
          }
        }}
      >
        <PopoutIcon className="size-3.5" />
      </HeaderIconButton>
      <HeaderIconButton
        label={isMaximized ? m.dock_restore() : m.dock_maximize()}
        onClick={() => {
          if (isMaximized) {
            api.exitMaximized();
          } else {
            api.maximize();
          }
        }}
      >
        {isMaximized ? (
          <MinimizeIcon className="size-3.5" />
        ) : (
          <MaximizeIcon className="size-3.5" />
        )}
      </HeaderIconButton>
    </div>
  );
}

export function DockGroupHeaderActionsRenderer(header: IDockviewHeaderActionsProps) {
  return <DockGroupHeaderActions header={header} />;
}
