// SPDX-License-Identifier: AGPL-3.0-or-later

import { useEffect, useMemo, useRef, useState } from "react";
import { cn } from "../components/ui/cn";
import { m } from "../paraglide/messages.js";
import { useLocale } from "./locale";
import { getWindowBridgeHost } from "./window-bridge";
import {
  getWindowBus,
  isDirectedWindowMessage,
  isWindowBusEnvelope,
  postToChildWindow,
  type WindowBusMessage,
} from "./window-bus";
import {
  buildWebWindowUrl,
  DEFAULT_INSPECTOR_TAB,
  resolveInspectorTarget,
  type EmbeddedPaneTarget,
  type InspectorTab,
} from "./window-spec";

export interface WindowPaneState {
  readonly sessionId: string;
  readonly target: EmbeddedPaneTarget;
}

/**
 * Pure state transition for `WindowPane`: returns the existing target
 * unchanged when `sessionId` matches so tab transitions never reload the
 * embedded iframe, and resolves a fresh target only when `sessionId` changes.
 */
export function nextPaneState(
  current: WindowPaneState | undefined,
  sessionId: string,
  initialTab: InspectorTab = DEFAULT_INSPECTOR_TAB,
): WindowPaneState {
  if (current !== undefined && current.sessionId === sessionId) {
    return current;
  }
  return {
    sessionId,
    target: resolveInspectorTarget(sessionId, initialTab),
  };
}

export interface WindowPaneProps {
  readonly kind: "inspector";
  readonly sessionId: string;
  readonly initialTab?: InspectorTab;
  readonly title?: string;
  readonly className?: string;
  readonly onMessage?: (message: WindowBusMessage) => void;
}

/**
 * Web-only embedded child window host (ADR 0007 "pane" presentation):
 * renders a same-origin iframe filling its container so the child window owns
 * its own TanStack Router, QueryClient, and EventStreamManager lifecycle.
 *
 * The iframe is loaded once: its `src` is frozen to the first `sessionId`.
 * When `sessionId` changes later the host sends a directed
 * `inspector:navigate` message and the child router navigates in place, so the
 * bundle, router, QueryClient and event stream are never re-booted. Cross-window
 * messages flow through
 * `WindowBus` (including a same-origin `postMessage` fallback when
 * `BroadcastChannel` is unavailable).
 */
export function WindowPane({
  kind: _kind,
  sessionId,
  initialTab = DEFAULT_INSPECTOR_TAB,
  title,
  className,
  onMessage,
}: WindowPaneProps) {
  useLocale();
  const iframeRef = useRef<HTMLIFrameElement>(null);
  const onMessageRef = useRef(onMessage);

  useEffect(() => {
    onMessageRef.current = onMessage;
  }, [onMessage]);

  // The iframe `src` is frozen to the session it was first mounted with;
  // later session changes are delivered as `inspector:navigate` messages.
  const [paneState] = useState<WindowPaneState>(() =>
    nextPaneState(undefined, sessionId, initialTab),
  );
  const { target } = paneState;
  const frameSrc = useMemo(() => buildWebWindowUrl(target.path), [target.path]);
  const sessionIdRef = useRef(sessionId);
  const childReadyRef = useRef(false);
  const bridgeWindowId = `inspector-${target.sessionId}`;

  const registerFrame = () => {
    const frame = iframeRef.current;
    const bridgeHost = getWindowBridgeHost();
    const contentWindow = frame?.contentWindow;
    if (contentWindow !== null && contentWindow !== undefined) {
      bridgeHost.registerChildWithId(contentWindow, "iframe", bridgeWindowId);
    }
  };

  useEffect(() => {
    const bridgeHost = getWindowBridgeHost();
    const unsubscribe = bridgeHost.subscribe((childWindowId, message) => {
      if (childWindowId !== bridgeWindowId || message.type !== "panel:send-prompt") {
        return;
      }
      onMessageRef.current?.({
        type: "inspector:send-prompt",
        sessionId: message.sessionId,
        text: message.text,
        clusterId: message.clusterId,
        sourceId: getWindowBus().sourceId,
      });
    });
    return () => {
      unsubscribe();
      bridgeHost.unregisterChild(bridgeWindowId);
    };
  }, [bridgeWindowId]);

  useEffect(() => {
    sessionIdRef.current = sessionId;
    if (childReadyRef.current) {
      postToChildWindow(iframeRef.current?.contentWindow, {
        type: "inspector:navigate",
        sessionId,
        sourceId: getWindowBus().sourceId,
      });
    }
  }, [sessionId]);

  const [loadedSrc, setLoadedSrc] = useState<string | undefined>(undefined);
  const loaded = loadedSrc === frameSrc;

  useEffect(() => {
    const bus = getWindowBus();
    const unsubscribeBus = bus.subscribe((message) => {
      // Directed commands are only honoured from this pane's own iframe below.
      if (!isDirectedWindowMessage(message)) {
        onMessageRef.current?.(message);
      }
    });

    const onWindowMessage = (event: MessageEvent<unknown>) => {
      if (
        typeof globalThis.location !== "undefined" &&
        event.origin !== globalThis.location.origin
      ) {
        return;
      }
      if (iframeRef.current === null || event.source !== iframeRef.current.contentWindow) {
        return;
      }
      if (!isWindowBusEnvelope(event.data)) {
        return;
      }
      const message = event.data.message;
      if (message.type === "inspector:ready") {
        // The child router is listening: sync it to the latest session in case
        // the host switched sessions while the frame was still booting.
        childReadyRef.current = true;
        postToChildWindow(iframeRef.current?.contentWindow, {
          type: "inspector:navigate",
          sessionId: sessionIdRef.current,
          sourceId: bus.sourceId,
        });
        return;
      }
      if (isDirectedWindowMessage(message)) {
        onMessageRef.current?.(message);
        return;
      }
      bus.receiveExternal(message);
    };

    globalThis.window?.addEventListener("message", onWindowMessage);
    return () => {
      unsubscribeBus();
      globalThis.window?.removeEventListener("message", onWindowMessage);
    };
  }, []);

  return (
    <div
      className={cn(
        "relative flex h-full min-h-0 w-full flex-col overflow-hidden bg-sidebar",
        className,
      )}
    >
      {!loaded ? (
        <div className="pointer-events-none absolute inset-0 z-10 flex items-center justify-center bg-sidebar text-xs text-muted-foreground">
          {m.window_loading_inspector()}
        </div>
      ) : null}
      {/* oxlint-disable-next-line react/iframe-missing-sandbox -- trusted same-origin app route */}
      <iframe
        ref={iframeRef}
        title={title ?? target.title}
        src={frameSrc}
        className="block h-full w-full flex-1 border-0 bg-sidebar"
        onLoad={() => {
          registerFrame();
          setLoadedSrc(frameSrc);
        }}
      />
    </div>
  );
}
