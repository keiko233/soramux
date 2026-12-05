// SPDX-License-Identifier: AGPL-3.0-or-later

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { setBearerToken } from "../../../../api/transport";
import type { DockPanelParams } from "../../../../features/dock/dock-types";
import {
  connectWindowBridgeClient,
  getWindowBridgeClient,
  type WindowBridgeClient,
} from "../../../../platform/window-bridge";
import {
  isWindowBridgeMessage,
  type WindowBridgeMessage,
} from "../../../../platform/window-bridge-protocol";

type PopoutBridgePhase = "connecting" | "ready" | "orphaned";

interface PopoutRetarget {
  readonly panelId: string;
  readonly sessionId: string;
  readonly followActiveSession: boolean;
}

export interface PopoutBridgeState {
  readonly phase: PopoutBridgePhase;
  readonly workspaceId: string | undefined;
  readonly clusterId: string | undefined;
  readonly locale: string | undefined;
  readonly panels: readonly DockPanelParams[];
  /** Panel descriptors from the first `panel:mount`; used for initial layout only. */
  readonly initialPanels: readonly DockPanelParams[];
  readonly retargets: readonly PopoutRetarget[];
  readonly send: (message: WindowBridgeMessage) => boolean;
  readonly subscribe: (
    listener: (windowId: string, message: WindowBridgeMessage) => void,
  ) => () => void;
  readonly applyPanelChange: (change: {
    readonly panelId: string;
    readonly params: DockPanelParams;
    readonly added: boolean;
  }) => void;
}

/**
 * Connects the pop-out route to `window.opener` using the route-assigned
 * `windowId`. `bridge:init` delivers the bearer token in memory (never a URL
 * fragment) and `panel:mount` supplies the initial dock panels. The bridge
 * client is owned by `useWindowLifecycle()`; this hook only subscribes so
 * unmounting the route never tears down the host handshake.
 */
export function usePopoutBridge(windowId: string): PopoutBridgeState {
  const clientRef = useRef<WindowBridgeClient | undefined>(undefined);
  const [phase, setPhase] = useState<PopoutBridgePhase>(() =>
    hasOpenerWindow() ? "connecting" : "orphaned",
  );
  const [workspaceId, setWorkspaceId] = useState<string | undefined>(undefined);
  const [clusterId, setClusterId] = useState<string | undefined>(undefined);
  const [locale, setLocale] = useState<string | undefined>(undefined);
  const [panels, setPanels] = useState<readonly DockPanelParams[]>([]);
  const [initialPanels, setInitialPanels] = useState<readonly DockPanelParams[]>([]);
  const [retargets, setRetargets] = useState<readonly PopoutRetarget[]>([]);

  useEffect(() => {
    if (!hasOpenerWindow()) {
      return;
    }
    connectWindowBridgeClient(windowId, "popout");
    const client = getWindowBridgeClient();
    if (client === undefined) {
      return;
    }
    clientRef.current = client;

    const adoptIdentity = () => {
      setWorkspaceId(client.workspaceId);
      setClusterId(client.clusterId);
      setLocale(client.locale);
      if (client.connected) {
        setPhase("ready");
      }
    };
    const unsubscribeMessages = client.subscribe((message) => {
      if (message.type === "panel:mount") {
        setPanels(message.panels as readonly DockPanelParams[]);
        setInitialPanels((current) =>
          current.length > 0 ? current : (message.panels as readonly DockPanelParams[]),
        );
        adoptIdentity();
      } else if (message.type === "panel:retarget-session") {
        setPanels((current) =>
          current.map((panel) =>
            panelIdOf(panel) === message.panelId
              ? {
                  ...panel,
                  sessionId: message.sessionId,
                  followActiveSession: message.followActiveSession,
                }
              : panel,
          ),
        );
        setRetargets((current) => [
          ...current.filter((entry) => entry.panelId !== message.panelId),
          {
            panelId: message.panelId,
            sessionId: message.sessionId,
            followActiveSession: message.followActiveSession,
          },
        ]);
      } else if (message.type === "auth:token-updated") {
        setBearerToken(message.token);
      } else if (isWindowBridgeMessage(message) && message.type === "window:close") {
        globalThis.window?.close();
      }
    });
    const unsubscribeAuth = client.onAuthToken((token) => {
      setBearerToken(token);
      adoptIdentity();
    });
    if (client.connected) {
      adoptIdentity();
    }

    const watchOpener = setInterval(() => {
      if (
        typeof globalThis.window === "undefined" ||
        globalThis.window.opener === null ||
        globalThis.window.opener.closed
      ) {
        setPhase("orphaned");
      }
    }, 500);

    return () => {
      clearInterval(watchOpener);
      unsubscribeAuth();
      unsubscribeMessages();
      // The shared client lives for the whole window lifecycle; closing it
      // here would abort the handshake before the panel mount arrives.
      clientRef.current = undefined;
    };
  }, [windowId]);

  // A child that never hears `bridge:init` is standalone/orphaned; surface
  // that instead of spinning forever on the loading frame.
  useEffect(() => {
    if (phase !== "connecting") {
      return;
    }
    const timeout = setTimeout(() => {
      setPhase((current) => (current === "connecting" ? "orphaned" : current));
    }, 4_000);
    return () => {
      clearTimeout(timeout);
    };
  }, [phase]);

  const send = useCallback(
    (message: WindowBridgeMessage) => clientRef.current?.send(message) ?? false,
    [],
  );
  const subscribe = useCallback(
    (listener: (windowId: string, message: WindowBridgeMessage) => void) => {
      const client = clientRef.current;
      if (client === undefined) {
        return () => undefined;
      }
      return client.subscribe((message) => {
        listener(client.hostWindowId ?? "host", message);
      });
    },
    [],
  );
  const applyPanelChange = useCallback(
    (change: {
      readonly panelId: string;
      readonly params: DockPanelParams;
      readonly added: boolean;
    }) => {
      setPanels((current) =>
        change.added
          ? current.some((panel) => panelIdOf(panel) === change.panelId)
            ? current
            : [...current, change.params]
          : current.filter((panel) => panelIdOf(panel) !== change.panelId),
      );
    },
    [],
  );

  return useMemo(
    () => ({
      phase,
      workspaceId,
      clusterId,
      locale,
      panels,
      initialPanels,
      retargets,
      send,
      subscribe,
      applyPanelChange,
    }),
    [
      applyPanelChange,
      clusterId,
      initialPanels,
      locale,
      panels,
      phase,
      retargets,
      send,
      subscribe,
      workspaceId,
    ],
  );
}

function panelIdOf(panel: DockPanelParams): string {
  return `${panel.kind}:${panel.instanceId}`;
}

function hasOpenerWindow(): boolean {
  return (
    typeof globalThis.window !== "undefined" &&
    globalThis.window.opener !== null &&
    globalThis.window.opener !== globalThis.window
  );
}

/** Returns the opener window so the orphan action can focus the workspace. */
export function focusPopoutOpener(): boolean {
  if (typeof globalThis.window === "undefined" || globalThis.window.opener === null) {
    return false;
  }
  const opener: unknown = globalThis.window.opener;
  if (
    typeof opener === "object" &&
    opener !== null &&
    "focus" in opener &&
    typeof (opener as { focus: unknown }).focus === "function"
  ) {
    (opener as Window).focus();
    return true;
  }
  return false;
}
