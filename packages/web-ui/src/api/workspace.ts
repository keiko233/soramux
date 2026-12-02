// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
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

export function useListDirectory(sessionId: string | undefined, relativePath: string) {
  const transport = useClusterTransport();
  return useQuery(
    WorkspaceService.method.listDirectory,
    sessionId === undefined
      ? skipToken
      : {
          sessionId,
          ...(relativePath.length > 0 ? { relativePath } : {}),
        },
    { transport },
  );
}

export function useReadFile(sessionId: string | undefined, relativePath: string | undefined) {
  const transport = useClusterTransport();
  return useQuery(
    WorkspaceService.method.readFile,
    sessionId === undefined || relativePath === undefined
      ? skipToken
      : { sessionId, relativePath, maxBytes: 1_048_576 },
    { transport },
  );
}

export function useGitDiff(sessionId: string | undefined, staged: boolean) {
  const transport = useClusterTransport();
  return useQuery(
    WorkspaceService.method.getGitDiff,
    sessionId === undefined ? skipToken : { sessionId, staged },
    { transport },
  );
}

export function useAnalyzeWorktrees() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.analyzeWorktrees, { transport });
}

export function usePrStatus(sessionId: string) {
  const transport = useClusterTransport();
  return useQuery(WorkspaceService.method.getPrStatus, { sessionId }, { transport });
}
