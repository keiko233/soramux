// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { accountsQueryOptions, quotaSnapshotsQueryOptions } from "../../../../api/accounts";
import { AccountsListSection } from "../../../../features/settings/accounts-settings-section";

export const Route = createFileRoute("/(settings)/settings/accounts/")({
  loader: async ({ context }) => {
    await Promise.all([
      context.queryClient.ensureQueryData(accountsQueryOptions()).catch(() => undefined),
      context.queryClient.ensureQueryData(quotaSnapshotsQueryOptions([])).catch(() => undefined),
    ]);
  },
  component: AccountsListSection,
});
