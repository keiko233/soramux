// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { PtyKind } from "@soramux/proto-ts";
import { describeConnectError } from "../../../../api/errors";
import { sessionQueryOptions, useSession } from "../../../../api/sessions";
import { EmptyState } from "../../../../components/ui/empty-state";
import { PtyTerminalPanel } from "../../../../features/terminal/pty-terminal-panel";
import { m } from "../../../../paraglide/messages.js";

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
  const session = useSession(sessionId);

  if (session.isPending) {
    return (
      <div className="flex min-h-0 flex-1 items-center justify-center bg-side p-6 text-xs text-tx3">
        {m.inspector_loading_terminal()}
      </div>
    );
  }
  if (session.isError || session.data === undefined) {
    return (
      <div className="flex min-h-0 flex-1 items-center justify-center bg-side p-5">
        <EmptyState
          title={m.inspector_terminal_unavailable()}
          description={
            session.error === null || session.error === undefined
              ? m.inspector_terminal_unavailable_description()
              : describeConnectError(session.error)
          }
        />
      </div>
    );
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col bg-side">
      <PtyTerminalPanel session={session.data} ptyKind={PtyKind.TERMINAL} />
    </div>
  );
}
