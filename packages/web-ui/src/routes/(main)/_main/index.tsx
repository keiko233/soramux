// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { Settings } from "lucide-react";
import type { Session } from "@soramux/proto-ts";
import { useSession, useSessions } from "../../../api/sessions";
import { Button } from "../../../components/ui/button";
import { EmptyState } from "../../../components/ui/empty-state";
import {
  AccountQuotaCompact,
  AccountQuotaPanel,
} from "../../../features/accounts/account-quota-panel";
import { NeedsAttentionPanel } from "../../../features/asks/needs-attention-panel";
import { ActiveSessionsPanel } from "../../../features/sessions/active-sessions-panel";
import { useWindowHost } from "../../../platform/window-host-provider";
import { ClusterStatus } from "./_modules/cluster-status";
import { SessionWorkspace } from "./_modules/session-workspace";

interface MainSearch {
  readonly session?: string;
}

export const Route = createFileRoute("/(main)/_main/")({
  validateSearch: (search: Record<string, unknown>): MainSearch => {
    const raw = typeof search.session === "string" ? search.session.trim() : "";
    return raw.length > 0 ? { session: raw } : {};
  },
  component: HomePage,
});

const EMPTY_SESSIONS: readonly Session[] = [];

function HomePage() {
  const sessionsQuery = useSessions(true);
  const { session: requestedSessionId } = Route.useSearch();
  const navigate = Route.useNavigate();
  const { openWindow } = useWindowHost();

  const sessions = sessionsQuery.data?.sessions ?? EMPTY_SESSIONS;
  const effectiveSessionId =
    requestedSessionId !== undefined &&
    sessions.some((session) => session.sessionId === requestedSessionId)
      ? requestedSessionId
      : sessions[0]?.sessionId;
  const selectedSession = useSession(effectiveSessionId);

  const session =
    selectedSession.data ??
    sessions.find((candidate) => candidate.sessionId === effectiveSessionId);

  const selectSession = (sessionId: string) => {
    void navigate({ search: { session: sessionId }, replace: true });
  };

  return (
    <div className="flex h-screen min-h-0 flex-col bg-surface-base text-text-primary">
      <header className="flex h-12 shrink-0 items-center gap-4 border-b border-border bg-surface-raised px-4">
        <div className="flex items-center gap-2">
          <span className="inline-block size-3 rounded-sm bg-accent" aria-hidden="true" />
          <span className="text-sm font-semibold tracking-tight">soramux</span>
          <span className="hidden text-[10px] text-text-muted sm:inline">
            multi-agent workspace
          </span>
        </div>
        <ClusterStatus />
        <div className="ml-auto flex items-center gap-3">
          <AccountQuotaCompact />
          <Button
            variant="ghost"
            size="sm"
            onClick={() => openWindow({ kind: "settings", path: "/settings" })}
          >
            <Settings className="size-3.5" />
            Settings
          </Button>
        </div>
      </header>

      <div className="grid min-h-0 flex-1 grid-cols-[19rem_minmax(0,1fr)] overflow-hidden">
        <aside className="grid min-h-0 grid-rows-[minmax(0,1.1fr)_minmax(0,0.9fr)_minmax(0,1fr)] gap-2 overflow-hidden border-r border-border p-2">
          <ActiveSessionsPanel
            selectedSessionId={effectiveSessionId}
            onSelectSession={selectSession}
          />
          <NeedsAttentionPanel />
          <AccountQuotaPanel />
        </aside>
        <main className="min-h-0 min-w-0 p-2">
          {session ? (
            <SessionWorkspace session={session} />
          ) : (
            <EmptyState
              className="h-full"
              title={sessionsQuery.isPending ? "Loading workspace…" : "Select a session"}
              description={
                sessionsQuery.isError
                  ? "The daemon is unreachable."
                  : "Create a session from the sidebar to see its transcript, terminal, files, and diff."
              }
            />
          )}
        </main>
      </div>
    </div>
  );
}
