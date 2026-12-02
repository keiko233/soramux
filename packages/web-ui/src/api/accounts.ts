// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, useMutation, useQuery } from "@connectrpc/connect-query";
import { AccountService, type AgentProvider } from "@soramux/proto-ts";
import { getActiveClusterId } from "./cluster-selection";
import { getClusterTransport, useClusterTransport } from "./transport";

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

export function useRefreshQuota() {
  const transport = useClusterTransport();
  return useMutation(AccountService.method.refreshQuota, { transport });
}

export function useUsageSummary(fromUnixMs: bigint, toUnixMs: bigint, profileId?: string) {
  const transport = useClusterTransport();
  return useQuery(
    AccountService.method.getUsageSummary,
    profileId === undefined || profileId.length === 0
      ? { fromUnixMs, toUnixMs }
      : { fromUnixMs, toUnixMs, profileId },
    { transport },
  );
}

export function useCreateAccountProfile() {
  const transport = useClusterTransport();
  return useMutation(AccountService.method.createAccountProfile, { transport });
}
