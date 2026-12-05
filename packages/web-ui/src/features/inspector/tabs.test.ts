// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AcpUpdateSchema,
  DaemonEventSchema,
  PromptStopReason,
  PromptTurnEndedSchema,
  SessionSchema,
  WorkspaceInvalidatedSchema,
  WorkspaceInvalidationKind,
} from "@soramux/proto-ts";
import { afterEach, describe, expect, it } from "vitest";
import { applyLocaleLocally } from "../../platform/locale";
import {
  findInspectorTab,
  INSPECTOR_TABS,
  inspectorTabBadge,
  shouldRefreshInspectorForEvent,
  workspaceInvalidationForEvent,
} from "./tabs";

describe("inspector tab registry", () => {
  afterEach(() => {
    applyLocaleLocally("en");
  });

  it("lists tabs in the approved Changes / Context / Terminal / Files order", () => {
    expect(INSPECTOR_TABS.map((tab) => tab.id)).toEqual([
      "changes",
      "context",
      "terminal",
      "files",
    ]);
    expect(INSPECTOR_TABS.map((tab) => tab.to)).toEqual([
      "/inspector/$sessionId/changes",
      "/inspector/$sessionId/context",
      "/inspector/$sessionId/terminal",
      "/inspector/$sessionId/files",
    ]);
  });

  it("looks up known tabs and ignores unknown ids", () => {
    expect(findInspectorTab("files")?.label).toBe("Files");
    expect(findInspectorTab("unknown")).toBeUndefined();
  });

  it("re-reads tab labels after a runtime locale switch", () => {
    applyLocaleLocally("zh");
    expect(INSPECTOR_TABS.map((tab) => tab.label)).toEqual(["变更", "上下文", "终端", "文件"]);
    expect(findInspectorTab("context")?.label).toBe("上下文");
  });

  it("shows a badge only on the Changes tab when files are modified", () => {
    expect(inspectorTabBadge("changes", 0)).toBeUndefined();
    expect(inspectorTabBadge("changes", 3)).toBe(3);
    expect(inspectorTabBadge("context", 3)).toBeUndefined();
    expect(inspectorTabBadge("terminal", 3)).toBeUndefined();
    expect(inspectorTabBadge("files", 3)).toBeUndefined();
  });
});

describe("shouldRefreshInspectorForEvent", () => {
  it("refreshes on turnEnded and sessionUpserted for the active session only", () => {
    const turnEnded = create(DaemonEventSchema, {
      seq: 1n,
      payload: {
        case: "turnEnded",
        value: create(PromptTurnEndedSchema, {
          sessionId: "sess-1",
          stopReason: PromptStopReason.END_TURN,
        }),
      },
    });
    const sessionUpserted = create(DaemonEventSchema, {
      seq: 2n,
      payload: {
        case: "sessionUpserted",
        value: create(SessionSchema, { sessionId: "sess-1" }),
      },
    });

    expect(shouldRefreshInspectorForEvent(turnEnded, "sess-1")).toBe(true);
    expect(shouldRefreshInspectorForEvent(turnEnded, "sess-2")).toBe(false);
    expect(shouldRefreshInspectorForEvent(sessionUpserted, "sess-1")).toBe(true);
    expect(shouldRefreshInspectorForEvent(sessionUpserted, "")).toBe(false);
  });

  it("refreshes on completed ACP tool updates while ignoring streaming text chunks", () => {
    const completedTool = create(DaemonEventSchema, {
      seq: 3n,
      payload: {
        case: "acpUpdate",
        value: create(AcpUpdateSchema, {
          sessionId: "sess-1",
          index: 1n,
          updateJson: JSON.stringify({
            sessionUpdate: "tool_call_update",
            toolCallId: "t1",
            status: "completed",
          }),
        }),
      },
    });
    const runningTool = create(DaemonEventSchema, {
      seq: 4n,
      payload: {
        case: "acpUpdate",
        value: create(AcpUpdateSchema, {
          sessionId: "sess-1",
          index: 2n,
          updateJson: JSON.stringify({
            sessionUpdate: "tool_call_update",
            toolCallId: "t1",
            status: "in_progress",
          }),
        }),
      },
    });
    const textChunk = create(DaemonEventSchema, {
      seq: 5n,
      payload: {
        case: "acpUpdate",
        value: create(AcpUpdateSchema, {
          sessionId: "sess-1",
          index: 3n,
          updateJson: JSON.stringify({
            sessionUpdate: "agent_message_chunk",
            content: { type: "text", text: "hello" },
          }),
        }),
      },
    });

    expect(shouldRefreshInspectorForEvent(completedTool, "sess-1")).toBe(true);
    expect(shouldRefreshInspectorForEvent(completedTool, "sess-2")).toBe(false);
    expect(shouldRefreshInspectorForEvent(runningTool, "sess-1")).toBe(false);
    expect(shouldRefreshInspectorForEvent(textChunk, "sess-1")).toBe(false);
  });

  it("refreshes only on authoritative workspace invalidations for the session", () => {
    const invalidated = create(DaemonEventSchema, {
      seq: 6n,
      payload: {
        case: "workspaceInvalidated",
        value: create(WorkspaceInvalidatedSchema, {
          sessionId: "sess-1",
          kinds: [WorkspaceInvalidationKind.GIT_STATUS, WorkspaceInvalidationKind.FILES],
          reason: "turn_ended",
        }),
      },
    });

    expect(shouldRefreshInspectorForEvent(invalidated, "sess-1")).toBe(true);
    expect(shouldRefreshInspectorForEvent(invalidated, "sess-2")).toBe(false);
    expect(shouldRefreshInspectorForEvent(invalidated, "")).toBe(false);
    expect(workspaceInvalidationForEvent(invalidated, "sess-1")).toEqual([
      WorkspaceInvalidationKind.GIT_STATUS,
      WorkspaceInvalidationKind.FILES,
    ]);
    expect(workspaceInvalidationForEvent(invalidated, "sess-2")).toBeUndefined();
  });
});
