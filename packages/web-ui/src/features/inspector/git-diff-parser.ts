// SPDX-License-Identifier: AGPL-3.0-or-later

import type { AcpUpdate, DirEntry, GitFileChange } from "@soramux/proto-ts";

export interface SplitPath {
  readonly name: string;
  readonly dir: string;
}

export interface TokenUsageSummary {
  readonly used: number;
  readonly size: number;
  readonly costUsd?: number;
}

export type DiffLineKind = "hunk" | "added" | "removed" | "meta" | "context";

export interface DiffRow {
  readonly kind: DiffLineKind;
  readonly number?: number;
  readonly oldNumber?: number;
  readonly newNumber?: number;
  readonly text: string;
}

export interface ParsedDiffHunk {
  readonly header: string;
  readonly oldStart: number;
  readonly oldLines: number;
  readonly newStart: number;
  readonly newLines: number;
  readonly lines: readonly string[];
  readonly rows: readonly DiffRow[];
}

export interface SplitDiffPair {
  readonly hunkIndex?: number;
  readonly hunkHeader?: string;
  readonly metaText?: string;
  readonly left?: DiffRow;
  readonly right?: DiffRow;
}

export function splitPathParts(filePath: string): SplitPath {
  const normalized = filePath.replace(/\\/g, "/");
  const lastSlash = normalized.lastIndexOf("/");
  if (lastSlash === -1) {
    return { name: normalized, dir: "" };
  }
  return {
    name: normalized.slice(lastSlash + 1),
    dir: normalized.slice(0, lastSlash),
  };
}

function unquoteGitPath(raw: string): string {
  const trimmed = raw.trim();
  if (trimmed.startsWith('"') && trimmed.endsWith('"') && trimmed.length >= 2) {
    return trimmed
      .slice(1, -1)
      .replace(/\\"/g, '"')
      .replace(/\\\\/g, "\\")
      .replace(/\\t/g, "\t")
      .replace(/\\n/g, "\n");
  }
  return trimmed;
}

function stripDiffPrefix(rawPath: string): string {
  const unquoted = unquoteGitPath(rawPath);
  if (unquoted.startsWith("a/") || unquoted.startsWith("b/")) {
    return unquoted.slice(2);
  }
  return unquoted;
}

function parseDiffHeaderPaths(headerLine: string): {
  readonly aPath?: string;
  readonly bPath?: string;
} {
  // Standard format: `diff --git a/path b/path` or quoted `"a/..." "b/..."`.
  const rest = headerLine.slice("diff --git ".length).trim();
  const quotedMatch = /^"([^"]+)"\s+"([^"]+)"$/.exec(rest);
  if (quotedMatch !== null) {
    const first = quotedMatch[1];
    const second = quotedMatch[2];
    return {
      ...(first === undefined ? {} : { aPath: stripDiffPrefix(`"${first}"`) }),
      ...(second === undefined ? {} : { bPath: stripDiffPrefix(`"${second}"`) }),
    };
  }
  const splitIndex = rest.indexOf(" b/");
  if (splitIndex !== -1) {
    const aPart = rest.slice(0, splitIndex);
    const bPart = rest.slice(splitIndex + 1);
    return {
      aPath: stripDiffPrefix(aPart),
      bPath: stripDiffPrefix(bPart),
    };
  }
  return {};
}

function sectionMatchesFile(section: string, path: string, oldPath?: string): boolean {
  const lines = section.split("\n");
  const firstLine = lines[0] ?? "";
  const headerPaths = parseDiffHeaderPaths(firstLine);
  if (headerPaths.bPath === path || headerPaths.aPath === path) {
    return true;
  }
  if (oldPath !== undefined && oldPath.length > 0 && headerPaths.aPath === oldPath) {
    return true;
  }
  for (const line of lines.slice(1, 8)) {
    if (line.startsWith("+++ ")) {
      const candidate = stripDiffPrefix(line.slice(4));
      if (candidate === path) {
        return true;
      }
    } else if (line.startsWith("--- ")) {
      const candidate = stripDiffPrefix(line.slice(4));
      if (
        candidate === path ||
        (oldPath !== undefined && oldPath.length > 0 && candidate === oldPath)
      ) {
        return true;
      }
    } else if (line.startsWith("rename to ") && stripDiffPrefix(line.slice(10)) === path) {
      return true;
    }
  }
  return false;
}

function trimDiffSectionToBody(section: string): string {
  const lines = section.split("\n");
  const hunkIndex = lines.findIndex(
    (line) =>
      line.startsWith("@@") ||
      line.startsWith("Binary files ") ||
      line.startsWith("GIT binary patch") ||
      line.startsWith("rename from "),
  );
  if (hunkIndex === -1) {
    return section.trimEnd();
  }
  return lines.slice(hunkIndex).join("\n").trimEnd();
}

/**
 * Extracts the diff hunk(s) belonging to `path` (or `oldPath` for renames)
 * from a multi-file unified diff returned by `WorkspaceService.GetGitDiff`.
 */
export function extractFileDiff(
  unifiedDiff: string,
  path: string,
  oldPath?: string,
): string | undefined {
  if (unifiedDiff.trim().length === 0 || path.length === 0) {
    return undefined;
  }
  const sections = unifiedDiff.split(/(?=^diff --git )/m).filter((part) => part.length > 0);
  for (const section of sections) {
    if (sectionMatchesFile(section, path, oldPath)) {
      const body = trimDiffSectionToBody(section);
      return body.length > 0 ? body : undefined;
    }
  }
  return undefined;
}

export function classifyDiffLine(line: string): DiffLineKind {
  if (line.startsWith("@@")) {
    return "hunk";
  }
  if (line.startsWith("+++") || line.startsWith("---") || line.startsWith("diff --git ")) {
    return "meta";
  }
  if (line.startsWith("+")) {
    return "added";
  }
  if (line.startsWith("-")) {
    return "removed";
  }
  return "context";
}

const HUNK_HEADER_FULL_PATTERN = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(.*)$/;

/**
 * Splits a per-file unified diff into display rows, tracking the old/new line
 * numbers shown in the gutter. Hunk headers and file metadata keep an empty
 * gutter; removed rows use the old line number and added rows the new one.
 */
export function parseDiffRows(diff: string): DiffRow[] {
  if (diff.length === 0) {
    return [];
  }
  const rows: DiffRow[] = [];
  let oldLine = 0;
  let newLine = 0;
  for (const line of diff.split("\n")) {
    if (line.startsWith("@@")) {
      const match = HUNK_HEADER_FULL_PATTERN.exec(line);
      if (match !== null) {
        oldLine = Number(match[1]);
        newLine = Number(match[3]);
      }
      rows.push({ kind: "hunk", text: line });
      continue;
    }
    if (line.startsWith("\\")) {
      rows.push({ kind: "meta", text: line });
      continue;
    }
    const firstCharacter = line.charAt(0);
    if (
      line.length > 0 &&
      firstCharacter !== " " &&
      firstCharacter !== "+" &&
      firstCharacter !== "-"
    ) {
      rows.push({ kind: "meta", text: line });
      continue;
    }
    const kind = classifyDiffLine(line);
    switch (kind) {
      case "added":
        rows.push({ kind, number: newLine, newNumber: newLine, text: line });
        newLine += 1;
        break;
      case "removed":
        rows.push({ kind, number: oldLine, oldNumber: oldLine, text: line });
        oldLine += 1;
        break;
      case "context":
        rows.push({ kind, number: newLine, oldNumber: oldLine, newNumber: newLine, text: line });
        oldLine += 1;
        newLine += 1;
        break;
      default:
        rows.push({ kind, text: line });
        break;
    }
  }
  return rows;
}

/**
 * Parses a per-file unified diff into individual hunks so the UI can stage,
 * unstage, or discard a single hunk independently (ADR 0016).
 */
export function parseDiffHunks(fileDiff: string): ParsedDiffHunk[] {
  if (fileDiff.trim().length === 0) {
    return [];
  }
  const hunks: ParsedDiffHunk[] = [];
  let currentHeader: string | undefined;
  let oldStart = 0;
  let oldLines = 0;
  let newStart = 0;
  let newLines = 0;
  let currentLines: string[] = [];

  const flush = () => {
    if (currentHeader === undefined) {
      return;
    }
    const hunkText = [currentHeader, ...currentLines].join("\n");
    hunks.push({
      header: currentHeader,
      oldStart,
      oldLines,
      newStart,
      newLines,
      lines: currentLines,
      rows: parseDiffRows(hunkText),
    });
  };

  for (const line of fileDiff.split("\n")) {
    const match = HUNK_HEADER_FULL_PATTERN.exec(line);
    if (match !== null) {
      flush();
      currentHeader = line;
      oldStart = Number(match[1]);
      oldLines = match[2] === undefined ? 1 : Number(match[2]);
      newStart = Number(match[3]);
      newLines = match[4] === undefined ? 1 : Number(match[4]);
      currentLines = [];
      continue;
    }
    if (currentHeader !== undefined) {
      const ch = line.charAt(0);
      if (ch === "+" || ch === "-" || ch === " " || ch === "\\") {
        currentLines.push(line);
      }
    }
  }
  flush();
  return hunks;
}

/**
 * Serializes a single parsed hunk into a self-contained unified patch accepted
 * by `git apply --cached --unidiff-zero` / `git apply --reverse --unidiff-zero`.
 */
export function serializeHunkPatch(
  file: {
    readonly path: string;
    readonly oldPath?: string;
    readonly status?: string;
  },
  hunk: ParsedDiffHunk,
): string {
  const normalizedPath = file.path.replace(/\\/g, "/");
  const normalizedOld =
    file.oldPath !== undefined && file.oldPath.length > 0
      ? file.oldPath.replace(/\\/g, "/")
      : normalizedPath;
  const isNewFile =
    (file.status === "A" || file.status === "?") && hunk.oldStart === 0 && hunk.oldLines === 0;
  const isDeletedFile = file.status === "D" && hunk.newStart === 0 && hunk.newLines === 0;

  let actualOldCount = 0;
  let actualNewCount = 0;
  for (const line of hunk.lines) {
    if (line.startsWith("\\")) {
      continue;
    }
    if (line.startsWith("-")) {
      actualOldCount += 1;
    } else if (line.startsWith("+")) {
      actualNewCount += 1;
    } else {
      actualOldCount += 1;
      actualNewCount += 1;
    }
  }

  const fromHeader = isNewFile ? "--- /dev/null" : `--- a/${normalizedOld}`;
  const toHeader = isDeletedFile ? "+++ /dev/null" : `+++ b/${normalizedPath}`;
  const rangeHeader = `@@ -${hunk.oldStart},${actualOldCount} +${hunk.newStart},${actualNewCount} @@`;

  return `${[fromHeader, toHeader, rangeHeader, ...hunk.lines].join("\n")}\n`;
}

/**
 * Pairs unified diff rows into side-by-side Split view columns (`left` = old,
 * `right` = new), pairing consecutive removed/added blocks line-by-line.
 */
export function pairDiffRowsForSplitView(rows: readonly DiffRow[]): SplitDiffPair[] {
  const pairs: SplitDiffPair[] = [];
  let hunkCounter = -1;
  let index = 0;

  while (index < rows.length) {
    const row = rows[index];
    if (row === undefined) {
      index += 1;
      continue;
    }
    if (row.kind === "hunk") {
      hunkCounter += 1;
      pairs.push({ hunkIndex: hunkCounter, hunkHeader: row.text });
      index += 1;
      continue;
    }
    if (row.kind === "meta") {
      pairs.push({ metaText: row.text });
      index += 1;
      continue;
    }
    if (row.kind === "context") {
      pairs.push({ left: row, right: row });
      index += 1;
      continue;
    }
    if (row.kind === "removed") {
      const removedBlock: DiffRow[] = [];
      while (index < rows.length && rows[index]?.kind === "removed") {
        const item = rows[index];
        if (item !== undefined) {
          removedBlock.push(item);
        }
        index += 1;
      }
      const addedBlock: DiffRow[] = [];
      while (index < rows.length && rows[index]?.kind === "added") {
        const item = rows[index];
        if (item !== undefined) {
          addedBlock.push(item);
        }
        index += 1;
      }
      const pairCount = Math.max(removedBlock.length, addedBlock.length);
      for (let offset = 0; offset < pairCount; offset += 1) {
        const left = removedBlock[offset];
        const right = addedBlock[offset];
        pairs.push({
          ...(left === undefined ? {} : { left }),
          ...(right === undefined ? {} : { right }),
        });
      }
      continue;
    }
    if (row.kind === "added") {
      pairs.push({ right: row });
      index += 1;
      continue;
    }
    index += 1;
  }

  return pairs;
}

/**
 * Computes a deterministic 64-bit FNV-1a hex content hash over a file's current
 * diff hunks and status metadata so viewed-file state automatically resets when
 * subsequent agent turns modify the file.
 */
export function computeDiffContentHash(
  diffText: string,
  file?: Pick<GitFileChange, "status" | "insertions" | "deletions" | "staged" | "unstaged">,
): string {
  const payload =
    diffText.length > 0
      ? diffText
      : `${file?.status ?? ""}:${file?.insertions ?? 0}:${file?.deletions ?? 0}:${String(file?.staged ?? false)}:${String(file?.unstaged ?? false)}`;
  let hash = 0xcbf29ce484222325n;
  const prime = 0x100000001b3n;
  const mask = 0xffffffffffffffffn;
  for (let i = 0; i < payload.length; i += 1) {
    hash ^= BigInt(payload.charCodeAt(i));
    hash = (hash * prime) & mask;
  }
  return hash.toString(16).padStart(16, "0");
}

export function formatWorktreeDisplayPath(worktreePath: string): string {
  const normalized = worktreePath.replace(/\\/g, "/").replace(/\/+$/, "");
  if (normalized.length === 0) {
    return "";
  }
  const marker = "/.worktree/";
  const markerIndex = normalized.indexOf(marker);
  if (markerIndex !== -1) {
    return normalized.slice(markerIndex + 1);
  }
  const segments = normalized.split("/").filter((segment) => segment.length > 0);
  if (segments.length <= 2) {
    return normalized;
  }
  return `…/${segments.slice(-2).join("/")}`;
}

export function buildCommitPrompt(commitMessage: string): string {
  const trimmed = commitMessage.trim();
  if (trimmed.length > 0) {
    return `Stage and commit the current changes with message: ${trimmed}`;
  }
  return "Stage and commit the current changes with a concise Conventional Commit message.";
}

export function buildCreatePrPrompt(branch?: string): string {
  const trimmed = branch?.trim() ?? "";
  if (trimmed.length > 0) {
    return `Open a pull request for branch \`${trimmed}\` summarizing the current changes.`;
  }
  return "Open a pull request for this branch summarizing the current changes.";
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/**
 * Extracts the latest ACP `usage_update` token count from a session transcript,
 * without coupling to the transcript feature slice's internal folder.
 */
export function extractLatestTokenUsage(
  updates: readonly AcpUpdate[],
): TokenUsageSummary | undefined {
  for (let index = updates.length - 1; index >= 0; index -= 1) {
    const update = updates[index];
    if (update === undefined) {
      continue;
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(update.updateJson);
    } catch {
      continue;
    }
    if (
      !isRecord(parsed) ||
      parsed.sessionUpdate !== "usage_update" ||
      typeof parsed.used !== "number" ||
      typeof parsed.size !== "number" ||
      !Number.isFinite(parsed.used) ||
      !Number.isFinite(parsed.size)
    ) {
      continue;
    }
    const costAmount =
      isRecord(parsed.cost) && typeof parsed.cost.amount === "number"
        ? parsed.cost.amount
        : undefined;
    return {
      used: parsed.used,
      size: parsed.size,
      ...(costAmount === undefined ? {} : { costUsd: costAmount }),
    };
  }
  return undefined;
}

export function formatTokenCount(tokens: number): string {
  if (tokens >= 1_000_000) {
    return `${(tokens / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
  }
  if (tokens >= 1_000) {
    return `${(tokens / 1_000).toFixed(1).replace(/\.0$/, "")}k`;
  }
  return String(Math.max(0, Math.round(tokens)));
}

export function sortDirEntries(entries: readonly DirEntry[]): DirEntry[] {
  return [...entries].sort((left, right) => {
    if (left.isDir !== right.isDir) {
      return left.isDir ? -1 : 1;
    }
    return left.name.localeCompare(right.name);
  });
}

export function buildChangedDirectorySet(files: readonly GitFileChange[]): ReadonlySet<string> {
  const dirs = new Set<string>();
  for (const file of files) {
    const parts = file.path.replace(/\\/g, "/").split("/");
    for (let depth = 1; depth < parts.length; depth += 1) {
      dirs.add(parts.slice(0, depth).join("/"));
    }
  }
  return dirs;
}
