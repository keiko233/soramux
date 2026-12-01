// SPDX-License-Identifier: AGPL-3.0-or-later

import { skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import { WorkspaceService } from "@soramux/proto-ts";

export function useProjects() {
  return useQuery(WorkspaceService.method.listProjects, {});
}

export function useListDirectory(sessionId: string | undefined, relativePath: string) {
  return useQuery(
    WorkspaceService.method.listDirectory,
    sessionId === undefined
      ? skipToken
      : {
          sessionId,
          ...(relativePath.length > 0 ? { relativePath } : {}),
        },
  );
}

export function useReadFile(sessionId: string | undefined, relativePath: string | undefined) {
  return useQuery(
    WorkspaceService.method.readFile,
    sessionId === undefined || relativePath === undefined
      ? skipToken
      : { sessionId, relativePath, maxBytes: 1_048_576 },
  );
}

export function useGitDiff(sessionId: string | undefined, staged: boolean) {
  return useQuery(
    WorkspaceService.method.getGitDiff,
    sessionId === undefined ? skipToken : { sessionId, staged },
  );
}

export function useAnalyzeWorktrees() {
  return useMutation(WorkspaceService.method.analyzeWorktrees);
}
