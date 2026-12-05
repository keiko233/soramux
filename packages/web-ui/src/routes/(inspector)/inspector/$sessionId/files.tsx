// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { gitStatusQueryOptions, listDirectoryQueryOptions } from "../../../../api/workspace";
import { WorktreeFileTree } from "../../../../features/inspector/worktree-file-tree";

export const Route = createFileRoute("/(inspector)/inspector/$sessionId/files")({
  loader: async ({ context, params }) => {
    await Promise.all([
      context.queryClient
        .ensureQueryData(listDirectoryQueryOptions(params.sessionId, ""))
        .catch(() => undefined),
      context.queryClient
        .ensureQueryData(gitStatusQueryOptions(params.sessionId))
        .catch(() => undefined),
    ]);
  },
  component: InspectorFilesRoute,
});

function InspectorFilesRoute() {
  const { sessionId } = Route.useParams();
  return <WorktreeFileTree sessionId={sessionId} />;
}
