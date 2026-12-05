// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentTransport, PtyKind, type Session } from "@soramux/proto-ts";
import { useNavigate } from "@tanstack/react-router";
import SearchIcon from "~icons/solar/magnifer-linear";
import { describeConnectError } from "../../../../api/errors";
import { useProjects } from "../../../../api/workspace";
import { Button } from "../../../../components/ui/button";
import { EmptyState } from "../../../../components/ui/empty-state";
import { PtyTerminalPanel } from "../../../../features/terminal/pty-terminal-panel";
import { AcpTranscriptPanel } from "../../../../features/transcript/acp-transcript-panel";
import type { DockPanelKind } from "../../../../features/dock/dock-types";
import { m } from "../../../../paraglide/messages.js";
import { useMainShell } from "./main-shell";
import { SessionStrip } from "./session-strip";

export function SessionHeader({
  session,
  inspectorOpen,
  onToggleInspector,
  onOpenPanel,
  onNewSession,
}: {
  readonly session: Session;
  readonly inspectorOpen: boolean;
  readonly onToggleInspector: () => void;
  readonly onOpenPanel: (kind: DockPanelKind) => void;
  readonly onNewSession: (projectId?: string) => void;
}) {
  const shell = useMainShell();
  const projects = useProjects();
  const projectName = projects.data?.projects.find(
    (project) => project.projectId === session.projectId,
  )?.name;

  return (
    <div className="flex shrink-0 flex-col">
      <SessionStrip
        session={session}
        {...(projectName === undefined ? {} : { projectName })}
        sidebarCollapsed={shell.sidebarCollapsed}
        inspectorOpen={inspectorOpen}
        onToggleSidebar={shell.toggleSidebar}
        onToggleInspector={onToggleInspector}
        onOpenPanel={onOpenPanel}
        onNewSession={onNewSession}
      />
    </div>
  );
}

/** Transcript / terminal panel body hosted inside `DockWorkspace`. */
export function SessionBody({ session }: { readonly session: Session }) {
  return (
    <div className="flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
      {session.transport === AgentTransport.PTY ? (
        <PtyTerminalPanel session={session} ptyKind={PtyKind.AGENT} />
      ) : session.transport === AgentTransport.TERMINAL ? (
        <PtyTerminalPanel session={session} ptyKind={PtyKind.TERMINAL} />
      ) : (
        <AcpTranscriptPanel session={session} />
      )}
    </div>
  );
}

export function MissingSessionState({ error }: { readonly error?: unknown }) {
  const navigate = useNavigate();
  return (
    <div className="flex min-h-0 flex-1 items-center justify-center p-6">
      <EmptyState
        className="max-w-md"
        icon={<SearchIcon className="size-5" aria-hidden="true" />}
        title={m.session_not_found_title()}
        description={
          error === undefined ? m.session_not_found_description() : describeConnectError(error)
        }
        action={
          <Button size="sm" className="mt-2" onClick={() => void navigate({ to: "/" })}>
            {m.session_go_home()}
          </Button>
        }
      />
    </div>
  );
}
