// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, useMutation, useQuery } from "@connectrpc/connect-query";
import { ClusterService, type AgentProvider } from "@soramux/proto-ts";
import { getActiveClusterId, LOCAL_CLUSTER_ID } from "./cluster-selection";
import { queryClient } from "./query-client";
import { getClusterTransport, useClusterTransport } from "./transport";

export function clusterInfoQueryOptions(clusterId = getActiveClusterId()) {
  return createQueryOptions(
    ClusterService.method.getClusterInfo,
    {},
    { transport: getClusterTransport(clusterId) },
  );
}

export function listPeersQueryOptions(clusterId = getActiveClusterId()) {
  return createQueryOptions(
    ClusterService.method.listPeers,
    {},
    { transport: getClusterTransport(clusterId) },
  );
}

export function useClusterInfo(clusterId?: string) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useQuery(ClusterService.method.getClusterInfo, {}, { transport });
}

export function useListPeers(clusterId?: string) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useQuery(ClusterService.method.listPeers, {}, { transport });
}

/**
 * Always queries the local daemon's peer registry so the machine switcher lists
 * this machine plus all paired peers even while another peer cluster is active.
 */
export function useLocalPeers() {
  return useQuery(
    ClusterService.method.listPeers,
    {},
    { transport: getClusterTransport(LOCAL_CLUSTER_ID) },
  );
}

export function useAgentCapabilities(clusterId?: string) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useQuery(ClusterService.method.listAgentCapabilities, {}, { transport });
}

/**
 * Profile-scoped capabilities (ADR 0009). An empty `profileId` asks the daemon
 * for its existing default profile without creating one.
 */
function profileCapabilitiesQueryOptions(
  provider: AgentProvider,
  profileId: string,
  clusterId = getActiveClusterId(),
) {
  return createQueryOptions(
    ClusterService.method.getProfileCapabilities,
    { provider, profileId },
    { transport: getClusterTransport(clusterId) },
  );
}

export function useProfileCapabilities(
  provider: AgentProvider,
  profileId: string,
  clusterId?: string,
) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useQuery(
    ClusterService.method.getProfileCapabilities,
    { provider, profileId },
    { transport },
  );
}

/**
 * Enqueues background probes and returns immediately with `inFlight = true`.
 * Completion is delivered by `DaemonEvent.capabilityUpdated`.
 */
export function useRefreshAgentCapabilities(clusterId?: string) {
  const transport = useClusterTransport();
  const targetTransport = clusterId === undefined ? transport : getClusterTransport(clusterId);
  const targetClusterId = clusterId === undefined ? getActiveClusterId() : clusterId;
  return useMutation(ClusterService.method.refreshAgentCapabilities, {
    transport: targetTransport,
    onSuccess: (response, request) => {
      if (request.provider === undefined) {
        return;
      }
      queryClient.setQueryData(
        profileCapabilitiesQueryOptions(request.provider, request.profileId ?? "", targetClusterId)
          .queryKey,
        response,
      );
    },
  });
}
