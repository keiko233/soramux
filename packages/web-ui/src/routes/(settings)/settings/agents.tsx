// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { clusterInfoQueryOptions } from "../../../api/cluster";
import { AgentsSettingsSection } from "../../../features/settings/agents-settings-section";

export const Route = createFileRoute("/(settings)/settings/agents")({
  loader: async ({ context }) => {
    await context.queryClient.ensureQueryData(clusterInfoQueryOptions()).catch(() => undefined);
  },
  component: AgentsSettingsSection,
});
