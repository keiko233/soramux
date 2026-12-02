// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionStatus, type Project, type Session } from "@soramux/proto-ts";

export type SessionVisualStatus = "running" | "attention" | "stopped";

interface SessionTreeSession {
  readonly session: Session;
  readonly status: SessionVisualStatus;
}

export interface SessionTreeGroup {
  readonly projectId: string;
  readonly name: string;
  readonly path: string | undefined;
  readonly sessions: readonly SessionTreeSession[];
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

function compareSessions(left: Session, right: Session): number {
  const updated = Number(right.updatedUnixMs - left.updatedUnixMs);
  return updated !== 0 ? updated : left.sessionId.localeCompare(right.sessionId);
}

/**
 * Groups sessions under their registered project, newest first. Sessions with
 * no project—or a project the daemon no longer lists—go into one "No project"
 * group so they are never hidden from the sidebar.
 */
export function buildSessionTree({
  projects,
  sessions,
  pendingAskSessionIds,
}: SessionTreeInput): readonly SessionTreeGroup[] {
  const groups: SessionTreeGroup[] = projects
    .map((project) => ({
      projectId: project.projectId,
      name: project.name || project.repoRoot || project.projectId,
      path: project.repoRoot.length > 0 ? project.repoRoot : undefined,
      sessions: sessions
        .filter((session) => session.projectId === project.projectId)
        .sort(compareSessions)
        .map((session) => ({
          session,
          status: sessionVisualStatus(session, pendingAskSessionIds),
        })),
    }))
    .filter((group) => group.sessions.length > 0);

  const knownProjectIds = new Set(projects.map((project) => project.projectId));
  const unassigned = sessions
    .filter((session) => !knownProjectIds.has(session.projectId))
    .sort(compareSessions)
    .map((session) => ({
      session,
      status: sessionVisualStatus(session, pendingAskSessionIds),
    }));

  if (unassigned.length > 0) {
    groups.push({
      projectId: "",
      name: "No project",
      path: undefined,
      sessions: unassigned,
    });
  }

  return groups;
}
