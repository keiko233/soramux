// SPDX-License-Identifier: AGPL-3.0-or-later

import type { TranscriptItem, ToolTranscriptItem } from "./fold";
import { m } from "../../paraglide/messages.js";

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
      return count === 1
        ? m.transcript_group_edited_one({ count })
        : m.transcript_group_edited_other({ count });
    case "command":
      return count === 1
        ? m.transcript_group_ran_one({ count })
        : m.transcript_group_ran_other({ count });
    case "explore":
      return count === 1
        ? m.transcript_group_explored_one({ count })
        : m.transcript_group_explored_other({ count });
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
