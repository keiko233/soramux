// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentTransport, type Session } from "@soramux/proto-ts";
import { Badge } from "../../../../components/ui/badge";
import { StatusDot } from "../../../../components/ui/status-dot";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "../../../../components/ui/tabs";
import {
  PROVIDER_LABEL,
  STATUS_LABEL,
  statusTone,
  transportLabel,
} from "../../../../features/sessions/labels";
import { PtyTerminalPanel } from "../../../../features/terminal/pty-terminal-panel";
import { AcpTranscriptPanel } from "../../../../features/transcript/acp-transcript-panel";
import { WorkspaceInspectorPanel } from "../../../../features/workspace/workspace-inspector-panel";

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

export function SessionWorkspace({ session }: { readonly session: Session }) {
  const isPty = session.transport === AgentTransport.PTY;
  return (
    <div className="flex h-full min-h-0 flex-col overflow-hidden rounded-lg border border-border bg-surface-raised">
      <SessionHeader session={session} />
      <Tabs defaultValue="agent" className="flex min-h-0 flex-1 flex-col">
        <div className="border-b border-border px-3 py-2">
          <TabsList>
            <TabsTrigger value="agent">{isPty ? "Terminal" : "Transcript"}</TabsTrigger>
            <TabsTrigger value="files">Files &amp; Diff</TabsTrigger>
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
