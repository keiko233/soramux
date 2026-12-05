// SPDX-License-Identifier: AGPL-3.0-or-later

import { useNavigate } from "@tanstack/react-router";
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { getActiveClusterId } from "../api/cluster-selection";
import { readBearerToken } from "../api/transport";
import { WindowDialog } from "./window-dialog";
import {
  connectWindowBridgeClient,
  getWindowBridgeClient,
  getWindowBridgeHost,
} from "./window-bridge";
import { getWindowBus } from "./window-bus";
import { getActiveLocale } from "./locale";
import {
  resolveWindowTarget,
  WINDOW_DESCRIPTORS,
  type OpenWindowRequest,
  type ResolvedWindowTarget,
  type WindowKind,
} from "./window-spec";

interface WindowHostContextValue {
  readonly currentWindow: WindowKind;
  readonly isEmbedded: boolean;
  readonly openWindow: (request: OpenWindowRequest) => void;
  readonly closeCurrentWindow: () => void;
}

const WindowHostContext = createContext<WindowHostContextValue | undefined>(undefined);

function detectEmbedded(): boolean {
  try {
    return (
      typeof globalThis.window !== "undefined" && globalThis.window.self !== globalThis.window.top
    );
  } catch {
    return true;
  }
}

function postCloseToParent(kind: WindowKind): void {
  if (typeof globalThis.window === "undefined" || typeof globalThis.location === "undefined") {
    return;
  }
  const bus = getWindowBus();
  bus.publish({ type: "window:close", kind, sourceId: bus.sourceId });
  if (globalThis.window.parent !== globalThis.window) {
    globalThis.window.parent.postMessage(
      { type: "soramux:window-close", kind },
      globalThis.location.origin,
    );
  }
}

function isWindowCloseMessage(data: unknown, kind: WindowKind): boolean {
  return (
    typeof data === "object" &&
    data !== null &&
    "type" in data &&
    "kind" in data &&
    (data as { type: unknown }).type === "soramux:window-close" &&
    (data as { kind: unknown }).kind === kind
  );
}

interface WindowHostProviderProps {
  readonly currentWindow: WindowKind;
  readonly children: ReactNode;
}

export function WindowHostProvider({ currentWindow, children }: WindowHostProviderProps) {
  const navigate = useNavigate();
  const [activeTarget, setActiveTarget] = useState<ResolvedWindowTarget | undefined>(undefined);
  const isEmbedded = useMemo(() => detectEmbedded(), []);
  const bridgeWindowId = useMemo(
    () => (isEmbedded ? getWindowBridgeClient()?.windowId : undefined),
    [isEmbedded],
  );
  const bridgeHost = useMemo(() => {
    if (isEmbedded) {
      return undefined;
    }
    return getWindowBridgeHost({
      workspaceId: `workspace-${currentWindow}`,
      windowId: bridgeWindowId ?? `window-${currentWindow}`,
      clusterId: getActiveClusterId(),
      locale: getActiveLocale(),
      readAuthToken: readBearerToken,
    });
  }, [bridgeWindowId, currentWindow, isEmbedded]);

  useEffect(() => {
    if (!isEmbedded) {
      return;
    }
    connectWindowBridgeClient(bridgeWindowId ?? `window-${currentWindow}`, "iframe");
  }, [bridgeWindowId, currentWindow, isEmbedded]);

  useLayoutEffect(() => {
    if (bridgeHost === undefined) {
      return;
    }
    const unsubscribe = bridgeHost.subscribe((childWindowId, message) => {
      if (message.type === "panel:dock-back" || message.type === "panel:closed") {
        setActiveTarget(undefined);
      } else if (message.type === "window:close") {
        bridgeHost.unregisterChild(childWindowId);
      }
    });
    return unsubscribe;
  }, [bridgeHost]);

  useEffect(() => {
    if (bridgeHost === undefined) {
      return undefined;
    }
    return () => {
      bridgeHost.dispose();
    };
  }, [bridgeHost]);

  const openWindow = useCallback(
    (request: OpenWindowRequest) => {
      if (isEmbedded || currentWindow !== "main") {
        // Inside a child window, stay within the current window's router.
        void navigate({ to: request.path ?? "/settings" });
        return;
      }
      setActiveTarget(resolveWindowTarget(request));
    },
    [currentWindow, isEmbedded, navigate],
  );

  const closeCurrentWindow = useCallback(() => {
    if (isEmbedded) {
      postCloseToParent(currentWindow);
      return;
    }
    if (currentWindow === "main") {
      setActiveTarget(undefined);
      return;
    }
    void navigate({ to: "/" });
  }, [currentWindow, isEmbedded, navigate]);

  useEffect(() => {
    if (currentWindow !== "main") {
      return;
    }
    const bus = getWindowBus();
    const unsubscribeBus = bus.subscribe((message) => {
      if (message.type === "window:close" && activeTarget?.kind === message.kind) {
        setActiveTarget(undefined);
      }
    });
    const onMessage = (event: MessageEvent<unknown>) => {
      if (
        typeof globalThis.location !== "undefined" &&
        event.origin !== globalThis.location.origin
      ) {
        return;
      }
      if (activeTarget !== undefined && isWindowCloseMessage(event.data, activeTarget.kind)) {
        setActiveTarget(undefined);
      }
    };
    globalThis.window?.addEventListener("message", onMessage);
    return () => {
      unsubscribeBus();
      globalThis.window?.removeEventListener("message", onMessage);
    };
  }, [activeTarget, currentWindow]);

  useEffect(() => {
    if (!isEmbedded || WINDOW_DESCRIPTORS[currentWindow].presentation !== "dialog") {
      return;
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) {
        return;
      }
      // Respect nested popovers/dialogs inside the child window if any are open.
      if (document.querySelector('[role="dialog"]') !== null) {
        return;
      }
      closeCurrentWindow();
    };
    globalThis.window?.addEventListener("keydown", onKeyDown);
    return () => {
      globalThis.window?.removeEventListener("keydown", onKeyDown);
    };
  }, [closeCurrentWindow, currentWindow, isEmbedded]);

  const value = useMemo<WindowHostContextValue>(
    () => ({ currentWindow, isEmbedded, openWindow, closeCurrentWindow }),
    [closeCurrentWindow, currentWindow, isEmbedded, openWindow],
  );

  return (
    <WindowHostContext.Provider value={value}>
      {children}
      {currentWindow === "main" ? (
        <WindowDialog target={activeTarget} onClose={() => setActiveTarget(undefined)} />
      ) : null}
    </WindowHostContext.Provider>
  );
}

export function useWindowHost(): WindowHostContextValue {
  const value = useContext(WindowHostContext);
  if (value === undefined) {
    throw new Error("useWindowHost must be used within WindowHostProvider");
  }
  return value;
}
