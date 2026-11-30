import { SessionStatus } from "@soramux/proto-ts";
import { useActiveSessions } from "../../api/sessions";
import { Button } from "../../components/ui/Button";

const STATUS_LABEL: Record<SessionStatus, string> = {
  [SessionStatus.UNSPECIFIED]: "unknown",
  [SessionStatus.STARTING]: "starting",
  [SessionStatus.RUNNING]: "running",
  [SessionStatus.WAITING_ASK]: "waiting",
  [SessionStatus.RATE_LIMITED]: "rate-limited",
  [SessionStatus.PAUSED]: "paused",
  [SessionStatus.COMPLETED]: "completed",
  [SessionStatus.FAILED]: "failed",
  [SessionStatus.STOPPED]: "stopped",
  [SessionStatus.IDLE]: "idle",
};

export function ActiveSessionsPanel() {
  const { data, isPending, isError, refetch } = useActiveSessions();
  const sessions = data?.sessions ?? [];

  return (
    <section className="rounded-lg border border-border bg-surface-raised p-4">
      <header className="mb-2 flex items-center justify-between">
        <h2 className="text-sm font-semibold text-text-primary">Active Sessions</h2>
        <Button onClick={() => void refetch()}>Refresh</Button>
      </header>
      {isPending ? <p className="text-xs text-text-muted">Loading…</p> : null}
      {isError ? <p className="text-xs text-status-failed">Daemon unavailable</p> : null}
      {!isPending && !isError && sessions.length === 0 ? (
        <p className="text-xs text-text-muted">No active sessions.</p>
      ) : null}
      <ul className="space-y-1 text-xs">
        {sessions.map((session) => (
          <li key={session.sessionId} className="flex items-center justify-between gap-2">
            <span className="truncate text-text-primary">{session.title || session.sessionId}</span>
            <span className="text-text-secondary">{STATUS_LABEL[session.status]}</span>
          </li>
        ))}
      </ul>
    </section>
  );
}
