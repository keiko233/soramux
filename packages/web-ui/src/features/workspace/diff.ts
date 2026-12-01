// SPDX-License-Identifier: AGPL-3.0-or-later

type DiffLineKind = "added" | "removed" | "context" | "hunk" | "meta";

interface DiffLine {
  readonly kind: DiffLineKind;
  readonly text: string;
  readonly oldLine: number | undefined;
  readonly newLine: number | undefined;
}

interface DiffHunk {
  readonly header: string;
  readonly oldStart: number;
  readonly newStart: number;
  readonly lines: readonly DiffLine[];
}

export interface DiffFile {
  readonly path: string;
  readonly oldPath: string;
  readonly newPath: string;
  readonly headerLines: readonly string[];
  readonly hunks: readonly DiffHunk[];
}

const HUNK_PATTERN = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;
const DIFF_GIT_PATTERN = /^diff --git a\/(.+) b\/(.+)$/;

function filePathsFromGitHeader(line: string): { oldPath: string; newPath: string } | undefined {
  const match = DIFF_GIT_PATTERN.exec(line);
  if (match === null) {
    return undefined;
  }
  return { oldPath: match[1] ?? "", newPath: match[2] ?? "" };
}

function stripPathPrefix(line: string): string {
  return line.replace(/^[+-]{3} [ab]\//, "").replace(/^[+-]{3} /, "");
}

/**
 * Parses `git diff` / `git diff --staged` unified output into files, hunks,
 * and typed lines. Unknown header lines are kept as metadata.
 */
export function parseUnifiedDiff(diff: string): DiffFile[] {
  if (diff.trim().length === 0) {
    return [];
  }
  const files: DiffFile[] = [];
  let current:
    | {
        path: string;
        oldPath: string;
        newPath: string;
        headerLines: string[];
        hunks: DiffHunk[];
        hunk: { header: string; oldStart: number; newStart: number; lines: DiffLine[] } | undefined;
        oldLine: number;
        newLine: number;
      }
    | undefined;

  const beginFile = (gitHeaders?: { oldPath: string; newPath: string }) => {
    const file = {
      path: gitHeaders?.newPath ?? "",
      oldPath: gitHeaders?.oldPath ?? "",
      newPath: gitHeaders?.newPath ?? "",
      headerLines: [],
      hunks: [],
      hunk: undefined,
      oldLine: 0,
      newLine: 0,
    };
    current = file;
    files.push(file);
    return file;
  };

  for (const rawLine of diff.split("\n")) {
    const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
    if (line.startsWith("diff --git ")) {
      beginFile(filePathsFromGitHeader(line));
      current?.headerLines.push(line);
      continue;
    }
    if (line.startsWith("@@")) {
      const match = HUNK_PATTERN.exec(line);
      if (current === undefined) {
        beginFile();
      }
      if (current !== undefined) {
        const oldStart = match ? Number.parseInt(match[1] ?? "0", 10) : 0;
        const newStart = match ? Number.parseInt(match[3] ?? "0", 10) : 0;
        current.oldLine = oldStart;
        current.newLine = newStart;
        current.hunk = { header: line, oldStart, newStart, lines: [] };
        current.hunks.push(current.hunk);
      }
      continue;
    }
    if (current?.hunk !== undefined) {
      const hunk = current.hunk;
      if (line.startsWith("\\")) {
        hunk.lines.push({
          kind: "meta",
          text: line,
          oldLine: undefined,
          newLine: undefined,
        });
        continue;
      }
      if (line.startsWith("+")) {
        hunk.lines.push({
          kind: "added",
          text: line.slice(1),
          oldLine: undefined,
          newLine: current.newLine,
        });
        current.newLine += 1;
        continue;
      }
      if (line.startsWith("-")) {
        hunk.lines.push({
          kind: "removed",
          text: line.slice(1),
          oldLine: current.oldLine,
          newLine: undefined,
        });
        current.oldLine += 1;
        continue;
      }
      hunk.lines.push({
        kind: "context",
        text: line.startsWith(" ") ? line.slice(1) : line,
        oldLine: current.oldLine,
        newLine: current.newLine,
      });
      current.oldLine += 1;
      current.newLine += 1;
      continue;
    }
    if (line.startsWith("--- ")) {
      if (current === undefined || current.hunks.length > 0) {
        beginFile();
      }
      if (current !== undefined) {
        current.oldPath = stripPathPrefix(line);
        if (current.path.length === 0) {
          current.path = current.oldPath;
        }
        current.headerLines.push(line);
      }
      continue;
    }
    if (line.startsWith("+++ ")) {
      if (current === undefined) {
        beginFile();
      }
      if (current !== undefined) {
        current.newPath = stripPathPrefix(line);
        current.path = current.newPath;
        current.headerLines.push(line);
      }
      continue;
    }
    if (current === undefined) {
      continue;
    }
    current.headerLines.push(line);
  }

  return files.filter((file) => file.path.length > 0 || file.hunks.length > 0);
}
