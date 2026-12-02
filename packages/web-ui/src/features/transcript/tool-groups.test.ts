// SPDX-License-Identifier: AGPL-3.0-or-later

import type { ToolCallContent } from "@agentclientprotocol/sdk";
import { describe, expect, it } from "vitest";
import type { TranscriptItem, ToolTranscriptItem } from "./fold";
import { groupToolCalls } from "./tool-groups";

function tool(
  id: string,
  kind: string | undefined,
  content: ToolCallContent[] = [],
): ToolTranscriptItem {
  return {
    kind: "tool",
    id,
    toolCallId: id,
    title: id,
    toolKind: kind,
    status: "completed",
    content,
    locations: [],
  };
}

describe("groupToolCalls", () => {
  it("groups consecutive explore calls and separates category changes", () => {
    const rows = groupToolCalls([
      tool("read-1", "read"),
      tool("read-2", "search"),
      tool("run-1", "execute"),
      { kind: "message", id: "m1", messageId: "m1", text: "done" } satisfies TranscriptItem,
      tool("edit-1", "edit"),
    ]);

    expect(rows.map((row) => (row.kind === "item" ? row.item.kind : row.label))).toEqual([
      "Explored 2 files",
      "Ran 1 command",
      "message",
      "Edited 1 file",
    ]);
  });

  it("does not merge calls across an agent message", () => {
    const rows = groupToolCalls([
      tool("read-1", "read"),
      { kind: "thought", id: "t1", messageId: undefined, text: "hmm" } satisfies TranscriptItem,
      tool("read-2", "read"),
    ]);
    expect(rows.map((row) => row.kind)).toEqual(["tool-group", "item", "tool-group"]);
  });

  it("keeps unknown kinds in the explore group", () => {
    const rows = groupToolCalls([tool("misc", undefined)]);
    expect(rows[0]).toMatchObject({ kind: "tool-group", category: "explore" });
  });
});
