import { Plus, RefreshCw } from "lucide-react";
import { useState } from "react";
import { AgentTransport, SessionStatus } from "@soramux/proto-ts";
import { describeConnectError } from "../../api/errors";
import { useSessions, useStopSession } from "../../api/sessions";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { Card } from "../../components/ui/card";
import { EmptyState } from "../../components/ui/empty-state";
import { StatusDot } from "../../components/ui/status-dot";
import { cn } from "../../components/ui/cn";
import { CreateSessionDialog } from "./create-session-dialog";
import {
  PROVIDER_LABEL,
  STATUS_LABEL,
  sessionSubtitle,
  statusTone,
  transportLabel,
} from "./labels";

interface ActiveSessionsPanelProps {
  readonly selectedSessionId?: string | undefined;
  readonly onSelectSession: (sessionId: string) => void;
}

export function ActiveSessionsPanel({
  selectedSessionId,
  onSelectSession,
}: ActiveSessionsPanelProps) {
  const sessionsQuery = useSessions(true);
  const stopSession = useStopSession();
  const [createOpen, setCreateOpen] = useState(false);
  const sessions = sessionsQuery.data?.sessions ?? [];

  const stop = async (sessionId: string) => {
    try {
      await stopSession.mutateAsync({ sessionId });
    } catch {
      // Errors are surfaced below.
    }
  };

  return (
    <Card className="flex min-h-0 flex-col">
      <header className="flex items-center justify-between gap-2 border-b border-border px-3 py-2">
        <div className="flex items-center gap-2">
          <h2 className="text-xs font-semibold uppercase tracking-wide text-text-secondary">
            Active Sessions
          </h2>
          <Badge tone="neutral">{sessions.length}</Badge>
        </div>
        <div className="flex items-center gap-1">
          <Button
            variant="ghost"
            size="sm"
            aria-label="Refresh sessions"
            onClick={() => void sessionsQuery.refetch()}
          >
            <RefreshCw className="size-3.5" />
          </Button>
          <Button variant="secondary" size="sm" onClick={() => setCreateOpen(true)}>
            <Plus className="size-3.5" />
            New
          </Button>
        </div>
      </header>

      <div className="min-h-0 flex-1 overflow-auto p-2">
        {sessionsQuery.isPending ? (
          <p className="px-2 py-3 text-xs text-text-muted">Loading sessions…</p>
        ) : null}
        {sessionsQuery.isError ? (
          <p className="px-2 py-3 text-xs text-status-failed">
            {describeConnectError(sessionsQuery.error)}
          </p>
        ) : null}
        {!sessionsQuery.isPending && !sessionsQuery.isError && sessions.length === 0 ? (
          <EmptyState
            title="No sessions yet"
            description="Create a session to launch an agent in an isolated worktree."
            action={
              <Button variant="primary" size="sm" onClick={() => setCreateOpen(true)}>
                Create Session
              </Button>
            }
          />
        ) : null}

        <ul className="space-y-1">
          {sessions.map((session) => (
            <li key={session.sessionId}>
              <div
                className={cn(
                  "group flex items-start gap-2 rounded-md border border-transparent px-2 py-2 transition-colors hover:bg-surface-overlay",
                  selectedSessionId === session.sessionId && "border-border bg-surface-overlay",
                )}
              >
                <button
                  type="button"
                  className="min-w-0 flex-1 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus-ring"
                  onClick={() => onSelectSession(session.sessionId)}
                >
                  <span className="flex items-center gap-2">
                    <StatusDot
                      tone={statusTone(session.status)}
                      label={STATUS_LABEL[session.status]}
                    />
                    <span className="truncate text-xs font-medium text-text-primary">
                      {session.title || session.sessionId}
                    </span>
                    <Badge tone={session.transport === AgentTransport.PTY ? "neutral" : "accent"}>
                      {transportLabel(session.transport)}
                    </Badge>
                  </span>
                  <span className="mt-1 flex items-center gap-1.5 pl-4 text-[10px] text-text-muted">
                    <span>{PROVIDER_LABEL[session.provider]}</span>
                    <span aria-hidden="true">·</span>
                    <span className="truncate">{sessionSubtitle(session)}</span>
                  </span>
                  <span className="sr-only">{STATUS_LABEL[session.status]}</span>
                </button>
                {session.status !== SessionStatus.STOPPED ? (
                  <Button
                    variant="ghost"
                    size="sm"
                    className="opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100"
                    onClick={() => void stop(session.sessionId)}
                  >
                    Stop
                  </Button>
                ) : null}
              </div>
            </li>
          ))}
        </ul>
      </div>

      {stopSession.error ? (
        <p className="border-t border-border px-3 py-2 text-[10px] text-status-failed">
          {describeConnectError(stopSession.error)}
        </p>
      ) : null}

      <CreateSessionDialog
        key={createOpen ? "open" : "closed"}
        open={createOpen}
        onOpenChange={setCreateOpen}
        onCreated={(session) => onSelectSession(session.sessionId)}
      />
    </Card>
  );
}
