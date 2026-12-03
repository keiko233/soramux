// SPDX-License-Identifier: AGPL-3.0-or-later

import type { ToolCallContent } from "@agentclientprotocol/sdk";
import { afterEach, describe, expect, it } from "vitest";
import { applyLocaleLocally } from "../../platform/locale";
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
  afterEach(() => {
    applyLocaleLocally("en");
  });

  it("groups consecutive explore calls and separates category changes", () => {
    const rows = groupToolCalls([
      tool("read-1", "read"),
      tool("read-2", "search"),
      tool("run-1", "execute"),
      {
        kind: "message",
        id: "m1",
        messageId: "m1",
        text: "done",
        attachments: [],
      } satisfies TranscriptItem,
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
      {
        kind: "thought",
        id: "t1",
        messageId: undefined,
        text: "hmm",
        attachments: [],
      } satisfies TranscriptItem,
      tool("read-2", "read"),
    ]);
    expect(rows.map((row) => row.kind)).toEqual(["tool-group", "item", "tool-group"]);
  });

  it("keeps unknown kinds in the explore group", () => {
    const rows = groupToolCalls([tool("misc", undefined)]);
    expect(rows[0]).toMatchObject({ kind: "tool-group", category: "explore" });
  });

  it("uses singular and plural labels in the active locale", () => {
    applyLocaleLocally("zh");
    const rows = groupToolCalls([
      tool("edit-1", "edit"),
      tool("edit-2", "edit"),
      tool("run-1", "execute"),
      tool("run-2", "execute"),
      tool("read-1", "read"),
    ]);
    expect(rows.map((row) => (row.kind === "item" ? row.item.kind : row.label))).toEqual([
      "编辑了 2 个文件",
      "运行了 2 条命令",
      "探索了 1 个文件",
    ]);
  });
});
