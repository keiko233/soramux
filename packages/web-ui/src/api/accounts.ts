// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import type { QueryClient } from "@tanstack/react-query";
import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import {
  AccountAuthState,
  AccountService,
  type AccountProfile,
  type AccountStatus,
  type AgentProvider,
  type GetQuotaSnapshotsResponse,
  type QuotaSnapshot,
} from "@soramux/proto-ts";
import { clusterTransportKey, getActiveClusterId, isClusterQueryKey } from "./cluster-selection";
import { queryClient as appQueryClient } from "./query-client";
import { getClusterTransport, useClusterTransport } from "./transport";

const USAGE_SUMMARY_WINDOW_MS = 7 * 24 * 60 * 60 * 1000;

interface ConnectQueryMeta {
  readonly serviceName?: string;
  readonly methodName?: string;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/**
 * Updates every cached `GetQuotaSnapshots` response for the cluster with a
 * freshly returned snapshot. Query inputs that explicitly exclude the profile
 * are left untouched.
 */
export function patchQuotaSnapshotCaches(
  client: QueryClient,
  snapshot: QuotaSnapshot,
  clusterId = getActiveClusterId(),
): void {
  for (const query of client.getQueryCache().findAll({
    predicate: (candidate) => {
      const meta = candidate.queryKey[1];
      return (
        isRecord(meta) &&
        meta.serviceName === "soramux.v1.AccountService" &&
        meta.methodName === "GetQuotaSnapshots" &&
        meta.transport === clusterTransportKey(clusterId)
      );
    },
  })) {
    const input = query.queryKey[1];
    const queryInputValue = isRecord(input) ? input.input : undefined;
    const profileIds =
      isRecord(queryInputValue) && Array.isArray(queryInputValue.profileIds)
        ? queryInputValue.profileIds
        : undefined;
    if (
      profileIds !== undefined &&
      profileIds.length > 0 &&
      !profileIds.includes(snapshot.profileId)
    ) {
      continue;
    }
    client.setQueryData(query.queryKey, (previous: unknown) => {
      if (!isRecord(previous) || !Array.isArray(previous.snapshots)) {
        return previous;
      }
      const response = previous as GetQuotaSnapshotsResponse;
      const index = response.snapshots.findIndex((item) => item.profileId === snapshot.profileId);
      const snapshots =
        index === -1
          ? [...response.snapshots, snapshot]
          : response.snapshots.map((item, itemIndex) => (itemIndex === index ? snapshot : item));
      return { ...response, snapshots };
    });
  }
}

export function patchQuotaSnapshotsResponse(
  client: QueryClient,
  response: GetQuotaSnapshotsResponse,
  clusterId = getActiveClusterId(),
): void {
  for (const snapshot of response.snapshots) {
    patchQuotaSnapshotCaches(client, snapshot, clusterId);
  }
}

function findAccountListQueries(queryClient: QueryClient, clusterId?: string) {
  return queryClient.getQueryCache().findAll({
    predicate: (query) => {
      const meta = query.queryKey[1];
      return (
        isRecord(meta) &&
        (meta as ConnectQueryMeta).serviceName === "soramux.v1.AccountService" &&
        (meta as ConnectQueryMeta).methodName === "ListAccounts" &&
        (clusterId === undefined || isClusterQueryKey(query.queryKey, clusterId))
      );
    },
  });
}

/** Invalidates the account profile list and this profile's integration status. */
function invalidateProviderIntegrationQueries(queryClient: QueryClient, profileId: string): void {
  void queryClient.invalidateQueries({
    predicate: (query) => {
      const meta = query.queryKey[1];
      if (
        !isRecord(meta) ||
        (meta as ConnectQueryMeta).serviceName !== "soramux.v1.AccountService"
      ) {
        return false;
      }
      const methodName = (meta as ConnectQueryMeta).methodName;
      if (methodName === "ListAccounts") {
        return true;
      }
      if (methodName !== "GetProviderIntegration") {
        return false;
      }
      const input = (meta as { readonly input?: unknown }).input;
      if (!isRecord(input) || typeof input.profileId !== "string") {
        return true;
      }
      return input.profileId === profileId;
    },
  });
}

/** Patches an existing profile in every cached `ListAccounts` response. */
function patchCachedAccountProfile(queryClient: QueryClient, profile: AccountProfile): void {
  for (const query of findAccountListQueries(queryClient)) {
    queryClient.setQueryData(query.queryKey, (previous: unknown) => {
      if (!isRecord(previous) || !Array.isArray(previous.accounts)) {
        return previous;
      }
      const response = previous as unknown as { accounts: AccountProfile[] };
      if (!response.accounts.some((account) => account.profileId === profile.profileId)) {
        return previous;
      }
      return {
        ...response,
        accounts: response.accounts.map((account) =>
          account.profileId === profile.profileId ? profile : account,
        ),
      };
    });
  }
}

function removeCachedAccountProfile(queryClient: QueryClient, profileId: string): void {
  for (const query of findAccountListQueries(queryClient)) {
    queryClient.setQueryData(query.queryKey, (previous: unknown) => {
      if (!isRecord(previous) || !Array.isArray(previous.accounts)) {
        return previous;
      }
      const response = previous as unknown as { accounts: AccountProfile[] };
      return {
        ...response,
        accounts: response.accounts.filter((account) => account.profileId !== profileId),
      };
    });
  }
}

/** Merges a probed status into cached profiles and keeps `authReady` coherent. */
export function patchCachedAccountStatus(
  queryClient: QueryClient,
  status: AccountStatus,
  clusterId?: string,
): void {
  const authReady = status.authState === AccountAuthState.AUTHENTICATED;
  for (const query of findAccountListQueries(queryClient, clusterId)) {
    queryClient.setQueryData(query.queryKey, (previous: unknown) => {
      if (!isRecord(previous) || !Array.isArray(previous.accounts)) {
        return previous;
      }
      const response = previous as unknown as { accounts: AccountProfile[] };
      if (!response.accounts.some((account) => account.profileId === status.profileId)) {
        return previous;
      }
      return {
        ...response,
        accounts: response.accounts.map((account) =>
          account.profileId === status.profileId ? { ...account, status, authReady } : account,
        ),
      };
    });
  }
}

export function accountsQueryOptions(
  providerFilter?: AgentProvider,
  clusterId = getActiveClusterId(),
) {
  return createQueryOptions(
    AccountService.method.listAccounts,
    providerFilter === undefined || providerFilter === 0 ? {} : { providerFilter },
    { transport: getClusterTransport(clusterId) },
  );
}

export function quotaSnapshotsQueryOptions(
  profileIds: readonly string[],
  clusterId = getActiveClusterId(),
) {
  return createQueryOptions(
    AccountService.method.getQuotaSnapshots,
    profileIds.length === 0 ? {} : { profileIds: [...profileIds] },
    { transport: getClusterTransport(clusterId) },
  );
}

export function useAccounts(providerFilter?: AgentProvider) {
  const transport = useClusterTransport();
  return useQuery(
    AccountService.method.listAccounts,
    providerFilter === undefined || providerFilter === 0 ? {} : { providerFilter },
    { transport },
  );
}

export function useQuotaSnapshots(profileIds: readonly string[]) {
  const transport = useClusterTransport();
  return useQuery(
    AccountService.method.getQuotaSnapshots,
    profileIds.length === 0 ? {} : { profileIds: [...profileIds] },
    { transport },
  );
}

export function useProviderIntegration(profileId: string) {
  const transport = useClusterTransport();
  return useQuery(
    AccountService.method.getProviderIntegration,
    profileId.length === 0 ? skipToken : { profileId },
    { transport },
  );
}

export function useUsageSummary(profileId: string, enabled = true) {
  const transport = useClusterTransport();
  const [toUnixMs] = useState(() => BigInt(Date.now()));
  return useQuery(
    AccountService.method.getUsageSummary,
    !enabled || profileId.length === 0
      ? skipToken
      : {
          profileId,
          fromUnixMs: toUnixMs - BigInt(USAGE_SUMMARY_WINDOW_MS),
          toUnixMs,
        },
    { transport },
  );
}

export function useRefreshQuota() {
  const transport = useClusterTransport();
  return useMutation(AccountService.method.refreshQuota, {
    transport,
    onSuccess: (snapshot) => {
      patchQuotaSnapshotCaches(appQueryClient, snapshot);
    },
  });
}

export function useRefreshAllQuotas() {
  const transport = useClusterTransport();
  return useMutation(AccountService.method.refreshAllQuotas, {
    transport,
    onSuccess: (response) => {
      patchQuotaSnapshotsResponse(appQueryClient, response);
    },
  });
}

export function useCreateAccountProfile() {
  const transport = useClusterTransport();
  return useMutation(AccountService.method.createAccountProfile, { transport });
}

export function useUpdateAccountProfile() {
  const transport = useClusterTransport();
  const queryClient = useQueryClient();
  return useMutation(AccountService.method.updateAccountProfile, {
    transport,
    onSuccess: (profile, request) => {
      patchCachedAccountProfile(queryClient, profile);
      if (request.toolIntegrationMode !== undefined || request.mcpSurface !== undefined) {
        invalidateProviderIntegrationQueries(queryClient, profile.profileId);
      }
    },
  });
}

export function useApplyProviderIntegration() {
  const transport = useClusterTransport();
  const queryClient = useQueryClient();
  return useMutation(AccountService.method.applyProviderIntegration, {
    transport,
    onSuccess: (_status, request) => {
      const profileId = request.profileId ?? "";
      if (profileId.length === 0) {
        return;
      }
      invalidateProviderIntegrationQueries(queryClient, profileId);
    },
  });
}

export function useDeleteAccountProfile() {
  const transport = useClusterTransport();
  const queryClient = useQueryClient();
  return useMutation(AccountService.method.deleteAccountProfile, {
    transport,
    onSuccess: (_response, request) => {
      const profileId = request.profileId ?? "";
      if (profileId.length === 0) {
        return;
      }
      removeCachedAccountProfile(queryClient, profileId);
    },
  });
}

export function useCheckAccountStatus() {
  const transport = useClusterTransport();
  const queryClient = useQueryClient();
  return useMutation(AccountService.method.checkAccountStatus, {
    transport,
    onSuccess: (status) => patchCachedAccountStatus(queryClient, status),
  });
}

export function useCheckAllAccountStatuses() {
  const transport = useClusterTransport();
  const queryClient = useQueryClient();
  return useMutation(AccountService.method.checkAllAccountStatuses, {
    transport,
    onSuccess: (response) => {
      for (const status of response.statuses) {
        patchCachedAccountStatus(queryClient, status);
      }
    },
  });
}

export function useImportLocalProviders() {
  const transport = useClusterTransport();
  const queryClient = useQueryClient();
  return useMutation(AccountService.method.importLocalProviders, {
    transport,
    onSuccess: () => {
      void queryClient.invalidateQueries({
        predicate: (query) => {
          const meta = query.queryKey[1];
          return (
            isRecord(meta) &&
            (meta as ConnectQueryMeta).serviceName === "soramux.v1.AccountService" &&
            (meta as ConnectQueryMeta).methodName === "ListAccounts"
          );
        },
      });
    },
  });
}
