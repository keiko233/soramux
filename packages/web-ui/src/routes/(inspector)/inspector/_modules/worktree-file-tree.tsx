// SPDX-License-Identifier: AGPL-3.0-or-later

import type { GitFileChange } from "@soramux/proto-ts";
import { useMemo, useState } from "react";
import ChevronDown from "~icons/solar/alt-arrow-down-linear";
import ChevronRight from "~icons/solar/alt-arrow-right-linear";
import FileText from "~icons/solar/document-text-linear";
import Folder from "~icons/solar/folder-2-linear";
import RefreshCw from "~icons/solar/refresh-linear";
import { describeConnectError } from "../../../../api/errors";
import {
  invalidateSessionWorkspace,
  useGitStatus,
  useListDirectory,
} from "../../../../api/workspace";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import { m } from "../../../../paraglide/messages.js";
import { buildChangedDirectorySet, sortDirEntries } from "./git-diff-parser";

function statusColorClass(status: string): string {
  switch (status) {
    case "M":
      return "text-warning";
    case "A":
    case "?":
      return "text-diff-added";
    case "D":
      return "text-diff-removed";
    case "R":
    case "C":
      return "text-status-completed";
    default:
      return "text-muted-foreground";
  }
}

function DirectoryBranch({
  sessionId,
  relativePath,
  depth,
  changedFiles,
  changedDirs,
}: {
  readonly sessionId: string;
  readonly relativePath: string;
  readonly depth: number;
  readonly changedFiles: ReadonlyMap<string, GitFileChange>;
  readonly changedDirs: ReadonlySet<string>;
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
      <div
        className="py-1 text-xs text-muted-foreground"
        style={{ paddingLeft: `${depth * 14 + 12}px` }}
      >
        {m.inspector_loading_directory()}
      </div>
    );
  }

  if (listing.isError) {
    return (
      <div
        className="py-1 text-xs text-destructive"
        style={{ paddingLeft: `${depth * 14 + 12}px` }}
      >
        {describeConnectError(listing.error)}
      </div>
    );
  }

  if (sortedEntries.length === 0) {
    return (
      <div
        className="py-1 text-xs text-muted-foreground"
        style={{ paddingLeft: `${depth * 14 + 12}px` }}
      >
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
                style={{ paddingLeft: `${depth * 14 + 8}px` }}
                className="flex h-7 w-full items-center gap-1.5 rounded-md pr-2 text-left text-xs text-foreground/85 transition-colors hover:bg-muted hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none"
              >
                {isOpen ? (
                  <ChevronDown className="size-3.5 shrink-0 text-muted-foreground" />
                ) : (
                  <ChevronRight className="size-3.5 shrink-0 text-muted-foreground" />
                )}
                <Folder className="size-3.5 shrink-0 text-muted-foreground" />
                <span className="min-w-0 flex-1 truncate">{entry.name}</span>
                {hasChangedChild ? (
                  <span
                    className="size-1.5 shrink-0 rounded-full bg-warning"
                    aria-label={m.inspector_file_contains_changes()}
                  />
                ) : null}
              </button>
              {isOpen ? (
                <DirectoryBranch
                  sessionId={sessionId}
                  relativePath={entryPath}
                  depth={depth + 1}
                  changedFiles={changedFiles}
                  changedDirs={changedDirs}
                />
              ) : null}
            </div>
          );
        }

        const change = changedFiles.get(entryPath);
        return (
          <div
            key={entryPath}
            style={{ paddingLeft: `${depth * 14 + 26}px` }}
            title={entryPath}
            className="flex h-7 items-center gap-1.5 rounded-md pr-2 text-xs text-foreground/85 hover:bg-muted/50"
          >
            <FileText className="size-3.5 shrink-0 text-muted-foreground/80" />
            <span
              className={cn(
                "min-w-0 flex-1 truncate",
                change !== undefined && statusColorClass(change.status),
              )}
            >
              {entry.name}
            </span>
            {change !== undefined ? (
              <span
                className={cn(
                  "shrink-0 font-mono text-[11px] font-semibold",
                  statusColorClass(change.status),
                )}
              >
                {change.status || "M"}
              </span>
            ) : null}
          </div>
        );
      })}
    </div>
  );
}

export function WorktreeFileTree({ sessionId }: { readonly sessionId: string }) {
  const gitStatus = useGitStatus(sessionId);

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
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex shrink-0 items-center justify-between border-b border-border px-3 py-2">
        <span className="truncate font-mono text-[11px] text-muted-foreground">
          {gitStatus.data?.worktreePath || m.inspector_worktree_root()}
        </span>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label={m.inspector_refresh_files()}
          title={m.inspector_refresh()}
          onClick={() => void invalidateSessionWorkspace(sessionId)}
          className="size-6 shrink-0 text-muted-foreground hover:text-foreground"
        >
          <RefreshCw className="size-3.5" />
        </Button>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto p-2">
        <DirectoryBranch
          sessionId={sessionId}
          relativePath=""
          depth={0}
          changedFiles={changedFiles}
          changedDirs={changedDirs}
        />
      </div>
    </div>
  );
}
