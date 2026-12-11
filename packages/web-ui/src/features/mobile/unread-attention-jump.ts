// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionStatus, type Session } from "@soramux/proto-ts";

function attentionPriority(session: Session): number | undefined {
  if (session.archived) {
    return undefined;
  }
  if (session.status === SessionStatus.WAITING_ASK) {
    return 0;
  }
  if (session.status === SessionStatus.FAILED) {
    return 1;
  }
  return undefined;
}

function rankAttentionSessions(sessions: readonly Session[]): Session[] {
  const candidates = sessions.filter((session) => attentionPriority(session) !== undefined);
  return [...candidates].sort((left, right) => {
    const leftPriority = attentionPriority(left) ?? 99;
    const rightPriority = attentionPriority(right) ?? 99;
    if (leftPriority !== rightPriority) {
      return leftPriority - rightPriority;
    }
    if (left.updatedUnixMs !== right.updatedUnixMs) {
      return left.updatedUnixMs < right.updatedUnixMs ? -1 : 1;
    }
    return left.sessionId.localeCompare(right.sessionId);
  });
}

export function countAttentionSessions(sessions: readonly Session[]): number {
  return rankAttentionSessions(sessions).length;
}

export function selectNextAttentionSession(
  sessions: readonly Session[],
  currentSessionId?: string,
): Session | undefined {
  const ordered = rankAttentionSessions(sessions);
  if (ordered.length === 0) {
    return undefined;
  }
  if (currentSessionId === undefined) {
    return ordered[0];
  }
  const currentIndex = ordered.findIndex((session) => session.sessionId === currentSessionId);
  if (currentIndex === -1) {
    return ordered[0];
  }
  return ordered[(currentIndex + 1) % ordered.length];
}
