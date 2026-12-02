// SPDX-License-Identifier: AGPL-3.0-or-later

import type { QueryClient } from "@tanstack/react-query";
import { useSyncExternalStore } from "react";

export const LOCAL_CLUSTER_ID = "local";

const CLUSTER_TRANSPORT_PREFIX = "soramux-cluster:";
const ACTIVE_CLUSTER_STORAGE_KEY = "soramux:active-cluster";

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/**
 * The daemon treats a missing or empty `x-cluster-id` as `"local"`. Normalizing
 * before both routing and query-key construction keeps that behavior explicit.
 */
export function normalizeClusterId(clusterId: string | undefined): string {
  const normalized = clusterId?.trim() ?? "";
  return normalized.length === 0 ? LOCAL_CLUSTER_ID : normalized;
}

export function clusterRequestHeaders(clusterId: string): HeadersInit {
  return { "x-cluster-id": normalizeClusterId(clusterId) };
}

export function applyClusterHeader(headers: Headers, clusterId: string): void {
  headers.set("x-cluster-id", normalizeClusterId(clusterId));
}

/**
 * Connect-Query keys include the transport identity. Giving each cluster a
 * stable transport key keeps server state isolated per cluster instead of
 * letting one cluster's cache answer another cluster's query.
 */
export function clusterTransportKey(clusterId: string): string {
  return `${CLUSTER_TRANSPORT_PREFIX}${normalizeClusterId(clusterId)}`;
}

export function isClusterQueryKey(queryKey: readonly unknown[], clusterId: string): boolean {
  const meta = queryKey[1];
  return isRecord(meta) && meta.transport === clusterTransportKey(clusterId);
}

function readStoredClusterId(): string {
  try {
    const stored = globalThis.sessionStorage?.getItem(ACTIVE_CLUSTER_STORAGE_KEY) ?? undefined;
    return normalizeClusterId(stored);
  } catch {
    return LOCAL_CLUSTER_ID;
  }
}

function writeStoredClusterId(clusterId: string): void {
  try {
    globalThis.sessionStorage?.setItem(ACTIVE_CLUSTER_STORAGE_KEY, clusterId);
  } catch {
    // Ignore storage errors in restricted contexts or non-browser tests.
  }
}

let activeClusterId: string = readStoredClusterId();
const listeners = new Set<() => void>();

export function getActiveClusterId(): string {
  return activeClusterId;
}

export function setActiveClusterId(clusterId: string | undefined): string {
  const next = normalizeClusterId(clusterId);
  if (next === activeClusterId) {
    return activeClusterId;
  }
  activeClusterId = next;
  writeStoredClusterId(next);
  for (const listener of listeners) {
    listener();
  }
  return activeClusterId;
}

export function subscribeActiveCluster(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useActiveClusterId(): string {
  return useSyncExternalStore(subscribeActiveCluster, getActiveClusterId, getActiveClusterId);
}

/**
 * Cancel reads still in flight on the previous cluster, repoint the active
 * transport, and mark the incoming cluster's cached snapshots stale so a
 * previously visited peer refreshes instead of showing an old snapshot.
 */
export function switchActiveCluster(
  queryClient: QueryClient,
  clusterId: string | undefined,
): boolean {
  const previous = activeClusterId;
  const next = normalizeClusterId(clusterId);
  if (next === previous) {
    return false;
  }

  void queryClient.cancelQueries({
    predicate: (query) => isClusterQueryKey(query.queryKey, previous),
  });
  setActiveClusterId(next);
  void queryClient.invalidateQueries({
    predicate: (query) => isClusterQueryKey(query.queryKey, next),
  });
  return true;
}
