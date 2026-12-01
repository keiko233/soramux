// SPDX-License-Identifier: AGPL-3.0-or-later

import { QueryClient } from "@tanstack/react-query";
import { ClusterService } from "@soramux/proto-ts";
import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  LOCAL_CLUSTER_ID,
  applyClusterHeader,
  clusterRequestHeaders,
  clusterTransportKey,
  getActiveClusterId,
  isClusterQueryKey,
  normalizeClusterId,
  setActiveClusterId,
  subscribeActiveCluster,
  switchActiveCluster,
} from "./cluster-selection";

function queryClient(): QueryClient {
  return new QueryClient({ defaultOptions: { queries: { retry: false } } });
}

function clusterQueryKey(clusterId: string) {
  return [
    "connect-query",
    {
      serviceName: ClusterService.method.listPeers.parent.typeName,
      methodName: ClusterService.method.listPeers.name,
      input: {},
      transport: clusterTransportKey(clusterId),
      cardinality: "finite",
    },
  ] as const;
}

beforeEach(() => {
  setActiveClusterId(LOCAL_CLUSTER_ID);
});

describe("cluster selection", () => {
  it("normalizes missing and blank ids to local", () => {
    expect(normalizeClusterId(undefined)).toBe("local");
    expect(normalizeClusterId("")).toBe("local");
    expect(normalizeClusterId("   ")).toBe("local");
    expect(normalizeClusterId(" peer-a ")).toBe("peer-a");
  });

  it("attaches a normalized cluster header", () => {
    expect(new Headers(clusterRequestHeaders("")).get("x-cluster-id")).toBe("local");
    expect(new Headers(clusterRequestHeaders("peer-a")).get("x-cluster-id")).toBe("peer-a");

    const headers = new Headers({ "x-cluster-id": "stale-peer" });
    applyClusterHeader(headers, " ");
    expect(headers.get("x-cluster-id")).toBe("local");
  });

  it("uses a distinct transport key per cluster", () => {
    expect(clusterTransportKey("peer-a")).not.toBe(clusterTransportKey("local"));
    expect(clusterTransportKey("")).toBe(clusterTransportKey("local"));
    expect(clusterTransportKey(" peer-a ")).toBe(clusterTransportKey("peer-a"));
  });

  it("notifies subscribers only when the normalized cluster changes", () => {
    const listener = vi.fn();
    const unsubscribe = subscribeActiveCluster(listener);

    expect(setActiveClusterId("peer-a")).toBe("peer-a");
    expect(getActiveClusterId()).toBe("peer-a");
    expect(listener).toHaveBeenCalledTimes(1);

    setActiveClusterId(" peer-a ");
    expect(listener).toHaveBeenCalledTimes(1);

    setActiveClusterId("");
    expect(getActiveClusterId()).toBe("local");
    expect(listener).toHaveBeenCalledTimes(2);
    unsubscribe();
  });

  it("cancels the previous cluster's reads and invalidates the incoming cluster", () => {
    const client = queryClient();
    const previousKey = clusterQueryKey("peer-a");
    const nextKey = clusterQueryKey("peer-b");
    client.setQueryData(previousKey, { peers: [] });
    client.setQueryData(nextKey, { peers: [] });

    const cancel = vi.spyOn(client, "cancelQueries");
    const invalidate = vi.spyOn(client, "invalidateQueries");

    setActiveClusterId("peer-a");
    expect(switchActiveCluster(client, "peer-b")).toBe(true);
    expect(cancel).toHaveBeenCalledWith({
      predicate: expect.any(Function),
    });
    expect(invalidate).toHaveBeenCalledWith({
      predicate: expect.any(Function),
    });
    expect(getActiveClusterId()).toBe("peer-b");
    expect(switchActiveCluster(client, "peer-b")).toBe(false);
  });

  it("scopes query keys by the transport key, not the input alone", () => {
    const localKey = clusterQueryKey("local");
    const remoteKey = clusterQueryKey("peer-a");
    expect(isClusterQueryKey(localKey, "local")).toBe(true);
    expect(isClusterQueryKey(remoteKey, "peer-a")).toBe(true);
    expect(isClusterQueryKey(remoteKey, "local")).toBe(false);
  });
});
