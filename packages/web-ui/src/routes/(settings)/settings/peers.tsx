// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { clusterInfoQueryOptions, listPeersQueryOptions } from "../../../api/cluster";
import { PeersSettingsSection } from "../../../features/settings/peers-settings-section";

export const Route = createFileRoute("/(settings)/settings/peers")({
  loader: async ({ context }) => {
    await Promise.all([
      context.queryClient.ensureQueryData(clusterInfoQueryOptions()).catch(() => undefined),
      context.queryClient.ensureQueryData(listPeersQueryOptions()).catch(() => undefined),
    ]);
  },
  component: PeersSettingsSection,
});
