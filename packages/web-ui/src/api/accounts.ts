// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, useMutation, useQuery } from "@connectrpc/connect-query";
import type { QueryClient } from "@tanstack/react-query";
import { useQueryClient } from "@tanstack/react-query";
import {
  AccountAuthState,
  AccountService,
  type AccountProfile,
  type AccountStatus,
  type AgentProvider,
} from "@soramux/proto-ts";
import { getActiveClusterId, isClusterQueryKey } from "./cluster-selection";
import { getClusterTransport, useClusterTransport } from "./transport";

interface ConnectQueryMeta {
  readonly serviceName?: string;
  readonly methodName?: string;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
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

export function useCreateAccountProfile() {
  const transport = useClusterTransport();
  return useMutation(AccountService.method.createAccountProfile, { transport });
}

export function useUpdateAccountProfile() {
  const transport = useClusterTransport();
  const queryClient = useQueryClient();
  return useMutation(AccountService.method.updateAccountProfile, {
    transport,
    onSuccess: (profile) => patchCachedAccountProfile(queryClient, profile),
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
