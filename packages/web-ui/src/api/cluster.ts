// SPDX-License-Identifier: AGPL-3.0-or-later

import { useQuery } from "@connectrpc/connect-query";
import { ClusterService } from "@soramux/proto-ts";

export function useClusterInfo() {
  return useQuery(ClusterService.method.getClusterInfo, {});
}
