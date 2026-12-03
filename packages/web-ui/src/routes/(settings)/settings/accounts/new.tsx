// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { AgentProvidersPage } from "../../../../features/settings/providers/agent-providers-page";

export const Route = createFileRoute("/(settings)/settings/accounts/new")({
  component: NewAgentProviderRoute,
});

function NewAgentProviderRoute() {
  const navigate = Route.useNavigate();
  return (
    <AgentProvidersPage
      addDialogOpen
      initialTab="builtin"
      onAddDialogOpenChange={(open) => {
        if (!open) {
          void navigate({ to: "/settings/accounts" });
        }
      }}
    />
  );
}
