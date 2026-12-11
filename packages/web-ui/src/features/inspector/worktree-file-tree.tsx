// SPDX-License-Identifier: AGPL-3.0-or-later

import type { GitFileChange } from "@soramux/proto-ts";
import { useMemo, useState } from "react";
import ChevronDown from "~icons/solar/alt-arrow-down-linear";
import ChevronRight from "~icons/solar/alt-arrow-right-linear";
import FileIcon from "~icons/solar/file-linear";
import Folder from "~icons/solar/folder-2-linear";
import GitBranch from "~icons/solar/git-branch-linear";
import RefreshCw from "~icons/solar/refresh-linear";
import { describeConnectError } from "../../api/errors";
import { invalidateSessionWorkspace, useGitStatus, useListDirectory } from "../../api/workspace";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { m } from "../../paraglide/messages.js";
import {
  buildChangedDirectorySet,
  formatWorktreeDisplayPath,
  sortDirEntries,
} from "./git-diff-parser";
import { InlineFileEditor } from "./inline-file-editor";

const LANGUAGE_BY_EXTENSION: Readonly<Record<string, string>> = {
  bash: "Shell",
  c: "C",
  cc: "C++",
  cjs: "JavaScript",
  cpp: "C++",
  cs: "C#",
  css: "CSS",
  go: "Go",
  h: "C",
  hpp: "C++",
  html: "HTML",
  java: "Java",
  js: "JavaScript",
  json: "JSON",
  jsonc: "JSON",
  jsx: "JSX",
  kt: "Kotlin",
  md: "Markdown",
  mdx: "MDX",
  mjs: "JavaScript",
  php: "PHP",
  proto: "Protobuf",
  ps1: "PowerShell",
  py: "Python",
  rb: "Ruby",
  rs: "Rust",
  scss: "SCSS",
  sh: "Shell",
  sql: "SQL",
  svelte: "Svelte",
  swift: "Swift",
  toml: "TOML",
  ts: "TypeScript",
  tsx: "TSX",
  vue: "Vue",
  yaml: "YAML",
  yml: "YAML",
  zsh: "Shell",
};

function fileLanguage(path: string): string {
  const name = path.split("/").pop() ?? path;
  if (name === "Dockerfile" || name === "Makefile") {
    return name;
  }
  const extension = name.includes(".") ? name.split(".").pop()?.toLowerCase() : undefined;
  if (extension === undefined) {
    return m.inspector_file_language_text();
  }
  return LANGUAGE_BY_EXTENSION[extension] ?? extension.toUpperCase();
}

function statusColorClass(status: string): string {
  switch (status) {
    case "M":
      return "text-warning";
    case "A":
    case "?":
      return "text-ok";
    case "D":
    case "U":
      return "text-err";
    case "R":
    case "C":
      return "text-status-completed";
    default:
      return "text-tx2";
  }
}

function DirectoryBranch({
  sessionId,
  relativePath,
  depth,
  changedFiles,
  changedDirs,
  selectedPath,
  onSelectFile,
}: {
  readonly sessionId: string;
  readonly relativePath: string;
  readonly depth: number;
  readonly changedFiles: ReadonlyMap<string, GitFileChange>;
  readonly changedDirs: ReadonlySet<string>;
  readonly selectedPath: string | undefined;
  readonly onSelectFile: (path: string) => void;
}) {
  const listing = useListDirectory(sessionId, relativePath, true);
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());

  const sortedEntries = useMemo(
    () => sortDirEntries(listing.data?.entries ?? []),
    [listing.data?.entries],
  );

  const toggleDir = (childPath: string) => {
    setExpanded((current) => {
      const next = new Set(current);
      if (next.has(childPath)) {
        next.delete(childPath);
      } else {
        next.add(childPath);
      }
      return next;
    });
  };

  if (listing.isPending) {
    return (
      <div className="py-1 text-xs text-tx3" style={{ paddingLeft: `${depth * 16 + 8}px` }}>
        {m.inspector_loading_directory()}
      </div>
    );
  }

  if (listing.isError) {
    return (
      <div className="py-1 text-xs text-destructive" style={{ paddingLeft: `${depth * 16 + 8}px` }}>
        {describeConnectError(listing.error)}
      </div>
    );
  }

  if (sortedEntries.length === 0) {
    return (
      <div className="py-1 text-xs text-tx3" style={{ paddingLeft: `${depth * 16 + 8}px` }}>
        {m.inspector_empty_directory()}
      </div>
    );
  }

  return (
    <div className="flex flex-col gap-px">
      {sortedEntries.map((entry) => {
        const entryPath = relativePath.length === 0 ? entry.name : `${relativePath}/${entry.name}`;
        if (entry.isDir) {
          const isOpen = expanded.has(entryPath);
          const hasChangedChild = changedDirs.has(entryPath);
          return (
            <div key={entryPath} className="flex flex-col">
              <button
                type="button"
                aria-expanded={isOpen}
                onClick={() => toggleDir(entryPath)}
                style={{ paddingLeft: `${depth * 16 + 8}px` }}
                className="flex h-8 w-full items-center gap-2 pr-2 text-left text-[13px] text-tx2 transition-colors hover:bg-s2 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
              >
                {isOpen ? (
                  <ChevronDown className="size-3 shrink-0 text-tx3" />
                ) : (
                  <ChevronRight className="size-3 shrink-0 text-tx3" />
                )}
                <Folder className="size-3.5 shrink-0 text-tx3" />
                <span className="min-w-0 flex-1 truncate">{entry.name}</span>
                {hasChangedChild ? (
                  <span className="shrink-0 text-[11px] text-warning">
                    {m.inspector_file_contains_changes()}
                  </span>
                ) : null}
              </button>
              {isOpen ? (
                <DirectoryBranch
                  sessionId={sessionId}
                  relativePath={entryPath}
                  depth={depth + 1}
                  changedFiles={changedFiles}
                  changedDirs={changedDirs}
                  selectedPath={selectedPath}
                  onSelectFile={onSelectFile}
                />
              ) : null}
            </div>
          );
        }

        const change = changedFiles.get(entryPath);
        const isSelected = selectedPath === entryPath;
        return (
          <button
            key={entryPath}
            type="button"
            aria-pressed={isSelected}
            onClick={() => onSelectFile(entryPath)}
            style={{ paddingLeft: `${depth * 16 + 34}px` }}
            title={entryPath}
            className={cn(
              "flex h-8 w-full items-center gap-2 pr-2 text-left transition-colors hover:bg-s2 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
              isSelected ? "bg-s3 text-foreground" : "text-tx2",
            )}
          >
            <FileIcon className="size-3.5 shrink-0 text-tx2" />
            <span
              className={cn(
                "min-w-0 flex-1 truncate font-mono text-xs",
                change !== undefined
                  ? statusColorClass(change.status)
                  : isSelected
                    ? "text-foreground"
                    : "text-tx2",
              )}
            >
              {entry.name}
            </span>
            {change !== undefined ? (
              <span
                className={cn(
                  "shrink-0 text-[11px] font-semibold",
                  statusColorClass(change.status),
                )}
              >
                {change.status || "M"}
              </span>
            ) : null}
          </button>
        );
      })}
    </div>
  );
}

export function WorktreeFileTree({ sessionId }: { readonly sessionId: string }) {
  const gitStatus = useGitStatus(sessionId);
  const [selectedPath, setSelectedPath] = useState<string | undefined>(undefined);

  const changedFiles = useMemo(() => {
    const map = new Map<string, GitFileChange>();
    for (const file of gitStatus.data?.files ?? []) {
      map.set(file.path.replace(/\\/g, "/"), file);
    }
    return map;
  }, [gitStatus.data?.files]);

  const changedDirs = useMemo(
    () => buildChangedDirectorySet(gitStatus.data?.files ?? []),
    [gitStatus.data?.files],
  );

  return (
    <div className="flex h-full min-h-0 w-full flex-1 flex-col overflow-hidden">
      <div className="flex shrink-0 items-center gap-2 px-3.5 py-2.5">
        <GitBranch className="size-3.5 shrink-0 text-tx3" />
        <span
          className="min-w-0 flex-1 truncate font-mono text-xs text-tx2"
          title={gitStatus.data?.worktreePath}
        >
          {gitStatus.data?.worktreePath
            ? formatWorktreeDisplayPath(gitStatus.data.worktreePath)
            : m.inspector_worktree_root()}
        </span>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label={m.inspector_refresh_files()}
          title={m.inspector_refresh()}
          onClick={() => void invalidateSessionWorkspace(sessionId)}
          className="size-6 shrink-0 text-tx2 hover:text-foreground"
        >
          <RefreshCw className="size-3.5" />
        </Button>
      </div>
      <div
        className={cn(
          "min-h-0 overflow-y-auto px-2 pb-2",
          selectedPath === undefined
            ? "flex-1"
            : "max-h-[min(360px,45%)] shrink-0 border-b border-background",
        )}
      >
        <DirectoryBranch
          sessionId={sessionId}
          relativePath=""
          depth={0}
          changedFiles={changedFiles}
          changedDirs={changedDirs}
          selectedPath={selectedPath}
          onSelectFile={setSelectedPath}
        />
      </div>
      {selectedPath !== undefined ? (
        <InlineFileEditor
          sessionId={sessionId}
          path={selectedPath}
          languageLabel={fileLanguage(selectedPath)}
        />
      ) : null}
    </div>
  );
}
