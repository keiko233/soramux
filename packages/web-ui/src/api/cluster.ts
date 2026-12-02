// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, useQuery } from "@connectrpc/connect-query";
import { ClusterService } from "@soramux/proto-ts";
import { getActiveClusterId, LOCAL_CLUSTER_ID } from "./cluster-selection";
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
