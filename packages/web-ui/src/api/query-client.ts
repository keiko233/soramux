// SPDX-License-Identifier: AGPL-3.0-or-later

import { QueryClient } from "@tanstack/react-query";
import { isClusterQueryKey } from "./cluster-selection";

export const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      staleTime: 30_000,
      retry: 1,
    },
  },
});

export type QueryInvalidationScope = "accounts" | "sessions" | "cluster" | "all";

const SCOPE_SERVICES: Record<Exclude<QueryInvalidationScope, "all">, readonly string[]> = {
  accounts: ["soramux.v1.AccountService"],
  sessions: ["soramux.v1.SessionService", "soramux.v1.CoordinationService"],
  cluster: ["soramux.v1.ClusterService", "soramux.v1.WorkspaceService"],
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

export function invalidateClusterScope(
  client: QueryClient,
  clusterId: string,
  scope: QueryInvalidationScope,
): Promise<void> {
  return client.invalidateQueries({
    predicate: (query) => {
      if (!isClusterQueryKey(query.queryKey, clusterId)) {
        return false;
      }
      if (scope === "all") {
        return true;
      }
      const meta = query.queryKey[1];
      if (!isRecord(meta) || typeof meta.serviceName !== "string") {
        return false;
      }
      return SCOPE_SERVICES[scope].includes(meta.serviceName);
    },
  });
}
