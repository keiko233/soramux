// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import type { QueryClient } from "@tanstack/react-query";
import { useQueryClient } from "@tanstack/react-query";
import {
  AccountService,
  SessionService,
  WorkspaceService,
  type AccountFailoverPolicy,
  type GetAccountFailoverPoliciesResponse,
  type ListProjectsResponse,
  type Project,
} from "@soramux/proto-ts";
import { getActiveClusterId, isClusterQueryKey } from "./cluster-selection";
import { sessionQueryOptions } from "./sessions";
import { getClusterTransport, useClusterTransport } from "./transport";
import { invalidateSessionWorkspace } from "./workspace";

interface ConnectQueryMeta {
  readonly serviceName?: string;
  readonly methodName?: string;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

export function patchCachedProject(
  client: QueryClient,
  updated: Project,
  clusterId = getActiveClusterId(),
): void {
  for (const query of client.getQueryCache().findAll({
    predicate: (candidate) => {
      const meta = candidate.queryKey[1];
      return (
        isRecord(meta) &&
        (meta as ConnectQueryMeta).serviceName === "soramux.v1.WorkspaceService" &&
        (meta as ConnectQueryMeta).methodName === "ListProjects" &&
        isClusterQueryKey(candidate.queryKey, clusterId)
      );
    },
  })) {
    client.setQueryData(query.queryKey, (previous: unknown) => {
      if (!isRecord(previous) || !Array.isArray(previous.projects)) {
        return previous;
      }
      const response = previous as ListProjectsResponse;
      const index = response.projects.findIndex((item) => item.projectId === updated.projectId);
      const projects =
        index === -1
          ? [updated, ...response.projects]
          : response.projects.map((item, idx) => (idx === index ? updated : item));
      return { ...response, projects };
    });
  }
}

export function patchCachedFailoverPolicy(
  client: QueryClient,
  updated: AccountFailoverPolicy,
  clusterId = getActiveClusterId(),
): void {
  for (const query of client.getQueryCache().findAll({
    predicate: (candidate) => {
      const meta = candidate.queryKey[1];
      return (
        isRecord(meta) &&
        (meta as ConnectQueryMeta).serviceName === "soramux.v1.AccountService" &&
        (meta as ConnectQueryMeta).methodName === "GetAccountFailoverPolicies" &&
        isClusterQueryKey(candidate.queryKey, clusterId)
      );
    },
  })) {
    client.setQueryData(query.queryKey, (previous: unknown) => {
      if (!isRecord(previous) || !Array.isArray(previous.policies)) {
        return previous;
      }
      const response = previous as GetAccountFailoverPoliciesResponse;
      const index = response.policies.findIndex((item) => item.providerId === updated.providerId);
      const policies =
        index === -1
          ? [...response.policies, updated]
          : response.policies.map((item, idx) => (idx === index ? updated : item));
      return { ...response, policies };
    });
  }
}

export function accountFailoverPoliciesQueryOptions(clusterId = getActiveClusterId()) {
  return createQueryOptions(
    AccountService.method.getAccountFailoverPolicies,
    {},
    { transport: getClusterTransport(clusterId) },
  );
}

export function useAccountFailoverPolicies(enabled = true) {
  const transport = useClusterTransport();
  return useQuery(AccountService.method.getAccountFailoverPolicies, enabled ? {} : skipToken, {
    transport,
  });
}

export function useSetAccountFailoverPolicy() {
  const transport = useClusterTransport();
  const client = useQueryClient();
  return useMutation(AccountService.method.setAccountFailoverPolicy, {
    transport,
    onSuccess: (policy) => {
      patchCachedFailoverPolicy(client, policy);
      void client.invalidateQueries({
        queryKey: accountFailoverPoliciesQueryOptions().queryKey,
      });
    },
  });
}

export function useAddProjectRepository() {
  const transport = useClusterTransport();
  const client = useQueryClient();
  return useMutation(WorkspaceService.method.addProjectRepository, {
    transport,
    onSuccess: (project) => {
      patchCachedProject(client, project);
    },
  });
}

export function useRemoveProjectRepository() {
  const transport = useClusterTransport();
  const client = useQueryClient();
  return useMutation(WorkspaceService.method.removeProjectRepository, {
    transport,
    onSuccess: (project) => {
      patchCachedProject(client, project);
    },
  });
}

export function useApproveProjectConfig() {
  const transport = useClusterTransport();
  const client = useQueryClient();
  return useMutation(WorkspaceService.method.approveProjectConfig, {
    transport,
    onSuccess: (project) => {
      patchCachedProject(client, project);
    },
  });
}

export function useRunProjectAction() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.runProjectAction, { transport });
}

export function useStopProjectAction() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.stopProjectAction, { transport });
}

export function useHandoffToWorktree() {
  const transport = useClusterTransport();
  const client = useQueryClient();
  return useMutation(SessionService.method.handoffToWorktree, {
    transport,
    onSuccess: (session) => {
      client.setQueryData(sessionQueryOptions(session.sessionId).queryKey, session);
      void client.invalidateQueries({
        predicate: (query) => {
          const meta = query.queryKey[1];
          return (
            isRecord(meta) &&
            (meta as ConnectQueryMeta).serviceName === "soramux.v1.SessionService" &&
            (meta as ConnectQueryMeta).methodName === "ListSessions"
          );
        },
      });
      void invalidateSessionWorkspace(session.sessionId);
    },
  });
}
