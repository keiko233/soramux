// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  RaceContenderStatusSchema,
  RuntimeKind,
  RuntimeMode,
  SessionStatus,
  TaskTicketState,
} from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import {
  analyzeTicketDag,
  deriveIssueWorktreeBranch,
  describeCronExpression,
  isHostFullAccessBlocked,
  rankRaceContenders,
  suggestCrossProviderReviewer,
} from "./automation-logic";

describe("automation-logic", () => {
  it("validates 5-field cron expressions and formats previews", () => {
    const weekday = describeCronExpression("0 9 * * 1-5", "America/Los_Angeles");
    expect(weekday.valid).toBe(true);
    expect(weekday.summary).toBe("At 09:00 · Mon–Fri · America/Los_Angeles");

    const interval = describeCronExpression("*/15 * * * 7", "");
    expect(interval.valid).toBe(true);
    expect(interval.summary).toBe("Every 15m · Sun · UTC");

    expect(describeCronExpression("0 9 * *", "UTC").valid).toBe(false);
    expect(describeCronExpression("60 9 * * *", "UTC").valid).toBe(false);
    expect(describeCronExpression("*/0 * * * *", "UTC").valid).toBe(false);
    expect(describeCronExpression("0 18-9 * * *", "UTC").valid).toBe(false);
  });

  it("blocks Full Access only on Host or unspecified runtime kinds", () => {
    expect(isHostFullAccessBlocked(RuntimeKind.HOST, RuntimeMode.FULL_ACCESS)).toBe(true);
    expect(isHostFullAccessBlocked(RuntimeKind.UNSPECIFIED, RuntimeMode.FULL_ACCESS)).toBe(true);
    expect(isHostFullAccessBlocked(RuntimeKind.HOST, RuntimeMode.APPROVAL_REQUIRED)).toBe(false);
    expect(isHostFullAccessBlocked(RuntimeKind.PODMAN, RuntimeMode.FULL_ACCESS)).toBe(false);
    expect(isHostFullAccessBlocked(RuntimeKind.DOCKER, RuntimeMode.FULL_ACCESS)).toBe(false);
  });

  it("analyzes TaskSpec DAG topological order, readiness, and dependency cycles", () => {
    const valid = analyzeTicketDag([
      {
        ticketId: "core",
        dependsOnTicketIds: [],
        state: TaskTicketState.APPROVED,
      },
      {
        ticketId: "daemon",
        dependsOnTicketIds: ["core"],
        state: TaskTicketState.PENDING,
      },
      {
        ticketId: "webui",
        dependsOnTicketIds: ["core", "daemon"],
        state: TaskTicketState.PENDING,
      },
    ]);
    expect(valid.valid).toBe(true);
    expect(valid.topologicalOrder).toEqual(["core", "daemon", "webui"]);
    expect(valid.readinessById).toEqual({
      core: "completed",
      daemon: "ready",
      webui: "blocked",
    });

    const cyclic = analyzeTicketDag([
      {
        ticketId: "a",
        dependsOnTicketIds: ["b"],
        state: TaskTicketState.PENDING,
      },
      {
        ticketId: "b",
        dependsOnTicketIds: ["a"],
        state: TaskTicketState.PENDING,
      },
    ]);
    expect(cyclic.valid).toBe(false);
    expect(cyclic.error).toContain("cycle");
  });

  it("suggests a distinct cross-provider reviewer and derives issue worktree branches", () => {
    expect(suggestCrossProviderReviewer("claude_code", ["claude_code", "codex"])).toBe("codex");
    expect(suggestCrossProviderReviewer("codex", ["codex"])).toBe("claude_code");
    expect(deriveIssueWorktreeBranch("ACME-412", "Fix flaky SQLite pool!")).toBe(
      "fix/acme-412-fix-flaky-sqlite-pool",
    );
  });

  it("ranks Race Mode contenders by verification pass, status, duration, and cost", () => {
    const slowPassing = create(RaceContenderStatusSchema, {
      sessionId: "s-pass-slow",
      providerId: "codex",
      status: SessionStatus.IDLE,
      durationMs: 25_000n,
      verificationExitCode: 0,
      estimatedApiUsd: 0.25,
      insertions: 40,
      deletions: 10,
    });
    const fastPassing = create(RaceContenderStatusSchema, {
      sessionId: "s-pass-fast",
      providerId: "claude_code",
      status: SessionStatus.IDLE,
      durationMs: 12_000n,
      verificationExitCode: 0,
      estimatedApiUsd: 0.3,
      insertions: 35,
      deletions: 8,
    });
    const failingFast = create(RaceContenderStatusSchema, {
      sessionId: "s-fail-fast",
      providerId: "opencode",
      status: SessionStatus.IDLE,
      durationMs: 5_000n,
      verificationExitCode: 1,
      estimatedApiUsd: 0.05,
      insertions: 10,
      deletions: 2,
    });

    const ranked = rankRaceContenders([slowPassing, failingFast, fastPassing]);
    expect(ranked.map((entry) => entry.contender.sessionId)).toEqual([
      "s-pass-fast",
      "s-pass-slow",
      "s-fail-fast",
    ]);
    expect(ranked[0]?.rank).toBe(1);
    expect(ranked[2]?.rank).toBe(3);
  });
});
