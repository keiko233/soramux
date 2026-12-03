// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { useSession } from "../../../api/sessions";
import { MainShell } from "./_modules/main-shell";
import { MissingSessionState, SessionView } from "./_modules/session-view";
import { SessionInspectorSlot } from "./_modules/session-inspector-slot";
import { useNewSession } from "./_modules/use-session-navigation";
import { useSessionInspector } from "./_modules/use-session-inspector";
import { m } from "../../../paraglide/messages.js";

export const Route = createFileRoute("/(main)/_main/session/$sessionId")({
  component: SessionPage,
});

function SessionPage() {
  const { sessionId } = Route.useParams();
  const session = useSession(sessionId);
  const newSession = useNewSession();
  const inspector = useSessionInspector();

  return (
    <MainShell selectedSessionId={sessionId} onNewSession={newSession}>
      {/* The inspector slot lives outside the session conditional so its iframe
          survives session switches (it is retargeted, never remounted). */}
      <div className="flex min-h-0 flex-1 bg-background">
        {session.data === undefined ? (
          session.isError ? (
            <MissingSessionState error={session.error} />
          ) : (
            <div className="flex min-h-0 flex-1 items-center justify-center text-sm text-muted-foreground">
              {m.session_loading()}
            </div>
          )
        ) : (
          <SessionView
            session={session.data}
            inspectorOpen={inspector.inspectorOpen}
            onToggleInspector={inspector.toggleInspector}
            onNewSession={newSession}
          />
        )}
        <SessionInspectorSlot sessionId={sessionId} open={inspector.inspectorOpen} />
      </div>
    </MainShell>
  );
}
