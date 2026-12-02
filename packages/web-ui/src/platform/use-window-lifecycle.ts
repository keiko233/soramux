// SPDX-License-Identifier: AGPL-3.0-or-later

import { useEffect } from "react";
import { getActiveClusterId, switchActiveCluster } from "../api/cluster-selection";
import { EventStreamManager } from "../api/event-stream";
import {
  invalidateClusterScope,
  queryClient,
  type QueryInvalidationScope,
} from "../api/query-client";
import { getClusterTransport } from "../api/transport";
import { getWindowBus } from "./window-bus";

/**
 * Manages one independent window's daemon event stream and cross-window state
 * synchronization. Each window route group (`(main)` / `(settings)`) mounts
 * this in its layout route so opening/closing a window owns its full lifecycle.
 */
export function useWindowLifecycle(): void {
  useEffect(() => {
    const stream = new EventStreamManager(getClusterTransport, queryClient);
    stream.start();

    const bus = getWindowBus();
    const unsubscribe = bus.subscribe((message) => {
      if (message.type === "cluster:changed") {
        switchActiveCluster(queryClient, message.clusterId);
      } else if (message.type === "queries:invalidate") {
        void invalidateClusterScope(queryClient, message.clusterId, message.scope);
      }
    });

    return () => {
      unsubscribe();
      stream.stop();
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
