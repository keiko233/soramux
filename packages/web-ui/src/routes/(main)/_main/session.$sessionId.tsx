// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import type { DockviewApi, DockviewDidDropEvent } from "dockview-react";
import { useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { describeConnectError } from "../../../api/errors";
import { useSendPrompt, useSession } from "../../../api/sessions";
import { createDaemonWorkspaceLayoutStorage } from "../../../api/workspace-layouts";
import { DockWorkspace } from "../../../features/dock/dock-workspace";
import { dockPanelTitle } from "../../../features/dock/dock-panel-registry";
import { buildPanelParams } from "../../../features/dock/dock-presets";
import { PopoutManager } from "../../../features/dock/popout-manager";
import {
  dockPanelId,
  type DockDragPayload,
  type DockPanelKind,
  type DockPanelParams,
  type WorkspaceLayoutStorage,
} from "../../../features/dock/dock-types";
import {
  SessionPromptProvider,
  type SessionPromptDispatch,
} from "../../../features/inspector/session-prompt-bridge";
import { useWorkspaceRefresh } from "../../../features/inspector/use-workspace-refresh";
import { m } from "../../../paraglide/messages.js";
import { MainShell } from "./_modules/main-shell";
import { MissingSessionState, SessionBody, SessionHeader } from "./_modules/session-view";
import { useNewSession } from "./_modules/use-session-navigation";
import { useSessionInspector } from "./_modules/use-session-inspector";

export const Route = createFileRoute("/(main)/_main/session/$sessionId")({
  component: SessionPage,
});

function SessionPage() {
  const { sessionId } = Route.useParams();
  const session = useSession(sessionId);
  const newSession = useNewSession();
  const inspector = useSessionInspector();
  const sendPrompt = useSendPrompt();
  const queryClient = useQueryClient();
  const dockApiRef = useRef<DockviewApi | undefined>(undefined);
  const [dockReady, setDockReady] = useState(false);
  const [storageRevision, setStorageRevision] = useState(0);
  const storage = useMemo(
    () =>
      createDaemonWorkspaceLayoutStorage({
        queryClient,
        onSyncError: (error) => {
          console.warn("workspace preset sync failed", describeConnectError(error));
        },
      }),
    [queryClient],
  );

  useEffect(() => {
    const unsubscribe = storage.subscribe(() => {
      setStorageRevision((revision) => revision + 1);
    });
    return () => {
      unsubscribe();
      storage.dispose();
    };
  }, [storage]);

  const liveStorage = useMemo<WorkspaceLayoutStorage>(
    () => ({
      loadPresets: () => storage.loadPresets(),
      savePreset: (preset) => storage.savePreset(preset),
      deletePreset: (presetId) => storage.deletePreset(presetId),
      loadActivePresetId: () => storage.loadActivePresetId(),
      setActivePresetId: (presetId) => storage.setActivePresetId(presetId),
    }),
    // A daemon/cross-window change gives `DockWorkspace` a fresh adapter
    // identity and reloads presets without remounting the live grid.
    [storage],
  );

  const revisionedStorage = useMemo<WorkspaceLayoutStorage>(
    () => ({
      ...liveStorage,
      loadPresets: async () => {
        // The mirror is already written before `storage.subscribe()` fires;
        // this revision read just forces DockWorkspace to see a new adapter
        // identity and reread presets without remounting the grid.
        await Promise.resolve(storageRevision);
        return liveStorage.loadPresets();
      },
    }),
    [liveStorage, storageRevision],
  );

  useEffect(() => {
    const api = dockApiRef.current;
    if (!dockReady || api === undefined) {
      return;
    }
    let cancelled = false;
    let rafId: number | undefined;
    const syncTranscriptMaximized = () => {
      if (cancelled) {
        return;
      }
      if (!inspector.inspectorOpen) {
        if (!api.hasMaximizedGroup()) {
          const transcript = api.getPanel(dockPanelId("transcript", "transcript"));
          if (transcript !== undefined && transcript.group.api.location.type === "grid") {
            try {
              transcript.api.maximize();
            } catch {
              // Group may still be detaching or mid-transition; next layout event will settle it.
            }
          }
        }
        return;
      }
      if (api.hasMaximizedGroup()) {
        api.exitMaximizedGroup();
      }
    };
    const scheduleSync = () => {
      if (rafId !== undefined) {
        cancelAnimationFrame(rafId);
      }
      rafId = requestAnimationFrame(() => {
        rafId = undefined;
        syncTranscriptMaximized();
      });
    };
    scheduleSync();
    // Never call `maximize()` synchronously inside `onDidAddPanel` — dockview fires
    // `onDidAddPanel` mid-`fromJSON` before groups attach to the grid, which throws
    // `Error: Invalid grid element`. Defer until after `onDidLayoutFromJSON` settles.
    const disposable = api.onDidLayoutFromJSON(scheduleSync);
    return () => {
      cancelled = true;
      if (rafId !== undefined) {
        cancelAnimationFrame(rafId);
      }
      disposable.dispose();
    };
  }, [dockReady, inspector.inspectorOpen]);

  useWorkspaceRefresh(sessionId);

  const openPanel = useCallback(
    (kind: DockPanelKind) => {
      const api = dockApiRef.current;
      if (api === undefined) {
        return;
      }
      if (!inspector.inspectorOpen) {
        inspector.toggleInspector();
      }
      const existing = api.getPanel(dockPanelId(kind, kind));
      if (existing !== undefined) {
        existing.api.setActive();
        return;
      }
      api.addPanel({
        id: dockPanelId(kind, kind),
        component: kind,
        title: dockPanelTitle(kind),
        params: buildPanelParams(kind, sessionId),
        ...(kind === "terminal" || kind === "transcript" ? { renderer: "always" as const } : {}),
      });
    },
    [inspector, sessionId],
  );

  const dispatchPrompt = useCallback<SessionPromptDispatch>(
    (targetSessionId, text) => {
      sendPrompt.mutate(
        { sessionId: targetSessionId, text },
        {
          onError: (error) => {
            console.warn("send prompt failed", describeConnectError(error));
          },
        },
      );
      return true;
    },
    [sendPrompt],
  );
  const [popoutManager] = useState(() => new PopoutManager());

  useEffect(() => {
    popoutManager.setOnPromptMessage(({ sessionId: targetSessionId, text }) => {
      dispatchPrompt(targetSessionId, text);
    });
  }, [dispatchPrompt, popoutManager]);

  useEffect(() => () => popoutManager.dispose(), [popoutManager]);

  useEffect(() => {
    popoutManager.retargetSession(sessionId);
  }, [popoutManager, sessionId]);

  const handleReady = useCallback(
    (api: DockviewApi) => {
      dockApiRef.current = api;
      popoutManager.attachHostApi(api);
      setDockReady(true);
    },
    [popoutManager],
  );

  const handlePopoutPanel = useCallback(
    (panelId: string) => {
      const api = dockApiRef.current;
      if (api !== undefined) {
        popoutManager.popoutPanel(api, panelId);
      }
    },
    [popoutManager],
  );

  const handlePopoutGroup = useCallback(
    (groupId: string) => {
      const api = dockApiRef.current;
      if (api !== undefined) {
        popoutManager.popoutGroup(api, groupId);
      }
    },
    [popoutManager],
  );

  const handleExternalDrop = useCallback(
    (payload: DockDragPayload, event: DockviewDidDropEvent) => {
      const api = dockApiRef.current;
      if (api !== undefined) {
        popoutManager.handleExternalDrop(api, payload, event);
      }
    },
    [popoutManager],
  );

  const transcriptFactory = useCallback(
    (_params: DockPanelParams) => {
      if (session.data === undefined) {
        return session.isError ? (
          <MissingSessionState error={session.error} />
        ) : (
          <div className="flex min-h-0 flex-1 items-center justify-center text-sm text-muted-foreground">
            {m.session_loading()}
          </div>
        );
      }
      return <SessionBody session={session.data} />;
    },
    [session.data, session.error, session.isError],
  );

  return (
    <MainShell selectedSessionId={sessionId} onNewSession={newSession}>
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden bg-background">
        {session.data === undefined ? null : (
          <SessionHeader
            session={session.data}
            inspectorOpen={inspector.inspectorOpen}
            onToggleInspector={inspector.toggleInspector}
            onOpenPanel={openPanel}
            onNewSession={newSession}
          />
        )}
        <SessionPromptProvider dispatch={dispatchPrompt}>
          <DockWorkspace
            sessionId={sessionId}
            storageAdapter={revisionedStorage}
            transcript={transcriptFactory}
            workspaceId={popoutManager.workspaceId}
            windowId={popoutManager.windowId}
            onPopoutPanel={handlePopoutPanel}
            onPopoutGroup={handlePopoutGroup}
            onExternalDrop={handleExternalDrop}
            onReady={handleReady}
            className="min-h-0 flex-1"
          />
        </SessionPromptProvider>
      </div>
    </MainShell>
  );
}
