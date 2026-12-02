// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, useQuery } from "@connectrpc/connect-query";
import { ClusterService } from "@soramux/proto-ts";
import { getActiveClusterId } from "./cluster-selection";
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

export function useClusterInfo() {
  const transport = useClusterTransport();
  return useQuery(ClusterService.method.getClusterInfo, {}, { transport });
}

export function useListPeers() {
  const transport = useClusterTransport();
  return useQuery(ClusterService.method.listPeers, {}, { transport });
}
