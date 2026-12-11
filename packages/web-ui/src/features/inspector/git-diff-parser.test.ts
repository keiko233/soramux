// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import { AcpUpdateSchema, DirEntrySchema, GitFileChangeSchema } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import {
  buildChangedDirectorySet,
  buildCommitPrompt,
  buildCreatePrPrompt,
  classifyDiffLine,
  computeDiffContentHash,
  extractFileDiff,
  extractLatestTokenUsage,
  formatTokenCount,
  formatWorktreeDisplayPath,
  pairDiffRowsForSplitView,
  parseDiffHunks,
  parseDiffRows,
  serializeHunkPatch,
  sortDirEntries,
  splitPathParts,
} from "./git-diff-parser";

const SAMPLE_DIFF = `diff --git a/src/api/accounts.ts b/src/api/accounts.ts
index 1111111..2222222 100644
--- a/src/api/accounts.ts
+++ b/src/api/accounts.ts
@@ -1,3 +1,4 @@
 export function useAccounts() {
-  return useQuery(listAccounts);
+  const visible = useDocumentVisible();
+  return useQuery(listAccounts, undefined, { refetchInterval: visible ? 60_000 : false });
 }
diff --git a/src/old-name.ts b/src/new-name.ts
similarity index 95%
rename from src/old-name.ts
rename to src/new-name.ts
@@ -1,2 +1,2 @@
-export const a = 1;
+export const a = 2;
`;

describe("git-diff-parser", () => {
  it("splits file paths into filename and parent directory", () => {
    expect(splitPathParts("src/api/accounts.ts")).toEqual({
      name: "accounts.ts",
      dir: "src/api",
    });
    expect(splitPathParts("AGENTS.md")).toEqual({ name: "AGENTS.md", dir: "" });
  });

  it("extracts per-file diff hunks including renamed files", () => {
    const accountsDiff = extractFileDiff(SAMPLE_DIFF, "src/api/accounts.ts");
    expect(accountsDiff).toContain("@@ -1,3 +1,4 @@");
    expect(accountsDiff).toContain("+  const visible = useDocumentVisible();");
    expect(accountsDiff).not.toContain("src/new-name.ts");

    const renamedDiff = extractFileDiff(SAMPLE_DIFF, "src/new-name.ts", "src/old-name.ts");
    expect(renamedDiff).toContain("rename from src/old-name.ts");
    expect(renamedDiff).toContain("+export const a = 2;");

    expect(extractFileDiff(SAMPLE_DIFF, "src/missing.ts")).toBeUndefined();
  });

  it("classifies unified diff line kinds", () => {
    expect(classifyDiffLine("@@ -1,2 +1,3 @@")).toBe("hunk");
    expect(classifyDiffLine("+++ b/foo.ts")).toBe("meta");
    expect(classifyDiffLine("--- a/foo.ts")).toBe("meta");
    expect(classifyDiffLine("+const x = 1;")).toBe("added");
    expect(classifyDiffLine("-const x = 0;")).toBe("removed");
    expect(classifyDiffLine(" const y = 2;")).toBe("context");
  });

  it("parses diff rows with old and new gutter line numbers", () => {
    const rows = parseDiffRows(`@@ -1,3 +1,4 @@
 export function useAccounts() {
-  return useQuery(listAccounts);
+  const visible = useDocumentVisible();
+  return useQuery(listAccounts, undefined, { refetchInterval: visible ? 60_000 : false });
 }
\\ No newline at end of file`);

    expect(rows.map((row) => row.kind)).toEqual([
      "hunk",
      "context",
      "removed",
      "added",
      "added",
      "context",
      "meta",
    ]);
    expect(rows.map((row) => row.number)).toEqual([undefined, 1, 2, 2, 3, 4, undefined]);
    expect(rows[1]?.oldNumber).toBe(1);
    expect(rows[1]?.newNumber).toBe(1);
    expect(rows[2]?.oldNumber).toBe(2);
    expect(rows[3]?.newNumber).toBe(2);
    expect(rows[2]?.text).toBe("-  return useQuery(listAccounts);");
    expect(parseDiffRows("Binary files a/logo.png and b/logo.png differ")).toEqual([
      { kind: "meta", text: "Binary files a/logo.png and b/logo.png differ" },
    ]);
    expect(parseDiffRows("")).toEqual([]);
  });

  it("parses multiple hunks and serializes single-hunk unified patches", () => {
    const multiHunk = `@@ -1,3 +1,3 @@
 const a = 1;
-const b = 2;
+const b = 20;
 const c = 3;
@@ -10,2 +10,3 @@
 const x = 10;
+const y = 11;
 const z = 12;`;

    const hunks = parseDiffHunks(multiHunk);
    expect(hunks).toHaveLength(2);
    expect(hunks[0]?.oldStart).toBe(1);
    expect(hunks[1]?.newStart).toBe(10);

    const patch1 = serializeHunkPatch({ path: "src/app.ts", status: "M" }, hunks[0]!);
    expect(patch1).toBe(
      `--- a/src/app.ts
+++ b/src/app.ts
@@ -1,3 +1,3 @@
 const a = 1;
-const b = 2;
+const b = 20;
 const c = 3;
`,
    );

    const newFileHunks = parseDiffHunks(`@@ -0,0 +1,2 @@
+line1
+line2`);
    const addedPatch = serializeHunkPatch({ path: "src/new.ts", status: "?" }, newFileHunks[0]!);
    expect(addedPatch).toContain("--- /dev/null");
    expect(addedPatch).toContain("+++ b/src/new.ts");
  });

  it("pairs removed and added blocks side-by-side for Split view", () => {
    const rows = parseDiffRows(`@@ -1,3 +1,4 @@
 keep
-old1
+new1
+new2
 end`);
    const pairs = pairDiffRowsForSplitView(rows);
    expect(pairs).toHaveLength(5);
    expect(pairs[0]?.hunkHeader).toBe("@@ -1,3 +1,4 @@");
    expect(pairs[1]?.left?.text).toBe(" keep");
    expect(pairs[1]?.right?.text).toBe(" keep");
    expect(pairs[2]?.left?.text).toBe("-old1");
    expect(pairs[2]?.right?.text).toBe("+new1");
    expect(pairs[3]?.left).toBeUndefined();
    expect(pairs[3]?.right?.text).toBe("+new2");
    expect(pairs[4]?.left?.text).toBe(" end");
  });

  it("changes content hash deterministically when file diff changes", () => {
    const h1 = computeDiffContentHash("@@ -1 +1 @@\n-a\n+b\n");
    const h2 = computeDiffContentHash("@@ -1 +1 @@\n-a\n+b\n");
    const h3 = computeDiffContentHash("@@ -1 +1 @@\n-a\n+c\n");
    expect(h1).toBe(h2);
    expect(h1).not.toBe(h3);
  });

  it("formats worktree paths concisely", () => {
    expect(formatWorktreeDisplayPath("/home/user/Code/soramux/.worktree/quota-polling")).toBe(
      ".worktree/quota-polling",
    );
    expect(formatWorktreeDisplayPath("/home/user/Code/soramux")).toBe("…/Code/soramux");
  });

  it("builds Commit and Create PR prompts", () => {
    expect(buildCommitPrompt("feat(ui): add inspector")).toBe(
      "Stage and commit the current changes with message: feat(ui): add inspector",
    );
    expect(buildCommitPrompt("   ")).toContain("Conventional Commit");
    expect(buildCreatePrPrompt("soramux/quota-polling")).toContain("`soramux/quota-polling`");
    expect(buildCreatePrPrompt("")).toBe(
      "Open a pull request for this branch summarizing the current changes.",
    );
  });

  it("extracts the latest ACP token usage and formats counts", () => {
    const updates = [
      create(AcpUpdateSchema, {
        sessionId: "s1",
        index: 1n,
        updateJson: JSON.stringify({ sessionUpdate: "usage_update", used: 12000, size: 200000 }),
      }),
      create(AcpUpdateSchema, {
        sessionId: "s1",
        index: 2n,
        updateJson: JSON.stringify({
          sessionUpdate: "agent_message_chunk",
          content: { type: "text", text: "ok" },
        }),
      }),
      create(AcpUpdateSchema, {
        sessionId: "s1",
        index: 3n,
        updateJson: JSON.stringify({
          sessionUpdate: "usage_update",
          used: 48200,
          size: 200000,
          cost: { amount: 0.42 },
        }),
      }),
    ];

    expect(extractLatestTokenUsage(updates)).toEqual({
      used: 48200,
      size: 200000,
      costUsd: 0.42,
    });
    expect(formatTokenCount(48200)).toBe("48.2k");
    expect(formatTokenCount(200000)).toBe("200k");
    expect(formatTokenCount(850)).toBe("850");
  });

  it("sorts directories before files and tracks ancestor changed directories", () => {
    const sorted = sortDirEntries([
      create(DirEntrySchema, { name: "z.ts", isDir: false }),
      create(DirEntrySchema, { name: "src", isDir: true }),
      create(DirEntrySchema, { name: "a.ts", isDir: false }),
      create(DirEntrySchema, { name: "crates", isDir: true }),
    ]);
    expect(sorted.map((entry) => entry.name)).toEqual(["crates", "src", "a.ts", "z.ts"]);

    const changedDirs = buildChangedDirectorySet([
      create(GitFileChangeSchema, { path: "packages/web-ui/src/api/accounts.ts", status: "M" }),
    ]);
    expect(changedDirs.has("packages")).toBe(true);
    expect(changedDirs.has("packages/web-ui")).toBe(true);
    expect(changedDirs.has("packages/web-ui/src/api")).toBe(true);
    expect(changedDirs.has("packages/web-ui/src/api/accounts.ts")).toBe(false);
  });
});
