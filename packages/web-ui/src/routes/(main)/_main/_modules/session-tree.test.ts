// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AgentProvider,
  AgentTransport,
  ProjectSchema,
  SessionSchema,
  SessionStatus,
} from "@soramux/proto-ts";
import { afterEach, describe, expect, it } from "vitest";
import { applyLocaleLocally } from "../../../../platform/locale";
import { buildSessionTree, sessionVisualStatus } from "./session-tree";

function session(id: string, projectId: string, status: SessionStatus, updatedUnixMs: bigint) {
  return create(SessionSchema, {
    sessionId: id,
    projectId,
    status,
    updatedUnixMs,
    provider: AgentProvider.CLAUDE_CODE,
    transport: AgentTransport.ACP,
  });
}

describe("sessionVisualStatus", () => {
  it("marks pending asks as attention even when the session reports running", () => {
    expect(sessionVisualStatus(session("a", "p", SessionStatus.RUNNING, 1n), new Set(["a"]))).toBe(
      "attention",
    );
  });

  it("marks waiting sessions as attention and idle sessions as stopped", () => {
    expect(sessionVisualStatus(session("a", "p", SessionStatus.WAITING_ASK, 1n))).toBe("attention");
    expect(sessionVisualStatus(session("b", "p", SessionStatus.IDLE, 1n))).toBe("stopped");
  });
});

describe("buildSessionTree", () => {
  afterEach(() => {
    applyLocaleLocally("en");
  });

  it("groups by project, sorts newest first, and keeps orphans under No project", () => {
    const groups = buildSessionTree({
      projects: [
        create(ProjectSchema, { projectId: "p1", name: "soramux", repoRoot: "/repo" }),
        create(ProjectSchema, { projectId: "p2", name: "empty", repoRoot: "/empty" }),
      ],
      sessions: [
        session("a", "p1", SessionStatus.RUNNING, 10n),
        session("b", "p1", SessionStatus.IDLE, 30n),
        session("c", "unknown", SessionStatus.COMPLETED, 20n),
      ],
    });

    expect(groups.map((group) => group.name)).toEqual(["soramux", "empty", "No project"]);
    expect(groups[0]?.sessions.map((entry) => entry.session.sessionId)).toEqual(["b", "a"]);
    expect(groups[1]?.sessions).toEqual([]);
    expect(groups[2]?.sessions.map((entry) => entry.session.sessionId)).toEqual(["c"]);
  });

  it("keeps every registered project even when none have sessions", () => {
    const groups = buildSessionTree({
      projects: [
        create(ProjectSchema, { projectId: "p1", name: "alpha", repoRoot: "/alpha" }),
        create(ProjectSchema, { projectId: "p2", name: "beta", repoRoot: "/beta" }),
      ],
      sessions: [],
    });
    expect(groups.map((group) => group.name)).toEqual(["alpha", "beta"]);
  });

  it("labels the orphan group in the active locale", () => {
    applyLocaleLocally("zh");
    const groups = buildSessionTree({
      projects: [],
      sessions: [session("a", "unknown", SessionStatus.RUNNING, 1n)],
    });
    expect(groups.map((group) => group.name)).toEqual(["无项目"]);
  });
});
