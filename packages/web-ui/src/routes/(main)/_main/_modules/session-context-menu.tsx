// SPDX-License-Identifier: AGPL-3.0-or-later

import type { Session } from "@soramux/proto-ts";
import type { ReactNode } from "react";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "../../../../components/ui/context-menu";
import { m } from "../../../../paraglide/messages.js";
import type { SessionTreeEntry } from "./session-tree";

/** Actions the sidebar can run on a session; owned by `ProjectSidebar`. */
export interface SessionMenuActions {
  readonly cancelPrompt: (sessionId: string) => void;
  readonly copy: (value: string) => void;
  readonly rename: (session: Session) => void;
  readonly setArchived: (session: Session, archived: boolean) => void;
  readonly remove: (session: Session) => void;
}

export function SessionContextMenuContent({
  entry,
  actions,
}: {
  readonly entry: SessionTreeEntry;
  readonly actions: SessionMenuActions;
}) {
  const { session } = entry;
  const running = entry.status === "running";
  return (
    <ContextMenuContent className="w-52">
      <ContextMenuItem onSelect={() => actions.rename(session)}>
        {m.session_context_rename()}
      </ContextMenuItem>
      <ContextMenuItem
        disabled={running && !session.archived}
        onSelect={() => actions.setArchived(session, !session.archived)}
      >
        {session.archived ? m.session_context_restore() : m.session_context_archive()}
      </ContextMenuItem>
      <ContextMenuItem disabled={!running} onSelect={() => actions.cancelPrompt(session.sessionId)}>
        {m.session_context_cancel_prompt()}
      </ContextMenuItem>
      <ContextMenuSeparator />
      <ContextMenuItem onSelect={() => actions.copy(session.sessionId)}>
        {m.session_context_copy_id()}
      </ContextMenuItem>
      <ContextMenuItem
        disabled={session.workingDir.length === 0}
        onSelect={() => actions.copy(session.workingDir)}
      >
        {m.session_context_copy_path()}
      </ContextMenuItem>
      <ContextMenuItem
        disabled={session.gitBranch.length === 0}
        onSelect={() => actions.copy(session.gitBranch)}
      >
        {m.session_context_copy_branch()}
      </ContextMenuItem>
      <ContextMenuSeparator />
      <ContextMenuItem variant="destructive" onSelect={() => actions.remove(session)}>
        {m.session_context_delete()}
      </ContextMenuItem>
    </ContextMenuContent>
  );
}

/** Wraps a single session-row element (e.g. a `Link`) with a right-click menu. */
export function SessionContextMenu({
  entry,
  actions,
  children,
}: {
  readonly entry: SessionTreeEntry;
  readonly actions: SessionMenuActions;
  readonly children: ReactNode;
}) {
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>{children}</ContextMenuTrigger>
      <SessionContextMenuContent entry={entry} actions={actions} />
    </ContextMenu>
  );
}
