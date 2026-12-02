// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { clusterInfoQueryOptions } from "../../../api/cluster";
import { ClusterOverviewSection } from "../../../features/settings/cluster-overview-section";

export const Route = createFileRoute("/(settings)/settings/")({
  loader: async ({ context }) => {
    await context.queryClient.ensureQueryData(clusterInfoQueryOptions()).catch(() => undefined);
  },
  component: ClusterOverviewSection,
});
