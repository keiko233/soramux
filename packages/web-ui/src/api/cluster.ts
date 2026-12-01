// SPDX-License-Identifier: AGPL-3.0-or-later

import { useQuery } from "@connectrpc/connect-query";
import { ClusterService } from "@soramux/proto-ts";
import { useClusterTransport } from "./transport";

export function useClusterInfo() {
  const transport = useClusterTransport();
  return useQuery(ClusterService.method.getClusterInfo, {}, { transport });
}

export function useListPeers() {
  const transport = useClusterTransport();
  return useQuery(ClusterService.method.listPeers, {}, { transport });
}
