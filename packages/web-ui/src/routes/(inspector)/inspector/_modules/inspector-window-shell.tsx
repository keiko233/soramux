// SPDX-License-Identifier: AGPL-3.0-or-later

import { Link, Outlet, useNavigate, useParams } from "@tanstack/react-router";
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
import {
  getWindowBus,
  isWindowBusEnvelope,
  postToParentWindow,
} from "../../../../platform/window-bus";

const EVENT_REFRESH_DEBOUNCE_MS = 500;

export function InspectorWindowShell() {
  const params = useParams({ strict: false });
  const sessionId = typeof params.sessionId === "string" ? params.sessionId : "";
  const navigate = useNavigate();
  const sessionIdRef = useRef(sessionId);

  useEffect(() => {
    sessionIdRef.current = sessionId;
  }, [sessionId]);

  // The host keeps this window loaded and retargets it with a directed
  // `inspector:navigate` message instead of reloading the iframe.
  useEffect(() => {
    const onMessage = (event: MessageEvent<unknown>) => {
      if (
        event.origin !== globalThis.location.origin ||
        event.source !== globalThis.window.parent ||
        !isWindowBusEnvelope(event.data)
      ) {
        return;
      }
      const message = event.data.message;
      if (message.type !== "inspector:navigate" || message.sessionId === sessionIdRef.current) {
        return;
      }
      void navigate({
        to: "/inspector/$sessionId/changes",
        params: { sessionId: message.sessionId },
      });
    };
    globalThis.window.addEventListener("message", onMessage);
    postToParentWindow({ type: "inspector:ready", sourceId: getWindowBus().sourceId });
    return () => {
      globalThis.window.removeEventListener("message", onMessage);
    };
  }, [navigate]);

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
      <div className="flex h-screen min-h-0 flex-col overflow-hidden bg-side text-foreground">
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
              className="flex h-8 shrink-0 items-stretch bg-side pr-2"
            >
              {INSPECTOR_TABS.map((tab) => {
                const Icon = tab.icon;
                const badge = inspectorTabBadge(tab.id, changedFileCount);
                return (
                  <Link
                    key={tab.id}
                    to={tab.to}
                    params={{ sessionId }}
                    className={cn(
                      "relative inline-flex h-8 items-center gap-2 px-3 text-[13px] leading-none font-medium whitespace-nowrap text-tx2 transition-colors",
                      "hover:bg-s2 hover:text-foreground",
                      "focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
                      "data-[status=active]:bg-background data-[status=active]:text-foreground",
                      "after:absolute after:inset-x-0 after:top-0 after:h-0.5 after:bg-ac after:opacity-0 after:transition-opacity",
                      "data-[status=active]:after:opacity-100",
                    )}
                  >
                    <Icon className="size-3.5 shrink-0" />
                    <span>{tab.label}</span>
                    {badge !== undefined ? (
                      <span className="inline-flex h-4 min-w-4 items-center justify-center bg-ac px-1 text-[11px] leading-none font-medium text-ac-ink tabular-nums">
                        {badge}
                      </span>
                    ) : null}
                  </Link>
                );
              })}
            </nav>

            <div className="flex min-h-0 flex-1 flex-col overflow-hidden bg-side">
              <Outlet />
            </div>
          </>
        )}
      </div>
    </WindowHostProvider>
  );
}
