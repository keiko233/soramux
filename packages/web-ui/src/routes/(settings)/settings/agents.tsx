// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { clusterInfoQueryOptions } from "../../../api/cluster";
import { AgentProvidersPage } from "../../../features/settings/providers/agent-providers-page";

export const Route = createFileRoute("/(settings)/settings/agents")({
  loader: async ({ context }) => {
    await context.queryClient.ensureQueryData(clusterInfoQueryOptions()).catch(() => undefined);
  },
  component: AgentsRoute,
});

function AgentsRoute() {
  return <AgentProvidersPage addDialogOpen initialTab="registry" />;
}
