// SPDX-License-Identifier: AGPL-3.0-or-later

import { Code, ConnectError } from "@connectrpc/connect";
import { skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import { GitDiffScope, WorkspaceInvalidationKind, WorkspaceService } from "@soramux/proto-ts";
import { clusterTransportKey, getActiveClusterId } from "./cluster-selection";
import { queryClient } from "./query-client";
import { useClusterTransport } from "./transport";
import { invalidateSessionWorkspace, useGitDiff } from "./workspace";

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function invalidateViewedFiles(sessionId: string, clusterId = getActiveClusterId()): Promise<void> {
  const transportKey = clusterTransportKey(clusterId);
  return queryClient.invalidateQueries({
    predicate: (query) => {
      const meta = query.queryKey[1];
      if (!isRecord(meta)) {
        return false;
      }
      return (
        meta.transport === transportKey &&
        meta.serviceName === "soramux.v1.WorkspaceService" &&
        meta.methodName === "ListViewedFiles" &&
        isRecord(meta.input) &&
        meta.input.sessionId === sessionId
      );
    },
  });
}

export function isOptimisticLockAborted(error: unknown): boolean {
  return ConnectError.from(error).code === Code.Aborted;
}

export function useScopedGitDiff(args: {
  readonly sessionId: string | undefined;
  readonly scope: GitDiffScope;
  readonly staged?: boolean;
  readonly baseRev?: string;
  readonly headRev?: string;
  readonly paths?: readonly string[];
  readonly contextLines?: number;
  readonly includeUntracked?: boolean;
  readonly enabled?: boolean;
}) {
  const transport = useClusterTransport();
  const enabled =
    (args.enabled ?? true) && args.sessionId !== undefined && args.sessionId.length > 0;
  const useLegacyQuery =
    (args.scope === GitDiffScope.UNSPECIFIED ||
      (args.scope === GitDiffScope.STAGED && !(args.includeUntracked ?? false))) &&
    (args.paths === undefined || args.paths.length === 0) &&
    (args.contextLines ?? 3) === 3 &&
    (args.baseRev === undefined || args.baseRev.length === 0) &&
    (args.headRev === undefined || args.headRev.length === 0);
  const legacyDiff = useGitDiff(
    args.sessionId,
    args.staged ?? args.scope === GitDiffScope.STAGED,
    enabled && useLegacyQuery,
  );
  const scopedDiff = useQuery(
    WorkspaceService.method.getGitDiff,
    enabled && !useLegacyQuery
      ? {
          sessionId: args.sessionId,
          staged: args.staged ?? args.scope === GitDiffScope.STAGED,
          scope: args.scope,
          baseRev: args.baseRev ?? "",
          headRev: args.headRev ?? "",
          paths: args.paths === undefined ? [] : [...args.paths],
          contextLines: args.contextLines ?? 3,
          includeUntracked: args.includeUntracked ?? false,
        }
      : skipToken,
    { transport },
  );
  return useLegacyQuery ? legacyDiff : scopedDiff;
}

export function useViewedFiles(sessionId: string | undefined) {
  const transport = useClusterTransport();
  return useQuery(
    WorkspaceService.method.listViewedFiles,
    sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId },
    { transport },
  );
}

export function useSetFileViewed() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.setFileViewed, {
    transport,
    onSuccess: (_response, variables) => {
      if (variables.sessionId !== undefined && variables.sessionId.length > 0) {
        void invalidateViewedFiles(variables.sessionId);
      }
    },
  });
}

export function useWriteFile() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.writeFile, {
    transport,
    onSuccess: (_response, variables) => {
      if (variables.sessionId !== undefined && variables.sessionId.length > 0) {
        void invalidateSessionWorkspace(variables.sessionId, getActiveClusterId(), [
          WorkspaceInvalidationKind.FILES,
          WorkspaceInvalidationKind.GIT_STATUS,
        ]);
      }
    },
  });
}

export function useStageGitChanges() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.stageGitChanges, {
    transport,
    onSuccess: (_response, variables) => {
      if (variables.sessionId !== undefined && variables.sessionId.length > 0) {
        void invalidateSessionWorkspace(variables.sessionId, getActiveClusterId(), [
          WorkspaceInvalidationKind.GIT_STATUS,
        ]);
      }
    },
  });
}

export function useUnstageGitChanges() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.unstageGitChanges, {
    transport,
    onSuccess: (_response, variables) => {
      if (variables.sessionId !== undefined && variables.sessionId.length > 0) {
        void invalidateSessionWorkspace(variables.sessionId, getActiveClusterId(), [
          WorkspaceInvalidationKind.GIT_STATUS,
        ]);
      }
    },
  });
}

export function useDiscardGitChanges() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.discardGitChanges, {
    transport,
    onSuccess: (_response, variables) => {
      if (variables.sessionId !== undefined && variables.sessionId.length > 0) {
        void invalidateSessionWorkspace(variables.sessionId, getActiveClusterId(), [
          WorkspaceInvalidationKind.GIT_STATUS,
          WorkspaceInvalidationKind.FILES,
        ]);
      }
    },
  });
}

export function useGitCommit() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.gitCommit, {
    transport,
    onSuccess: (_response, variables) => {
      if (variables.sessionId !== undefined && variables.sessionId.length > 0) {
        void invalidateSessionWorkspace(variables.sessionId, getActiveClusterId(), [
          WorkspaceInvalidationKind.GIT_STATUS,
        ]);
      }
    },
  });
}

export function useGitPush() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.gitPush, {
    transport,
    onSuccess: (_response, variables) => {
      if (variables.sessionId !== undefined && variables.sessionId.length > 0) {
        void invalidateSessionWorkspace(variables.sessionId, getActiveClusterId(), [
          WorkspaceInvalidationKind.GIT_STATUS,
          WorkspaceInvalidationKind.PR_STATUS,
        ]);
      }
    },
  });
}

export function useCreatePullRequest() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.createPullRequest, {
    transport,
    onSuccess: (_response, variables) => {
      if (variables.sessionId !== undefined && variables.sessionId.length > 0) {
        void invalidateSessionWorkspace(variables.sessionId, getActiveClusterId(), [
          WorkspaceInvalidationKind.GIT_STATUS,
          WorkspaceInvalidationKind.PR_STATUS,
        ]);
      }
    },
  });
}
