// SPDX-License-Identifier: AGPL-3.0-or-later

import type { TranscriptItem, ToolTranscriptItem } from "./fold";

export type ToolGroupCategory = "explore" | "command" | "edit";

export type TranscriptRow =
  | { readonly kind: "item"; readonly item: Exclude<TranscriptItem, ToolTranscriptItem> }
  | {
      readonly kind: "tool-group";
      readonly id: string;
      readonly category: ToolGroupCategory;
      readonly label: string;
      readonly tools: readonly ToolTranscriptItem[];
    };

function toolCategory(tool: ToolTranscriptItem): ToolGroupCategory {
  switch (tool.toolKind) {
    case "edit":
    case "delete":
    case "move":
      return "edit";
    case "execute":
      return "command";
    default:
      return "explore";
  }
}

function groupLabel(category: ToolGroupCategory, count: number): string {
  switch (category) {
    case "edit":
      return `Edited ${count} file${count === 1 ? "" : "s"}`;
    case "command":
      return `Ran ${count} command${count === 1 ? "" : "s"}`;
    case "explore":
      return `Explored ${count} file${count === 1 ? "" : "s"}`;
  }
}

/**
 * Collapses consecutive tool calls of the same category into one group while
 * leaving messages, thoughts, plans, modes, and usage rows in place.
 */
export function groupToolCalls(items: readonly TranscriptItem[]): readonly TranscriptRow[] {
  const rows: TranscriptRow[] = [];
  let tools: ToolTranscriptItem[] = [];
  let category: ToolGroupCategory | undefined;

  const flush = () => {
    const first = tools[0];
    if (first === undefined || category === undefined) {
      tools = [];
      category = undefined;
      return;
    }
    rows.push({
      kind: "tool-group",
      id: `group-${first.id}`,
      category,
      label: groupLabel(category, tools.length),
      tools: [...tools],
    });
    tools = [];
    category = undefined;
  };

  for (const item of items) {
    if (item.kind === "tool") {
      const nextCategory = toolCategory(item);
      if (category !== undefined && category !== nextCategory) {
        flush();
      }
      category = nextCategory;
      tools.push(item);
    } else {
      flush();
      rows.push({ kind: "item", item });
    }
  }
  flush();
  return rows;
}
