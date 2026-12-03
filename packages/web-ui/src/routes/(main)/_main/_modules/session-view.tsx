// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentTransport, PtyKind, type Session } from "@soramux/proto-ts";
import { describeConnectError } from "../../../../api/errors";
import { useProjects } from "../../../../api/workspace";
import { EmptyState } from "../../../../components/ui/empty-state";
import { PtyTerminalPanel } from "../../../../features/terminal/pty-terminal-panel";
import { AcpTranscriptPanel } from "../../../../features/transcript/acp-transcript-panel";
import { useMainShell } from "./main-shell";
import { SessionInspectorSlot } from "./session-inspector-slot";
import { SessionStrip } from "./session-strip";
import { useSessionInspector } from "./use-session-inspector";

export function SessionView({
  session,
  onNewSession,
}: {
  readonly session: Session;
  readonly onNewSession: (projectId?: string) => void;
}) {
  const shell = useMainShell();
  const projects = useProjects();
  const inspector = useSessionInspector();
  const projectName = projects.data?.projects.find(
    (project) => project.projectId === session.projectId,
  )?.name;

  return (
    <div className="flex min-h-0 flex-1">
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <SessionStrip
          session={session}
          {...(projectName === undefined ? {} : { projectName })}
          sidebarCollapsed={shell.sidebarCollapsed}
          inspectorOpen={inspector.inspectorOpen}
          onToggleSidebar={shell.toggleSidebar}
          onToggleInspector={inspector.toggleInspector}
          onNewSession={onNewSession}
        />
        <div className="min-h-0 flex-1 overflow-hidden">
          {session.transport === AgentTransport.PTY ? (
            <PtyTerminalPanel session={session} ptyKind={PtyKind.AGENT} />
          ) : session.transport === AgentTransport.TERMINAL ? (
            <PtyTerminalPanel session={session} ptyKind={PtyKind.TERMINAL} />
          ) : (
            <AcpTranscriptPanel session={session} />
          )}
        </div>
      </div>
      {inspector.inspectorOpen ? <SessionInspectorSlot sessionId={session.sessionId} /> : null}
    </div>
  );
}

export function MissingSessionState({ error }: { readonly error?: unknown }) {
  return (
    <div className="flex min-h-0 flex-1 items-center justify-center p-6">
      <EmptyState
        className="max-w-md"
        title="Session not found"
        description={
          error === undefined
            ? "That session is no longer available. Pick another session from the project sidebar."
            : describeConnectError(error)
        }
      />
    </div>
  );
}
