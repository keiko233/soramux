// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import { QueuedPromptItemSchema } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import { computeMovedQueuePosition, parseComposerSlashCommand } from "./prompt-queue-drawer";

describe("prompt queue and slash command logic", () => {
  it("parses /goal, /fork, /side, and /btw slash commands cleanly", () => {
    expect(parseComposerSlashCommand("  Explain this module  ")).toEqual({
      kind: "none",
      text: "Explain this module",
    });
    expect(parseComposerSlashCommand("/goal cargo test --workspace passes")).toEqual({
      kind: "goal-set",
      goal: "cargo test --workspace passes",
    });
    expect(parseComposerSlashCommand("/goal")).toEqual({ kind: "goal-clear" });
    expect(parseComposerSlashCommand("/goal clear")).toEqual({ kind: "goal-clear" });
    expect(parseComposerSlashCommand("/fork Try Codex on the parser")).toEqual({
      kind: "fork",
      initialPrompt: "Try Codex on the parser",
    });
    expect(parseComposerSlashCommand("/fork")).toEqual({
      kind: "fork",
      initialPrompt: "",
    });
    expect(parseComposerSlashCommand("/side What does TempIndexGuard do?")).toEqual({
      kind: "side",
      initialPrompt: "What does TempIndexGuard do?",
    });
    expect(parseComposerSlashCommand("/btw quick question")).toEqual({
      kind: "side",
      initialPrompt: "quick question",
    });
    expect(parseComposerSlashCommand("/unknown command")).toEqual({
      kind: "none",
      text: "/unknown command",
    });
  });

  it("computes bounded up/down reorder positions for queued prompts", () => {
    const items = [
      create(QueuedPromptItemSchema, { queueId: "q-0", position: 0, text: "First" }),
      create(QueuedPromptItemSchema, { queueId: "q-1", position: 1, text: "Second" }),
      create(QueuedPromptItemSchema, { queueId: "q-2", position: 2, text: "Third" }),
    ];

    expect(computeMovedQueuePosition(items, "q-0", "up")).toBeUndefined();
    expect(computeMovedQueuePosition(items, "q-0", "down")).toBe(1);
    expect(computeMovedQueuePosition(items, "q-1", "up")).toBe(0);
    expect(computeMovedQueuePosition(items, "q-1", "down")).toBe(2);
    expect(computeMovedQueuePosition(items, "q-2", "down")).toBeUndefined();
    expect(computeMovedQueuePosition(items, "missing", "up")).toBeUndefined();
  });
});
