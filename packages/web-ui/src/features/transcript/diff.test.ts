// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { summarizeDiff } from "./diff";

describe("summarizeDiff", () => {
  it("keeps nearby context and counts added and removed lines", () => {
    const summary = summarizeDiff({
      path: "/repo/src/accounts.ts",
      oldText: "a\nb\nc\nd",
      newText: "a\nb\nC\nd",
    });
    expect(summary.path).toBe("/repo/src/accounts.ts");
    expect(summary.additions).toBe(1);
    expect(summary.removals).toBe(1);
    expect(summary.lines).toEqual([
      { kind: "context", text: "a" },
      { kind: "context", text: "b" },
      { kind: "remove", text: "c" },
      { kind: "add", text: "C" },
      { kind: "context", text: "d" },
    ]);
  });

  it("treats an omitted oldText as a new file", () => {
    const summary = summarizeDiff({ path: "/repo/new.ts", newText: "one\ntwo" });
    expect(summary.additions).toBe(2);
    expect(summary.removals).toBe(0);
  });
});
