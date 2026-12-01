// SPDX-License-Identifier: AGPL-3.0-or-later

import { useMutation, useQuery } from "@connectrpc/connect-query";
import { AccountService, type AgentProvider } from "@soramux/proto-ts";

export function useAccounts(providerFilter?: AgentProvider) {
  return useQuery(
    AccountService.method.listAccounts,
    providerFilter === undefined || providerFilter === 0 ? {} : { providerFilter },
  );
}

export function useQuotaSnapshots(profileIds: readonly string[]) {
  return useQuery(
    AccountService.method.getQuotaSnapshots,
    profileIds.length === 0 ? {} : { profileIds: [...profileIds] },
  );
}

export function useRefreshQuota() {
  return useMutation(AccountService.method.refreshQuota);
}

export function useUsageSummary(fromUnixMs: bigint, toUnixMs: bigint, profileId?: string) {
  return useQuery(
    AccountService.method.getUsageSummary,
    profileId === undefined || profileId.length === 0
      ? { fromUnixMs, toUnixMs }
      : { fromUnixMs, toUnixMs, profileId },
  );
}

export function useCreateAccountProfile() {
  return useMutation(AccountService.method.createAccountProfile);
}
