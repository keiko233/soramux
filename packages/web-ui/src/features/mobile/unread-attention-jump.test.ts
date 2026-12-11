// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import { SessionSchema, SessionStatus } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import { countAttentionSessions, selectNextAttentionSession } from "./unread-attention-jump";

function makeSession(
  sessionId: string,
  status: SessionStatus,
  updatedUnixMs: bigint,
  archived = false,
) {
  return create(SessionSchema, {
    sessionId,
    status,
    updatedUnixMs,
    archived,
  });
}

describe("unread-attention-jump", () => {
  it("prioritizes WAITING_ASK oldest-first before FAILED and skips archived/running sessions", () => {
    const sessions = [
      makeSession("s-running", SessionStatus.RUNNING, 100n),
      makeSession("s-failed", SessionStatus.FAILED, 50n),
      makeSession("s-ask-newer", SessionStatus.WAITING_ASK, 300n),
      makeSession("s-ask-older", SessionStatus.WAITING_ASK, 200n),
      makeSession("s-archived", SessionStatus.WAITING_ASK, 10n, true),
    ];

    expect(countAttentionSessions(sessions)).toBe(3);
    expect(selectNextAttentionSession(sessions)?.sessionId).toBe("s-ask-older");
    expect(selectNextAttentionSession(sessions, "s-ask-older")?.sessionId).toBe("s-ask-newer");
    expect(selectNextAttentionSession(sessions, "s-ask-newer")?.sessionId).toBe("s-failed");
    expect(selectNextAttentionSession(sessions, "s-failed")?.sessionId).toBe("s-ask-older");
  });

  it("returns undefined when no sessions require operator attention", () => {
    const sessions = [
      makeSession("s-idle", SessionStatus.IDLE, 100n),
      makeSession("s-running", SessionStatus.RUNNING, 200n),
    ];
    expect(countAttentionSessions(sessions)).toBe(0);
    expect(selectNextAttentionSession(sessions)).toBeUndefined();
  });
});
