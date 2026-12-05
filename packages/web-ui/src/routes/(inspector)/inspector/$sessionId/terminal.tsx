// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { sessionQueryOptions } from "../../../../api/sessions";
import { SessionTerminalPanel } from "../../../../features/inspector/session-terminal-panel";

export const Route = createFileRoute("/(inspector)/inspector/$sessionId/terminal")({
  loader: async ({ context, params }) => {
    await context.queryClient
      .ensureQueryData(sessionQueryOptions(params.sessionId))
      .catch(() => undefined);
  },
  component: InspectorTerminalRoute,
});

function InspectorTerminalRoute() {
  const { sessionId } = Route.useParams();
  return <SessionTerminalPanel sessionId={sessionId} />;
}
