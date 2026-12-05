// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { gitStatusQueryOptions, prStatusQueryOptions } from "../../../../api/workspace";
import { ChangesPanel } from "../../../../features/inspector/changes-panel";

export const Route = createFileRoute("/(inspector)/inspector/$sessionId/changes")({
  loader: async ({ context, params }) => {
    await Promise.all([
      context.queryClient
        .ensureQueryData(gitStatusQueryOptions(params.sessionId))
        .catch(() => undefined),
      context.queryClient
        .ensureQueryData(prStatusQueryOptions(params.sessionId))
        .catch(() => undefined),
    ]);
  },
  component: InspectorChangesRoute,
});

function InspectorChangesRoute() {
  const { sessionId } = Route.useParams();
  return <ChangesPanel sessionId={sessionId} />;
}
