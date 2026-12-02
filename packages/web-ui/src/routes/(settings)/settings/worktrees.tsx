// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { projectsQueryOptions } from "../../../api/workspace";
import { WorktreesSettingsSection } from "../../../features/settings/worktrees-settings-section";

interface WorktreesSearch {
  readonly projectId?: string;
}

export const Route = createFileRoute("/(settings)/settings/worktrees")({
  validateSearch: (search: Record<string, unknown>): WorktreesSearch => {
    const raw = typeof search.projectId === "string" ? search.projectId.trim() : "";
    return raw.length > 0 ? { projectId: raw } : {};
  },
  loader: async ({ context }) => {
    await context.queryClient.ensureQueryData(projectsQueryOptions()).catch(() => undefined);
  },
  component: WorktreesSettingsRoute,
});

function WorktreesSettingsRoute() {
  const { projectId } = Route.useSearch();
  const navigate = Route.useNavigate();

  return (
    <WorktreesSettingsSection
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
