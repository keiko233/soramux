// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, useMutation, useQuery } from "@connectrpc/connect-query";
import { WorkspaceService } from "@soramux/proto-ts";
import { getActiveClusterId } from "./cluster-selection";
import { getClusterTransport, useClusterTransport } from "./transport";

export function projectsQueryOptions(clusterId = getActiveClusterId()) {
  return createQueryOptions(
    WorkspaceService.method.listProjects,
    {},
    { transport: getClusterTransport(clusterId) },
  );
}

export function useProjects() {
  const transport = useClusterTransport();
  return useQuery(WorkspaceService.method.listProjects, {}, { transport });
}

export function useAnalyzeWorktrees() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.analyzeWorktrees, { transport });
}
