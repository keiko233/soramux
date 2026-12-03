// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { useSession } from "../../../api/sessions";
import { MainShell } from "./_modules/main-shell";
import { MissingSessionState, SessionView } from "./_modules/session-view";
import { useNewSession } from "./_modules/use-session-navigation";
import { m } from "../../../paraglide/messages.js";

export const Route = createFileRoute("/(main)/_main/session/$sessionId")({
  component: SessionPage,
});

function SessionPage() {
  const { sessionId } = Route.useParams();
  const session = useSession(sessionId);
  const newSession = useNewSession();

  return (
    <MainShell selectedSessionId={sessionId} onNewSession={newSession}>
      {session.data === undefined ? (
        session.isError ? (
          <MissingSessionState error={session.error} />
        ) : (
          <div className="flex min-h-0 flex-1 items-center justify-center text-sm text-muted-foreground">
            {m.session_loading()}
          </div>
        )
      ) : (
        <SessionView session={session.data} onNewSession={newSession} />
      )}
    </MainShell>
  );
}
