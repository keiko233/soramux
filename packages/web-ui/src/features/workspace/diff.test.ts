// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { parseUnifiedDiff } from "./diff";

const SAMPLE = [
  "diff --git a/src/app.ts b/src/app.ts",
  "index 1111111..2222222 100644",
  "--- a/src/app.ts",
  "+++ b/src/app.ts",
  "@@ -1,3 +1,4 @@",
  ' import { x } from "x";',
  "-const value = 1;",
  "+const value = 2;",
  "+const extra = true;",
  " export { value };",
].join("\n");

describe("parseUnifiedDiff", () => {
  it("returns no files for an empty diff", () => {
    expect(parseUnifiedDiff("")).toEqual([]);
    expect(parseUnifiedDiff("   \n")).toEqual([]);
  });

  it("parses file paths, hunks, and line kinds", () => {
    const files = parseUnifiedDiff(SAMPLE);
    expect(files).toHaveLength(1);
    const [file] = files;
    expect(file?.path).toBe("src/app.ts");
    expect(file?.oldPath).toBe("src/app.ts");
    expect(file?.hunks).toHaveLength(1);
    const hunk = file?.hunks[0];
    expect(hunk?.oldStart).toBe(1);
    expect(hunk?.newStart).toBe(1);
    expect(hunk?.lines.map((line) => line.kind)).toEqual([
      "context",
      "removed",
      "added",
      "added",
      "context",
    ]);
    expect(hunk?.lines[1]).toMatchObject({ text: "const value = 1;", oldLine: 2 });
    expect(hunk?.lines[2]).toMatchObject({ text: "const value = 2;", newLine: 2 });
  });

  it("parses multiple files", () => {
    const second = [
      "diff --git a/README.md b/README.md",
      "--- a/README.md",
      "+++ b/README.md",
      "@@ -1 +1 @@",
      "-old",
      "+new",
    ].join("\n");
    const files = parseUnifiedDiff(`${SAMPLE}\n${second}`);
    expect(files.map((file) => file.path)).toEqual(["src/app.ts", "README.md"]);
  });

  it("keeps hunk content that looks like file headers inside the hunk", () => {
    const diff = [
      "diff --git a/doc.md b/doc.md",
      "--- a/doc.md",
      "+++ b/doc.md",
      "@@ -1,2 +1,2 @@",
      "--- a removed line starting with two dashes",
      "+++ an added line starting with two pluses",
    ].join("\n");
    const files = parseUnifiedDiff(diff);
    expect(files).toHaveLength(1);
    expect(files[0]?.path).toBe("doc.md");
    expect(files[0]?.hunks[0]?.lines.map((line) => line.kind)).toEqual(["removed", "added"]);
    expect(files[0]?.hunks[0]?.lines[0]?.text).toBe("-- a removed line starting with two dashes");
  });
});
