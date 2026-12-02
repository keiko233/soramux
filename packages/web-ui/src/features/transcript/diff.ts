// SPDX-License-Identifier: AGPL-3.0-or-later

import { diffLines } from "diff";
import type { Diff, ToolCallContent } from "@agentclientprotocol/sdk";

export interface DiffLine {
  readonly kind: "add" | "remove" | "context";
  readonly text: string;
}

export interface DiffSummary {
  readonly path: string;
  readonly lines: readonly DiffLine[];
  readonly additions: number;
  readonly removals: number;
}

function lineChanges(oldText: string, newText: string): DiffLine[] {
  const lines: DiffLine[] = [];
  for (const part of diffLines(oldText, newText, { newlineIsToken: false })) {
    const kind = part.added ? "add" : part.removed ? "remove" : "context";
    const split = part.value.split("\n");
    if (split.at(-1) === "") {
      split.pop();
    }
    for (const line of split) {
      lines.push({ kind, text: line });
    }
  }
  return lines;
}

export function summarizeDiff(diff: Diff): DiffSummary {
  const lines = lineChanges(diff.oldText ?? "", diff.newText);
  return {
    path: diff.path,
    lines,
    additions: lines.filter((line) => line.kind === "add").length,
    removals: lines.filter((line) => line.kind === "remove").length,
  };
}

export function diffCards(content: readonly ToolCallContent[]): readonly DiffSummary[] {
  const cards: DiffSummary[] = [];
  for (const item of content) {
    if (item.type === "diff") {
      cards.push(summarizeDiff(item));
    }
  }
  return cards;
}
