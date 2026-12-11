// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { projectsQueryOptions } from "../../../api/workspace";
import { AutomationsHubPage } from "../../../features/automations/automations-hub-page";

interface AutomationsSearch {
  readonly projectId?: string;
}

export const Route = createFileRoute("/(settings)/settings/automations")({
  validateSearch: (search: Record<string, unknown>): AutomationsSearch => {
    const raw = typeof search.projectId === "string" ? search.projectId.trim() : "";
    return raw.length > 0 ? { projectId: raw } : {};
  },
  loader: async ({ context }) => {
    await context.queryClient.ensureQueryData(projectsQueryOptions()).catch(() => undefined);
  },
  component: AutomationsSettingsRoute,
});

function AutomationsSettingsRoute() {
  const { projectId } = Route.useSearch();
  const navigate = Route.useNavigate();

  return (
    <AutomationsHubPage
      projectId={projectId ?? ""}
      onProjectChange={(nextProjectId) => {
        void navigate({
          search: nextProjectId.length > 0 ? { projectId: nextProjectId } : {},
          replace: true,
        });
      }}
    />
  );
}
