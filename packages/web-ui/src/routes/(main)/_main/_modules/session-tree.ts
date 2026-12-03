// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionStatus, type Project, type Session } from "@soramux/proto-ts";
import { m } from "../../../../paraglide/messages.js";

export type SessionVisualStatus = "running" | "attention" | "stopped";

interface SessionTreeSession {
  readonly session: Session;
  readonly status: SessionVisualStatus;
}

export interface SessionTreeEntry extends SessionTreeSession {
  readonly children: readonly SessionTreeEntry[];
  readonly descendantCount: number;
  readonly runningChildCount: number;
}

export interface SessionTreeGroup {
  readonly projectId: string;
  readonly name: string;
  readonly path: string | undefined;
  readonly sessions: readonly SessionTreeEntry[];
}

export interface SessionTreeInput {
  readonly projects: readonly Project[];
  readonly sessions: readonly Session[];
  readonly pendingAskSessionIds?: ReadonlySet<string>;
}

export function sessionVisualStatus(
  session: Session,
  pendingAskSessionIds?: ReadonlySet<string>,
): SessionVisualStatus {
  if (pendingAskSessionIds?.has(session.sessionId) === true) {
    return "attention";
  }
  switch (session.status) {
    case SessionStatus.RUNNING:
    case SessionStatus.STARTING:
      return "running";
    case SessionStatus.WAITING_ASK:
      return "attention";
    default:
      return "stopped";
  }
}

function sessionIsRunning(session: Session): boolean {
  return session.status === SessionStatus.RUNNING || session.status === SessionStatus.STARTING;
}

function compareSessions(left: Session, right: Session): number {
  const updated = Number(right.updatedUnixMs - left.updatedUnixMs);
  return updated !== 0 ? updated : left.sessionId.localeCompare(right.sessionId);
}

function buildEntries(
  sessions: readonly Session[],
  pendingAskSessionIds?: ReadonlySet<string>,
): readonly SessionTreeEntry[] {
  const byId = new Map(sessions.map((session) => [session.sessionId, session]));
  const childrenByParent = new Map<string, Session[]>();
  const topLevel: Session[] = [];

  for (const session of sessions) {
    const parent = session.parentSessionId;
    if (parent.length === 0 || !byId.has(parent) || parent === session.sessionId) {
      topLevel.push(session);
      continue;
    }
    const siblings = childrenByParent.get(parent) ?? [];
    siblings.push(session);
    childrenByParent.set(parent, siblings);
  }

  const buildEntry = (session: Session, ancestors: ReadonlySet<string>): SessionTreeEntry => {
    const nextAncestors = new Set(ancestors);
    nextAncestors.add(session.sessionId);
    const children = (childrenByParent.get(session.sessionId) ?? [])
      .filter((child) => !nextAncestors.has(child.sessionId))
      .sort(compareSessions)
      .map((child) => buildEntry(child, nextAncestors));
    const descendantCount = children.reduce((count, child) => count + 1 + child.descendantCount, 0);
    return {
      session,
      status: sessionVisualStatus(session, pendingAskSessionIds),
      children,
      descendantCount,
      runningChildCount: children.filter((child) => sessionIsRunning(child.session)).length,
    };
  };

  return topLevel.sort(compareSessions).map((session) => buildEntry(session, new Set()));
}

/**
 * Groups sessions under every registered project, newest first. Projects with
 * no sessions still produce a group so they stay visible in the sidebar.
 * Sessions with no project—or a project the daemon no longer lists—go into one
 * "No project" group so they are never hidden.
 *
 * Child sessions (`parentSessionId` set and present in the input) are nested
 * under their parent rather than repeated at the top level. Orphans fall back
 * to the top level so a child is never hidden.
 */
export function buildSessionTree({
  projects,
  sessions,
  pendingAskSessionIds,
}: SessionTreeInput): readonly SessionTreeGroup[] {
  const entries = buildEntries(sessions, pendingAskSessionIds);
  const groups: SessionTreeGroup[] = projects.map((project) => ({
    projectId: project.projectId,
    name: project.name || project.repoRoot || project.projectId,
    path: project.repoRoot.length > 0 ? project.repoRoot : undefined,
    sessions: entries.filter((entry) => entry.session.projectId === project.projectId),
  }));

  const knownProjectIds = new Set(projects.map((project) => project.projectId));
  const unassigned = entries.filter((entry) => !knownProjectIds.has(entry.session.projectId));

  if (unassigned.length > 0) {
    groups.push({
      projectId: "",
      name: m.sidebar_no_project_group(),
      path: undefined,
      sessions: unassigned,
    });
  }

  return groups;
}
