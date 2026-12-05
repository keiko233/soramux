// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { sessionQueryOptions, transcriptQueryOptions } from "../../../../api/sessions";
import { ContextPanel } from "../../../../features/inspector/context-panel";

export const Route = createFileRoute("/(inspector)/inspector/$sessionId/context")({
  loader: async ({ context, params }) => {
    await Promise.all([
      context.queryClient
        .ensureQueryData(sessionQueryOptions(params.sessionId))
        .catch(() => undefined),
      context.queryClient
        .ensureQueryData(transcriptQueryOptions(params.sessionId))
        .catch(() => undefined),
    ]);
  },
  component: InspectorContextRoute,
});

function InspectorContextRoute() {
  const { sessionId } = Route.useParams();
  return <ContextPanel sessionId={sessionId} />;
}
