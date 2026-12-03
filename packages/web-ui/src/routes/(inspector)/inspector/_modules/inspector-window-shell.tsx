// SPDX-License-Identifier: AGPL-3.0-or-later

import { Link, Outlet, useParams } from "@tanstack/react-router";
import { useCallback, useEffect, useRef } from "react";
import { invalidateSessionWorkspace, useGitStatus } from "../../../../api/workspace";
import { cn } from "../../../../components/ui/cn";
import { EmptyState } from "../../../../components/ui/empty-state";
import { m } from "../../../../paraglide/messages.js";
import {
  INSPECTOR_TABS,
  inspectorTabBadge,
  shouldRefreshInspectorForEvent,
} from "../../../../features/inspector/tabs";
import { useWindowEvents } from "../../../../platform/use-window-lifecycle";
import { WindowHostProvider } from "../../../../platform/window-host-provider";

const EVENT_REFRESH_DEBOUNCE_MS = 500;

export function InspectorWindowShell() {
  const params = useParams({ strict: false });
  const sessionId = typeof params.sessionId === "string" ? params.sessionId : "";
  const gitStatus = useGitStatus(sessionId.length > 0 ? sessionId : undefined);
  const changedFileCount = gitStatus.data?.isGitRepo ? gitStatus.data.files.length : 0;

  const refreshTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const scheduleWorkspaceRefresh = useCallback(() => {
    if (sessionId.length === 0) {
      return;
    }
    if (refreshTimerRef.current !== undefined) {
      clearTimeout(refreshTimerRef.current);
    }
    refreshTimerRef.current = setTimeout(() => {
      refreshTimerRef.current = undefined;
      void invalidateSessionWorkspace(sessionId);
    }, EVENT_REFRESH_DEBOUNCE_MS);
  }, [sessionId]);

  useEffect(
    () => () => {
      if (refreshTimerRef.current !== undefined) {
        clearTimeout(refreshTimerRef.current);
      }
    },
    [],
  );

  useWindowEvents(
    (event) => {
      if (shouldRefreshInspectorForEvent(event, sessionId)) {
        scheduleWorkspaceRefresh();
      }
    },
    () => {
      scheduleWorkspaceRefresh();
    },
  );

  return (
    <WindowHostProvider currentWindow="inspector">
      <div className="flex h-screen min-h-0 flex-col overflow-hidden bg-sidebar text-foreground">
        {sessionId.length === 0 ? (
          <div className="flex min-h-0 flex-1 items-center justify-center p-6">
            <EmptyState
              title={m.inspector_no_session_title()}
              description={m.inspector_no_session_description()}
            />
          </div>
        ) : (
          <>
            <nav
              aria-label={m.inspector_nav_aria()}
              className="flex h-14 shrink-0 items-center gap-0.5 border-b border-border px-2.5"
            >
              {INSPECTOR_TABS.map((tab) => {
                const badge = inspectorTabBadge(tab.id, changedFileCount);
                return (
                  <Link
                    key={tab.id}
                    to={tab.to}
                    params={{ sessionId }}
                    className={cn(
                      "inline-flex h-8 items-center gap-1.5 rounded-[7px] px-2.5 text-[13px] text-muted-foreground transition-colors hover:text-foreground",
                      "focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                    )}
                    activeProps={{
                      className: "bg-secondary font-medium text-foreground",
                    }}
                  >
                    <span>{tab.label}</span>
                    {badge !== undefined ? (
                      <span className="inline-flex h-[18px] min-w-[18px] items-center justify-center rounded-full bg-muted px-1.5 text-[11px] font-medium text-foreground">
                        {badge}
                      </span>
                    ) : null}
                  </Link>
                );
              })}
            </nav>

            <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
              <Outlet />
            </div>
          </>
        )}
      </div>
    </WindowHostProvider>
  );
}
