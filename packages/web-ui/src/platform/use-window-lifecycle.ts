// SPDX-License-Identifier: AGPL-3.0-or-later

import { useEffect, useRef } from "react";
import { getActiveClusterId, switchActiveCluster } from "../api/cluster-selection";
import { EventStreamManager, type EventListener, type ResyncListener } from "../api/event-stream";
import {
  invalidateClusterScope,
  queryClient,
  type QueryInvalidationScope,
} from "../api/query-client";
import { getClusterTransport } from "../api/transport";
import { applyLocaleLocally, LOCALE_STORAGE_KEY } from "./locale";
import { getWindowBus, postToParentWindow } from "./window-bus";

const windowEventListeners = new Set<EventListener>();
const windowResyncListeners = new Set<ResyncListener>();

/**
 * Manages one independent window's daemon event stream and cross-window state
 * synchronization. Each window route group (`(main)`, `(settings)`, `(inspector)`)
 * mounts this in its layout route so opening/closing a window owns its full lifecycle.
 */
export function useWindowLifecycle(): void {
  useEffect(() => {
    const stream = new EventStreamManager(getClusterTransport, queryClient);
    const unsubscribeEvents = stream.subscribe((event) => {
      for (const listener of windowEventListeners) {
        listener(event);
      }
    });
    const unsubscribeResync = stream.onResync(() => {
      for (const listener of windowResyncListeners) {
        listener();
      }
    });
    stream.start();

    const bus = getWindowBus();
    const unsubscribeBus = bus.subscribe((message) => {
      if (message.type === "cluster:changed") {
        switchActiveCluster(queryClient, message.clusterId);
      } else if (message.type === "queries:invalidate") {
        void invalidateClusterScope(queryClient, message.clusterId, message.scope);
      } else if (message.type === "locale:changed") {
        applyLocaleLocally(message.locale);
      }
    });

    const onStorage = (event: StorageEvent) => {
      if (event.key === LOCALE_STORAGE_KEY && event.newValue !== null) {
        applyLocaleLocally(event.newValue);
      }
    };
    globalThis.window?.addEventListener("storage", onStorage);

    return () => {
      globalThis.window?.removeEventListener("storage", onStorage);
      unsubscribeBus();
      unsubscribeEvents();
      unsubscribeResync();
      stream.stop();
    };
  }, []);
}

/**
 * Subscribes to live daemon events (and optional resync notifications) delivered
 * by the current window's own `EventStreamManager`.
 */
export function useWindowEvents(listener: EventListener, onResync?: ResyncListener): void {
  const listenerRef = useRef(listener);
  const resyncRef = useRef(onResync);

  useEffect(() => {
    listenerRef.current = listener;
    resyncRef.current = onResync;
  }, [listener, onResync]);

  useEffect(() => {
    const wrappedEvent: EventListener = (event) => {
      listenerRef.current(event);
    };
    const wrappedResync: ResyncListener = () => {
      resyncRef.current?.();
    };
    windowEventListeners.add(wrappedEvent);
    windowResyncListeners.add(wrappedResync);
    return () => {
      windowEventListeners.delete(wrappedEvent);
      windowResyncListeners.delete(wrappedResync);
    };
  }, []);
}

export function switchClusterAcrossWindows(clusterId: string): boolean {
  const changed = switchActiveCluster(queryClient, clusterId);
  if (changed) {
    const bus = getWindowBus();
    bus.publish({
      type: "cluster:changed",
      clusterId: getActiveClusterId(),
      sourceId: bus.sourceId,
    });
  }
  return changed;
}

export function invalidateAcrossWindows(scope: QueryInvalidationScope): void {
  const clusterId = getActiveClusterId();
  void invalidateClusterScope(queryClient, clusterId, scope);
  const bus = getWindowBus();
  bus.publish({
    type: "queries:invalidate",
    scope,
    clusterId,
    sourceId: bus.sourceId,
  });
}

/**
 * Posts a prompt action from an embedded inspector window point-to-point to its
 * hosting window, where the session view dispatches `SendPrompt`. Deliberately
 * not broadcast over `WindowBus`: other tabs showing the same session must not
 * send the prompt a second time. Returns false when there is no host window.
 */
export function postInspectorPrompt(sessionId: string, text: string): boolean {
  const trimmedSessionId = sessionId.trim();
  const trimmedText = text.trim();
  if (trimmedSessionId.length === 0 || trimmedText.length === 0) {
    return false;
  }
  const bus = getWindowBus();
  return postToParentWindow({
    type: "inspector:send-prompt",
    sessionId: trimmedSessionId,
    text: trimmedText,
    clusterId: getActiveClusterId(),
    sourceId: bus.sourceId,
  });
}
