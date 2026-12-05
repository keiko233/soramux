// SPDX-License-Identifier: AGPL-3.0-or-later

import type { DaemonEvent, WorkspaceInvalidationKind } from "@soramux/proto-ts";
import { useCallback, useEffect, useRef } from "react";
import { getActiveClusterId } from "../../api/cluster-selection";
import { invalidateSessionWorkspace } from "../../api/workspace";
import { useWindowEvents } from "../../platform/use-window-lifecycle";
import { shouldRefreshInspectorForEvent, workspaceInvalidationForEvent } from "./tabs";

const WORKSPACE_REFRESH_DEBOUNCE_MS = 500;

interface WorkspaceRefreshState {
  readonly timer?: ReturnType<typeof setTimeout> | undefined;
  readonly kinds: readonly WorkspaceInvalidationKind[];
  authoritative: boolean;
}

/**
 * Pure reducer used by `useWorkspaceRefresh` and tests: authoritative
 * `workspaceInvalidated` events replace pending kinds, while the legacy
 * fallback stays full-refresh. A mixed batch keeps the authoritative path
 * enabled so we do not regress to broad invalidation on older-daemon overlap.
 */
function workspaceRefreshForEvent(
  event: DaemonEvent,
  sessionId: string,
  current: WorkspaceRefreshState,
): WorkspaceRefreshState | undefined {
  const authoritativeKinds = workspaceInvalidationForEvent(event, sessionId);
  if (authoritativeKinds !== undefined) {
    return {
      ...current,
      kinds: [...new Set([...current.kinds, ...authoritativeKinds])],
      authoritative: true,
    };
  }
  if (!shouldRefreshInspectorForEvent(event, sessionId)) {
    return undefined;
  }
  return current.authoritative ? { ...current } : { ...current, kinds: [], authoritative: false };
}

/**
 * Debounces workspace invalidation for the active session. Authoritative
 * `workspaceInvalidated` events invalidate only the reported query groups;
 * older daemons that do not emit it retain the turn/tool fallback.
 */
export function useWorkspaceRefresh(sessionId: string): void {
  const sessionIdRef = useRef(sessionId);
  const stateRef = useRef<WorkspaceRefreshState>({
    kinds: [],
    authoritative: false,
  });

  const flush = useCallback(() => {
    const timer = stateRef.current.timer;
    if (timer !== undefined) {
      clearTimeout(timer);
    }
    stateRef.current = { ...stateRef.current, timer: undefined };
    const activeSessionId = sessionIdRef.current;
    if (activeSessionId.length === 0) {
      stateRef.current = { kinds: [], authoritative: false };
      return;
    }
    void invalidateSessionWorkspace(
      activeSessionId,
      getActiveClusterId(),
      stateRef.current.authoritative ? stateRef.current.kinds : [],
    );
    stateRef.current = {
      timer: undefined,
      kinds: [],
      authoritative: false,
    };
  }, []);

  const schedule = useCallback(
    (event: DaemonEvent) => {
      const activeSessionId = sessionIdRef.current;
      if (activeSessionId.length === 0) {
        return;
      }
      const next = workspaceRefreshForEvent(event, activeSessionId, stateRef.current);
      if (next === undefined) {
        return;
      }
      stateRef.current = next;
      const timer = stateRef.current.timer;
      if (timer !== undefined) {
        clearTimeout(timer);
      }
      stateRef.current = {
        ...stateRef.current,
        timer: setTimeout(flush, WORKSPACE_REFRESH_DEBOUNCE_MS),
      };
    },
    [flush],
  );

  useEffect(() => {
    sessionIdRef.current = sessionId;
    if (stateRef.current.timer !== undefined) {
      clearTimeout(stateRef.current.timer);
    }
    stateRef.current = {
      timer: undefined,
      kinds: [],
      authoritative: false,
    };
  }, [sessionId]);

  useEffect(
    () => () => {
      if (stateRef.current.timer !== undefined) {
        clearTimeout(stateRef.current.timer);
      }
    },
    [],
  );

  useWindowEvents(schedule, flush);
}
