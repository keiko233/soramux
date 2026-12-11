// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import {
  createDraftDiffReviewComment,
  formatDiffReviewBatch,
  formatLineRangeLabel,
} from "./diff-review-comments";

describe("diff-review-comments", () => {
  it("normalizes inverted line ranges and trims comment fields", () => {
    const draft = createDraftDiffReviewComment({
      id: "c1",
      path: "src\\features\\diff.tsx",
      startLine: 49,
      endLine: 42,
      side: "RIGHT",
      body: "  Extract helper function here.  ",
      suggestion: "const ok = compute();\n",
    });

    expect(draft.path).toBe("src/features/diff.tsx");
    expect(draft.startLine).toBe(42);
    expect(draft.endLine).toBe(49);
    expect(draft.body).toBe("Extract helper function here.");
    expect(draft.suggestion).toBe("const ok = compute();");
    expect(formatLineRangeLabel(draft)).toBe("L42-L49");
    expect(formatLineRangeLabel({ startLine: 12, endLine: 12, side: "LEFT" })).toBe("L12 (old)");
  });

  it("formats multi-file review comments into a structured SendPrompt batch with deduplicated resourcePaths", () => {
    const c1 = createDraftDiffReviewComment({
      id: "c1",
      path: "src/b.ts",
      startLine: 20,
      endLine: 24,
      side: "RIGHT",
      body: "Guard against empty input before splitting.",
      suggestion: "if (raw.length === 0) return [];",
      snippet: "+  return raw.split('\\n');",
    });
    const c2 = createDraftDiffReviewComment({
      id: "c2",
      path: "src/a.ts",
      startLine: 7,
      endLine: 7,
      side: "LEFT",
      body: "Keep this error path logged.",
    });
    const c3 = createDraftDiffReviewComment({
      id: "c3",
      path: "src/b.ts",
      startLine: 5,
      endLine: 5,
      side: "RIGHT",
      body: "Use readonly array parameter.",
    });

    const batch = formatDiffReviewBatch([c1, c2, c3]);
    expect(batch.resourcePaths).toEqual(["src/a.ts", "src/b.ts"]);
    expect(batch.text).toContain("Please address the following 3 inline diff review comments:");
    expect(batch.text).toContain("### 1. `src/a.ts:7` (OLD)");
    expect(batch.text).toContain('<diff_review_comment file="src/a.ts" side="OLD" lines="7">');
    expect(batch.text).toContain("### 2. `src/b.ts:5` (NEW)");
    expect(batch.text).toContain("### 3. `src/b.ts:20-24` (NEW)");
    expect(batch.text).toContain("```suggestion\nif (raw.length === 0) return [];\n```");
  });

  it("returns empty batch when there are no non-empty comments", () => {
    expect(formatDiffReviewBatch([])).toEqual({ text: "", resourcePaths: [] });
  });
});
