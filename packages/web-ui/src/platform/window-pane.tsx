// SPDX-License-Identifier: AGPL-3.0-or-later

import { useEffect, useMemo, useRef, useState } from "react";
import { cn } from "../components/ui/cn";
import { m } from "../paraglide/messages.js";
import { useLocale } from "./locale";
import {
  getWindowBus,
  isDirectedWindowMessage,
  isWindowBusEnvelope,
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
 * The iframe stays mounted across internal tab navigations and updates its
 * `src` only when `sessionId` changes. Cross-window messages flow through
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

  // Deliberately refresh the resolved iframe target only when `sessionId`
  // changes so tab transitions never reload or unmount the iframe.
  const [paneState, setPaneState] = useState<WindowPaneState>(() =>
    nextPaneState(undefined, sessionId, initialTab),
  );
  if (paneState.sessionId !== sessionId) {
    setPaneState(nextPaneState(paneState, sessionId, initialTab));
  }
  const { target } = paneState;
  const frameSrc = useMemo(() => buildWebWindowUrl(target.path), [target.path]);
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
        className="h-full w-full border-0 bg-sidebar"
        onLoad={() => setLoadedSrc(frameSrc)}
      />
    </div>
  );
}
