// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { useEffect } from "react";
import { parseMainSearch, type MainSearch } from "./_modules/composer-state";
import { MainHome } from "./_modules/main-home";
import { MainShell } from "./_modules/main-shell";
import { useNewSession } from "./_modules/use-session-navigation";

/**
 * The legacy `?session=` URL remains accepted for old links; the canonical
 * session URL is `/session/$sessionId`. `?project=` and `?machine=` preserve
 * the active Home selection across reloads.
 */
export const Route = createFileRoute("/(main)/_main/")({
  validateSearch: (search: Record<string, unknown>): MainSearch => parseMainSearch(search),
  component: HomePage,
});

function HomePage() {
  const newSession = useNewSession();
  const { session: legacySessionId, project, machine } = Route.useSearch();
  const navigate = Route.useNavigate();

  useEffect(() => {
    if (legacySessionId !== undefined) {
      void navigate({
        to: "/session/$sessionId",
        params: { sessionId: legacySessionId },
        replace: true,
      });
    }
  }, [legacySessionId, navigate]);

  return (
    <MainShell onNewSession={newSession}>
      <MainHome
        onNewSession={newSession}
        {...(project === undefined ? {} : { searchProject: project })}
        {...(machine === undefined ? {} : { searchMachine: machine })}
      />
    </MainShell>
  );
}
