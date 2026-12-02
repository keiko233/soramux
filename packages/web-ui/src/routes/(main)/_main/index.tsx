// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { useEffect } from "react";
import { MainShell } from "./_modules/main-shell";
import { MainHome } from "./_modules/main-home";
import { useNewSession } from "./_modules/use-session-navigation";

interface MainSearch {
  readonly session?: string;
}

/**
 * The legacy `?session=` URL remains accepted for old links; the new canonical
 * session URL is `/session/$sessionId`.
 */
export const Route = createFileRoute("/(main)/_main/")({
  validateSearch: (search: Record<string, unknown>): MainSearch => {
    const raw = typeof search.session === "string" ? search.session.trim() : "";
    return raw.length > 0 ? { session: raw } : {};
  },
  component: HomePage,
});

function HomePage() {
  const newSession = useNewSession();
  const { session: legacySessionId } = Route.useSearch();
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
      <MainHome />
    </MainShell>
  );
}
