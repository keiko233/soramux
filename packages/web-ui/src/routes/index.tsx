import { createFileRoute } from "@tanstack/react-router";
import { Boxes, Settings2 } from "lucide-react";
import { useState } from "react";
import { AgentTransport, type Session } from "@soramux/proto-ts";
import { useClusterInfo } from "../api/cluster";
import { LOCAL_CLUSTER_ID, useActiveClusterId } from "../api/cluster-selection";
import { useSession, useSessions } from "../api/sessions";
import { AccountQuotaCompact, AccountQuotaPanel } from "../features/accounts/AccountQuotaPanel";
import { AdvancedDrawer } from "../features/advanced/AdvancedDrawer";
import { NeedsAttentionPanel } from "../features/asks/NeedsAttentionPanel";
import { ActiveSessionsPanel } from "../features/sessions/ActiveSessionsPanel";
import {
  PROVIDER_LABEL,
  STATUS_LABEL,
  statusTone,
  transportLabel,
} from "../features/sessions/labels";
import { AcpTranscriptPanel } from "../features/transcript/AcpTranscriptPanel";
import { PtyTerminalPanel } from "../features/terminal/PtyTerminalPanel";
import { WorkspaceInspectorPanel } from "../features/workspace/WorkspaceInspectorPanel";
import { Badge } from "../components/ui/Badge";
import { Button } from "../components/ui/Button";
import { EmptyState } from "../components/ui/EmptyState";
import { StatusDot } from "../components/ui/StatusDot";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "../components/ui/Tabs";

export const Route = createFileRoute("/")({
  component: HomePage,
});

const EMPTY_SESSIONS: readonly Session[] = [];

function ClusterStatus() {
  const cluster = useClusterInfo();
  const activeClusterId = useActiveClusterId();
  const isRemote = activeClusterId !== LOCAL_CLUSTER_ID;
  const remoteBadge = isRemote ? (
    <Badge tone="accent" className="gap-1">
      <Boxes className="size-2.5" aria-hidden="true" />
      {activeClusterId}
    </Badge>
  ) : null;
  if (cluster.isPending) {
    return (
      <span className="flex items-center gap-1.5 text-[10px] text-text-muted">
        <StatusDot tone="idle" label="Connecting to daemon" />
        Connecting…
        {remoteBadge}
      </span>
    );
  }
  if (cluster.isError) {
    return (
      <span className="flex items-center gap-1.5 text-[10px] text-status-failed">
        <StatusDot tone="failed" label="Daemon offline" />
        Daemon offline
        {remoteBadge}
      </span>
    );
  }
  return (
    <span className="flex items-center gap-1.5 text-[10px] text-text-secondary">
      <StatusDot tone="running" label="Daemon connected" />
      {cluster.data?.self?.displayName || "Local cluster"}
      {cluster.data?.daemonVersion ? (
        <span className="text-text-muted">v{cluster.data.daemonVersion}</span>
      ) : null}
      {remoteBadge}
    </span>
  );
}

function SessionHeader({ session }: { readonly session: Session }) {
  return (
    <header className="flex flex-wrap items-center gap-2 border-b border-border px-3 py-2">
      <StatusDot tone={statusTone(session.status)} label={STATUS_LABEL[session.status]} />
      <h2 className="min-w-0 truncate text-sm font-semibold text-text-primary">
        {session.title || session.sessionId}
      </h2>
      <Badge tone="neutral">{PROVIDER_LABEL[session.provider]}</Badge>
      <Badge tone={session.transport === AgentTransport.PTY ? "neutral" : "accent"}>
        {transportLabel(session.transport)}
      </Badge>
      <span className="text-[10px] text-text-muted">
        {session.gitBranch || "no branch"} · {session.isWorktree ? "worktree" : "workspace"}
      </span>
      <span className="ml-auto font-mono text-[10px] text-text-muted">{session.sessionId}</span>
    </header>
  );
}

function SessionWorkspace({ session }: { readonly session: Session }) {
  const isPty = session.transport === AgentTransport.PTY;
  return (
    <div className="flex h-full min-h-0 flex-col overflow-hidden rounded-lg border border-border bg-surface-raised">
      <SessionHeader session={session} />
      <Tabs defaultValue="agent" className="flex min-h-0 flex-1 flex-col">
        <div className="border-b border-border px-3 py-2">
          <TabsList>
            <TabsTrigger value="agent">{isPty ? "Terminal" : "Transcript"}</TabsTrigger>
            <TabsTrigger value="files">Files & Diff</TabsTrigger>
          </TabsList>
        </div>
        <TabsContent value="agent" className="min-h-0 flex-1">
          {isPty ? (
            <PtyTerminalPanel session={session} />
          ) : (
            <AcpTranscriptPanel session={session} />
          )}
        </TabsContent>
        <TabsContent value="files" className="min-h-0 flex-1">
          <WorkspaceInspectorPanel session={session} />
        </TabsContent>
      </Tabs>
    </div>
  );
}

function HomePage() {
  const sessionsQuery = useSessions(true);
  const activeClusterId = useActiveClusterId();
  const [selection, setSelection] = useState<
    { readonly clusterId: string; readonly sessionId: string } | undefined
  >(undefined);
  const [advancedOpen, setAdvancedOpen] = useState(false);

  const sessions = sessionsQuery.data?.sessions ?? EMPTY_SESSIONS;
  const selectedSessionId =
    selection?.clusterId === activeClusterId ? selection.sessionId : undefined;
  const effectiveSessionId =
    selectedSessionId !== undefined &&
    sessions.some((session) => session.sessionId === selectedSessionId)
      ? selectedSessionId
      : sessions[0]?.sessionId;
  const selectedSession = useSession(effectiveSessionId);

  const session =
    selectedSession.data ??
    sessions.find((candidate) => candidate.sessionId === effectiveSessionId);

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
          <Button variant="ghost" size="sm" onClick={() => setAdvancedOpen(true)}>
            <Settings2 className="size-3.5" />
            Advanced
          </Button>
        </div>
      </header>

      <div className="grid min-h-0 flex-1 grid-cols-[19rem_minmax(0,1fr)] overflow-hidden">
        <aside className="grid min-h-0 grid-rows-[minmax(0,1.1fr)_minmax(0,0.9fr)_minmax(0,1fr)] gap-2 overflow-hidden border-r border-border p-2">
          <ActiveSessionsPanel
            selectedSessionId={effectiveSessionId}
            onSelectSession={(sessionId) => setSelection({ clusterId: activeClusterId, sessionId })}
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

      <AdvancedDrawer open={advancedOpen} onOpenChange={setAdvancedOpen} />
    </div>
  );
}
