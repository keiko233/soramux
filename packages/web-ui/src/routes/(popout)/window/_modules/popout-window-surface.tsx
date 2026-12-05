// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentTransport, PtyKind, type Session } from "@soramux/proto-ts";
import { useEffect, useMemo, useRef, type ReactNode } from "react";
import type { DockviewApi, DockviewDidDropEvent } from "dockview-react";
import { useSession } from "../../../../api/sessions";
import { Button } from "../../../../components/ui/button";
import { EmptyState } from "../../../../components/ui/empty-state";
import { DockWorkspace } from "../../../../features/dock/dock-workspace";
import { PopoutManager, type PopoutHostAdapter } from "../../../../features/dock/popout-manager";
import type { DockDragPayload, DockPanelParams } from "../../../../features/dock/dock-types";
import { PtyTerminalPanel } from "../../../../features/terminal/pty-terminal-panel";
import { AcpTranscriptPanel } from "../../../../features/transcript/acp-transcript-panel";
import { m } from "../../../../paraglide/messages.js";
import type { PopoutBridgeState } from "./use-popout-bridge";
import { focusPopoutOpener } from "./use-popout-bridge";
import { createPopoutLayoutStorage } from "./popout-layout";

/**
 * Builder for the pop-out window's own `PopoutManager`. It must share the
 * host's `workspaceId` and use this window's route id so claim messages are
 * addressed back to the right sibling; the pop-out never owns a child window
 * of its own, so `registerChildWithId` and disconnect polling are omitted.
 */
function createPopoutHostAdapter(
  bridge: Pick<PopoutBridgeState, "workspaceId" | "send" | "subscribe">,
  windowId: string,
): PopoutHostAdapter {
  return {
    workspaceId: bridge.workspaceId ?? "workspace",
    windowId,
    send: (targetWindowId, message) => (targetWindowId === windowId ? false : bridge.send(message)),
    subscribe: bridge.subscribe,
    isChildConnected: () => true,
    onDisconnect: () => () => undefined,
  };
}

export function PopoutWindowSurface({
  windowId,
  bridge,
  onDockBack,
}: {
  readonly windowId: string;
  readonly bridge: PopoutBridgeState;
  readonly onDockBack: () => void;
}) {
  const panels = bridge.panels;
  const activeSessionId =
    panels.find((params) => params.followActiveSession === true)?.sessionId ??
    panels[0]?.sessionId ??
    "";
  const session = useSession(activeSessionId.length > 0 ? activeSessionId : undefined);
  const managerRef = useRef<PopoutManager | undefined>(undefined);
  const apiRef = useRef<DockviewApi | undefined>(undefined);
  const bridgeRef = useRef(bridge);
  const initialPanels = bridge.initialPanels;
  const dockSessionId = initialPanels[0]?.sessionId ?? activeSessionId;
  const popoutLayout = useMemo(
    () => createPopoutLayoutStorage(windowId, initialPanels),
    [initialPanels, windowId],
  );

  useEffect(() => {
    bridgeRef.current = bridge;
  }, [bridge]);

  useEffect(() => {
    if (bridge.phase !== "ready") {
      return;
    }
    const current = bridgeRef.current;
    const manager = new PopoutManager({
      host: createPopoutHostAdapter(current, windowId),
      onClaimChanged: (change) => {
        bridgeRef.current.applyPanelChange({
          panelId: change.panelId,
          params: change.params,
          added: change.added,
        });
      },
      pollIntervalMs: 60_000,
    });
    managerRef.current = manager;
    if (apiRef.current !== undefined) {
      manager.attachHostApi(apiRef.current);
    }
    return () => {
      manager.dispose();
      managerRef.current = undefined;
    };
  }, [bridge.phase, windowId]);

  // Dockview panes keep their own params copy: push session retargets into the
  // live panels so a pop-out never remounts an unrelated PTY controller.
  useEffect(() => {
    const api = apiRef.current;
    if (api === undefined || bridge.retargets.length === 0) {
      return;
    }
    for (const retarget of bridge.retargets) {
      const panel = api.getPanel(retarget.panelId);
      const params = panel?.params as DockPanelParams | undefined;
      if (panel === undefined || params === undefined) {
        continue;
      }
      panel.api.updateParameters({
        ...params,
        sessionId: retarget.sessionId,
        followActiveSession: retarget.followActiveSession,
      });
    }
  }, [bridge.retargets]);

  useEffect(() => {
    if (session.data?.title !== undefined && session.data.title.length > 0) {
      document.title = session.data.title;
    }
  }, [session.data?.title]);

  if (bridge.phase === "connecting") {
    return (
      <div className="flex h-screen min-h-0 flex-col bg-background">
        <header className="flex h-10 shrink-0 items-center gap-3 bg-side px-4">
          <span className="flex size-6 items-center justify-center bg-ac text-[11px] font-bold text-ac-ink">
            s
          </span>
          <span className="text-[13px] font-semibold text-foreground">{m.popout_connecting()}</span>
        </header>
        <div className="flex min-h-0 flex-1 items-center justify-center text-xs text-tx3">
          {m.popout_waiting_for_host()}
        </div>
      </div>
    );
  }

  if (bridge.phase === "orphaned") {
    return (
      <div className="flex h-screen min-h-0 flex-col bg-background">
        <main className="flex min-h-0 flex-1 items-center justify-center p-6">
          <EmptyState
            title={m.popout_orphaned_title()}
            description={m.popout_orphaned_description()}
            action={
              <Button
                size="sm"
                onClick={() => {
                  if (!focusPopoutOpener()) {
                    globalThis.location?.assign("/");
                  }
                }}
              >
                {m.popout_return_to_workspace()}
              </Button>
            }
          />
        </main>
      </div>
    );
  }

  if (activeSessionId.length === 0) {
    return (
      <div className="flex h-screen min-h-0 flex-col bg-background">
        <PopoutHeader
          sessionTitle={m.window_title_popout()}
          sessionId=""
          clusterId={bridge.clusterId ?? ""}
          onDockBack={onDockBack}
        />
        <div className="flex min-h-0 flex-1 items-center justify-center">
          <EmptyState
            title={m.popout_no_panels_title()}
            description={m.popout_no_panels_description()}
          />
        </div>
      </div>
    );
  }

  const transcript = (params: DockPanelParams): ReactNode => (
    <PopoutTranscript sessionId={params.sessionId} />
  );

  return (
    <div className="flex h-screen min-h-0 flex-col overflow-hidden bg-background">
      <PopoutHeader
        sessionTitle={session.data?.title || activeSessionId}
        sessionId={activeSessionId}
        clusterId={bridge.clusterId ?? ""}
        onDockBack={onDockBack}
      />
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
        <DockWorkspace
          sessionId={dockSessionId}
          transcript={transcript}
          storageAdapter={popoutLayout.storage}
          initialPresetId={popoutLayout.presetId}
          workspaceId={bridge.workspaceId ?? "workspace"}
          windowId={windowId}
          initialPanels={initialPanels}
          onExternalDrop={(payload: DockDragPayload, event: DockviewDidDropEvent) => {
            const api = apiRef.current;
            if (api === undefined) {
              return;
            }
            managerRef.current?.handleExternalDrop(api, payload, event);
          }}
          onReady={(api) => {
            apiRef.current = api;
            managerRef.current?.attachHostApi(api);
          }}
        />
      </div>
    </div>
  );
}

function PopoutTranscript({ sessionId }: { readonly sessionId: string }) {
  const session = useSession(sessionId);
  if (session.data === undefined) {
    return (
      <div className="flex h-full min-h-0 w-full flex-1 items-center justify-center p-6 text-xs text-tx3">
        {m.popout_loading_session()}
      </div>
    );
  }
  return <SessionBody session={session.data} />;
}

function SessionBody({ session }: { readonly session: Session }) {
  return (
    <div className="flex h-full min-h-0 w-full min-w-0 flex-1 flex-col overflow-hidden">
      {session.transport === AgentTransport.PTY ? (
        <PtyTerminalPanel session={session} ptyKind={PtyKind.AGENT} />
      ) : session.transport === AgentTransport.TERMINAL ? (
        <PtyTerminalPanel session={session} ptyKind={PtyKind.TERMINAL} />
      ) : (
        <AcpTranscriptPanel session={session} />
      )}
    </div>
  );
}

function PopoutHeader({
  sessionTitle,
  sessionId,
  clusterId,
  onDockBack,
}: {
  readonly sessionTitle: string;
  readonly sessionId: string;
  readonly clusterId: string;
  readonly onDockBack: () => void;
}) {
  return (
    <header className="flex h-10 shrink-0 items-center gap-3 bg-side px-4">
      <span className="flex size-6 shrink-0 items-center justify-center bg-ac text-[11px] font-bold text-ac-ink">
        s
      </span>
      <div className="flex min-w-0 flex-1 items-center gap-2">
        <span className="min-w-0 truncate text-[13px] font-semibold text-foreground">
          {sessionTitle}
        </span>
        {sessionId.length > 0 ? (
          <span className="shrink-0 bg-s3 px-1.5 py-0.5 font-mono text-[10px] text-tx2">
            {sessionId}
          </span>
        ) : null}
        {clusterId.length > 0 ? (
          <span className="shrink-0 text-[10px] text-tx3">{clusterId}</span>
        ) : null}
      </div>
      <Button variant="ghost" size="sm" onClick={onDockBack}>
        {m.popout_dock_back()}
      </Button>
    </header>
  );
}
