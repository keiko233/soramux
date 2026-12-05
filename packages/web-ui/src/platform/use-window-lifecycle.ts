// SPDX-License-Identifier: AGPL-3.0-or-later

import { useEffect, useRef } from "react";
import {
  getActiveClusterId,
  subscribeActiveCluster,
  switchActiveCluster,
} from "../api/cluster-selection";
import { configureEventHub, getEventHub } from "../api/event-hub";
import type { EventListener, ResyncListener } from "../api/event-stream";
import {
  invalidateClusterScope,
  queryClient,
  type QueryInvalidationScope,
} from "../api/query-client";
import { readBearerToken } from "../api/transport";
import { applyLocaleLocally, getActiveLocale, LOCALE_STORAGE_KEY } from "./locale";
import { getWindowBridgeClient, getWindowBridgeHost } from "./window-bridge";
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
    const hub = configureEventHub({
      queryClient,
      token: readBearerToken,
    });
    const unsubscribeHub = hub.subscribe(
      (event) => {
        for (const listener of windowEventListeners) {
          listener(event);
        }
      },
      {},
      () => {
        for (const listener of windowResyncListeners) {
          listener();
        }
      },
    );

    // Embedded windows adopt their host's `MessagePort`; pop-outs use their
    // `opener`. The bridge client stores any handed-off bearer token before
    // the EventHub reads it, so every window shares the origin's one stream.
    const bridgeClient = getWindowBridgeClient();
    const unsubscribeBridgeToken = bridgeClient?.onAuthToken((token) => {
      hub.updateToken(token);
    });
    const bridgeHost = getWindowBridgeHost();
    bridgeHost.updateAuthToken(readBearerToken() ?? "");
    const unsubscribeCluster = subscribeActiveCluster(() => {
      bridgeHost.updateCluster(getActiveClusterId());
    });
    bridgeHost.updateLocale(getActiveLocale());

    const bus = getWindowBus();
    const unsubscribeBus = bus.subscribe((message) => {
      if (message.type === "cluster:changed") {
        switchActiveCluster(queryClient, message.clusterId);
        hub.setCluster(message.clusterId);
      } else if (message.type === "queries:invalidate") {
        void invalidateClusterScope(queryClient, message.clusterId, message.scope);
      } else if (message.type === "locale:changed") {
        applyLocaleLocally(message.locale);
        bridgeHost.updateLocale(message.locale);
      }
    });

    const onStorage = (event: StorageEvent) => {
      if (event.key === LOCALE_STORAGE_KEY && event.newValue !== null) {
        applyLocaleLocally(event.newValue);
        bridgeHost.updateLocale(event.newValue);
      }
    };
    globalThis.window?.addEventListener("storage", onStorage);

    return () => {
      globalThis.window?.removeEventListener("storage", onStorage);
      unsubscribeCluster();
      unsubscribeBridgeToken?.();
      unsubscribeBus();
      unsubscribeHub();
      hub.stop();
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
    getEventHub().setCluster(getActiveClusterId());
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
  const bridge = getWindowBridgeClient();
  if (bridge !== undefined) {
    const sent = bridge.send({
      type: "panel:send-prompt",
      sessionId: trimmedSessionId,
      text: trimmedText,
      clusterId: getActiveClusterId(),
    });
    if (sent) {
      return true;
    }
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
