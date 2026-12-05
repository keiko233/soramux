// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import { WorkspaceInvalidationKind, WorkspaceService } from "@soramux/proto-ts";
import { clusterTransportKey, getActiveClusterId } from "./cluster-selection";
import { queryClient } from "./query-client";
import { getClusterTransport, useClusterTransport } from "./transport";

const GIT_STATUS_METHODS = new Set(["GetGitStatus", "GetGitDiff"]);
const FILES_METHODS = new Set(["ListDirectory", "ReadFile"]);
const PR_STATUS_METHODS = new Set(["GetPrStatus"]);
const SESSION_WORKSPACE_METHODS = new Set([
  ...GIT_STATUS_METHODS,
  ...FILES_METHODS,
  ...PR_STATUS_METHODS,
]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/**
 * Invalidates cached workspace inspection queries for one session on the given
 * cluster. Empty/unspecified `kinds` preserve the legacy full refresh; callers
 * consuming authoritative `WorkspaceInvalidated` events can invalidate only
 * the reported groups.
 */
export function invalidateSessionWorkspace(
  sessionId: string,
  clusterId = getActiveClusterId(),
  kinds: readonly WorkspaceInvalidationKind[] = [],
): Promise<void> {
  const transportKey = clusterTransportKey(clusterId);
  const methods = workspaceMethodsForKinds(kinds);
  return queryClient.invalidateQueries({
    predicate: (query) => {
      const meta = query.queryKey[1];
      if (!isRecord(meta)) {
        return false;
      }
      if (
        meta.transport !== transportKey ||
        meta.serviceName !== "soramux.v1.WorkspaceService" ||
        typeof meta.methodName !== "string" ||
        !methods.has(meta.methodName)
      ) {
        return false;
      }
      return isRecord(meta.input) && meta.input.sessionId === sessionId;
    },
  });
}

function workspaceMethodsForKinds(
  kinds: readonly WorkspaceInvalidationKind[],
): ReadonlySet<string> {
  const normalized = kinds.filter((kind) => kind !== WorkspaceInvalidationKind.UNSPECIFIED);
  if (normalized.length === 0) {
    return SESSION_WORKSPACE_METHODS;
  }
  const methods = new Set<string>();
  for (const kind of normalized) {
    switch (kind) {
      case WorkspaceInvalidationKind.GIT_STATUS:
        for (const method of GIT_STATUS_METHODS) {
          methods.add(method);
        }
        break;
      case WorkspaceInvalidationKind.FILES:
        for (const method of FILES_METHODS) {
          methods.add(method);
        }
        break;
      case WorkspaceInvalidationKind.PR_STATUS:
        for (const method of PR_STATUS_METHODS) {
          methods.add(method);
        }
        break;
      default:
        break;
    }
  }
  return methods.size === 0 ? SESSION_WORKSPACE_METHODS : methods;
}

export function projectsQueryOptions(clusterId = getActiveClusterId()) {
  return createQueryOptions(
    WorkspaceService.method.listProjects,
    {},
    { transport: getClusterTransport(clusterId) },
  );
}

export function gitStatusQueryOptions(sessionId: string, clusterId = getActiveClusterId()) {
  return createQueryOptions(
    WorkspaceService.method.getGitStatus,
    { sessionId },
    { transport: getClusterTransport(clusterId) },
  );
}

export function prStatusQueryOptions(sessionId: string, clusterId = getActiveClusterId()) {
  return createQueryOptions(
    WorkspaceService.method.getPrStatus,
    { sessionId },
    { transport: getClusterTransport(clusterId) },
  );
}

export function listDirectoryQueryOptions(
  sessionId: string,
  relativePath = "",
  clusterId = getActiveClusterId(),
) {
  return createQueryOptions(
    WorkspaceService.method.listDirectory,
    { sessionId, relativePath },
    { transport: getClusterTransport(clusterId) },
  );
}

export function useProjects(clusterId?: string) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useQuery(WorkspaceService.method.listProjects, {}, { transport });
}

export function useRegisterProject(clusterId?: string) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useMutation(WorkspaceService.method.registerProject, { transport });
}

export function useAnalyzeWorktrees() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.analyzeWorktrees, { transport });
}

export function usePruneWorktrees() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.pruneWorktrees, { transport });
}

export function useBrowseHostDirectory(
  path: string,
  options?: {
    readonly includeHidden?: boolean;
    readonly clusterId?: string;
    readonly enabled?: boolean;
  },
) {
  const activeTransport = useClusterTransport();
  const transport =
    options?.clusterId === undefined ? activeTransport : getClusterTransport(options.clusterId);
  const enabled = options?.enabled ?? true;
  return useQuery(
    WorkspaceService.method.browseHostDirectory,
    enabled ? { path, includeHidden: options?.includeHidden ?? false } : skipToken,
    { transport },
  );
}

export function useGitStatus(sessionId: string | undefined) {
  const transport = useClusterTransport();
  return useQuery(
    WorkspaceService.method.getGitStatus,
    sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId },
    { transport },
  );
}

export function useGitDiff(sessionId: string | undefined, staged = false, enabled = true) {
  const transport = useClusterTransport();
  return useQuery(
    WorkspaceService.method.getGitDiff,
    !enabled || sessionId === undefined || sessionId.length === 0
      ? skipToken
      : { sessionId, staged },
    { transport },
  );
}

export function usePrStatus(sessionId: string | undefined) {
  const transport = useClusterTransport();
  return useQuery(
    WorkspaceService.method.getPrStatus,
    sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId },
    { transport },
  );
}

export function useListDirectory(sessionId: string | undefined, relativePath = "", enabled = true) {
  const transport = useClusterTransport();
  return useQuery(
    WorkspaceService.method.listDirectory,
    !enabled || sessionId === undefined || sessionId.length === 0
      ? skipToken
      : { sessionId, relativePath },
    { transport },
  );
}

export function useReadFile(
  sessionId: string | undefined,
  relativePath: string | undefined,
  options?: {
    readonly maxBytes?: number;
    readonly enabled?: boolean;
  },
) {
  const transport = useClusterTransport();
  const enabled = options?.enabled ?? true;
  return useQuery(
    WorkspaceService.method.readFile,
    !enabled ||
      sessionId === undefined ||
      sessionId.length === 0 ||
      relativePath === undefined ||
      relativePath.length === 0
      ? skipToken
      : { sessionId, relativePath, maxBytes: options?.maxBytes ?? 65_536 },
    { transport },
  );
}

export function useSearchWorkspaceFiles(args: {
  readonly sessionId?: string;
  readonly projectId?: string;
  readonly query: string;
  readonly enabled?: boolean;
}) {
  const transport = useClusterTransport();
  const query = args.query.trim();
  const enabled =
    (args.enabled ?? true) &&
    query.length > 0 &&
    ((args.sessionId?.length ?? 0) > 0 || (args.projectId?.length ?? 0) > 0);
  return useQuery(
    WorkspaceService.method.searchWorkspaceFiles,
    enabled
      ? {
          sessionId: args.sessionId ?? "",
          projectId: args.projectId ?? "",
          query,
          limit: 50,
        }
      : skipToken,
    { transport, staleTime: 30_000 },
  );
}
