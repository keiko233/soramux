// SPDX-License-Identifier: AGPL-3.0-or-later

import type { GitFileChange } from "@soramux/proto-ts";
import { useEffect, useMemo, useRef, useState } from "react";
import ChevronDown from "~icons/solar/alt-arrow-down-linear";
import ChevronRight from "~icons/solar/alt-arrow-right-linear";
import ExternalLink from "~icons/solar/square-arrow-right-up-linear";
import FolderGit2 from "~icons/solar/folder-git-linear";
import GitBranch from "~icons/solar/git-branch-linear";
import RefreshCw from "~icons/solar/refresh-linear";
import { describeConnectError } from "../../../../api/errors";
import {
  invalidateSessionWorkspace,
  useGitDiff,
  useGitStatus,
  usePrStatus,
  useReadFile,
} from "../../../../api/workspace";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import { EmptyState } from "../../../../components/ui/empty-state";
import { Input } from "../../../../components/ui/input";
import { m } from "../../../../paraglide/messages.js";
import { postInspectorPrompt } from "../../../../platform/use-window-lifecycle";
import {
  buildCommitPrompt,
  buildCreatePrPrompt,
  classifyDiffLine,
  extractFileDiff,
  formatWorktreeDisplayPath,
  splitPathParts,
} from "./git-diff-parser";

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
    case "U":
      return "text-destructive";
    default:
      return "text-muted-foreground";
  }
}

function diffLineClass(line: string): string {
  switch (classifyDiffLine(line)) {
    case "hunk":
      return "bg-muted/40 text-muted-foreground";
    case "added":
      return "bg-diff-added-bg/50 text-diff-added";
    case "removed":
      return "bg-diff-removed-bg/50 text-diff-removed";
    case "meta":
      return "text-muted-foreground";
    case "context":
      return "text-foreground/80";
  }
}

function UntrackedFileDiff({
  sessionId,
  filePath,
}: {
  readonly sessionId: string;
  readonly filePath: string;
}) {
  const file = useReadFile(sessionId, filePath, { maxBytes: 65_536, enabled: true });

  const lines = useMemo(() => {
    if (file.data === undefined || file.data.isBinary) {
      return [];
    }
    const decoded = new TextDecoder().decode(file.data.content);
    return decoded.split("\n");
  }, [file.data]);

  if (file.isPending) {
    return (
      <p className="px-3 py-2 text-xs text-muted-foreground">
        {m.inspector_loading_file_preview()}
      </p>
    );
  }
  if (file.isError) {
    return <p className="px-3 py-2 text-xs text-destructive">{describeConnectError(file.error)}</p>;
  }
  if (file.data?.isBinary) {
    return (
      <p className="px-3 py-2 text-xs text-muted-foreground">{m.inspector_binary_untracked()}</p>
    );
  }
  if (lines.length === 0) {
    return (
      <p className="px-3 py-2 text-xs text-muted-foreground">{m.inspector_empty_untracked()}</p>
    );
  }

  return (
    <div className="overflow-x-auto font-mono text-[11px] leading-[1.6]">
      {lines.map((line, index) => (
        <div
          key={`${filePath}-${index}`}
          className="bg-diff-added-bg/40 px-3 whitespace-pre text-diff-added"
        >
          +{line}
        </div>
      ))}
      {file.data?.truncated ? (
        <div className="border-t border-border px-3 py-1 text-[11px] text-muted-foreground">
          {m.inspector_preview_truncated()}
        </div>
      ) : null}
    </div>
  );
}

function TrackedFileDiff({
  sessionId,
  file,
}: {
  readonly sessionId: string;
  readonly file: GitFileChange;
}) {
  const unstagedDiff = useGitDiff(sessionId, false, file.unstaged || !file.staged);
  const stagedDiff = useGitDiff(sessionId, true, file.staged);

  const combinedDiff = useMemo(() => {
    const sections: string[] = [];
    if (file.staged && stagedDiff.data !== undefined) {
      const staged = extractFileDiff(stagedDiff.data.unifiedDiff, file.path, file.oldPath);
      if (staged !== undefined) {
        sections.push(file.unstaged ? `# Staged\n${staged}` : staged);
      }
    }
    if ((file.unstaged || !file.staged) && unstagedDiff.data !== undefined) {
      const unstaged = extractFileDiff(unstagedDiff.data.unifiedDiff, file.path, file.oldPath);
      if (unstaged !== undefined) {
        sections.push(file.staged ? `# Unstaged\n${unstaged}` : unstaged);
      }
    }
    return sections.join("\n");
  }, [file.oldPath, file.path, file.staged, file.unstaged, stagedDiff.data, unstagedDiff.data]);

  const loading =
    (file.staged && stagedDiff.isPending) ||
    ((file.unstaged || !file.staged) && unstagedDiff.isPending);
  const error = stagedDiff.error ?? unstagedDiff.error;

  if (loading) {
    return <p className="px-3 py-2 text-xs text-muted-foreground">{m.inspector_loading_diff()}</p>;
  }
  if (error !== null && error !== undefined) {
    return <p className="px-3 py-2 text-xs text-destructive">{describeConnectError(error)}</p>;
  }
  if (combinedDiff.length === 0) {
    return (
      <p className="px-3 py-2 text-xs text-muted-foreground">{m.inspector_no_textual_diff()}</p>
    );
  }

  return (
    <div className="overflow-x-auto py-1 font-mono text-[11px] leading-[1.6]">
      {combinedDiff.split("\n").map((line, index) => (
        <div
          key={`${file.path}-${index}`}
          className={cn("px-3 whitespace-pre", diffLineClass(line))}
        >
          {line.length === 0 ? " " : line}
        </div>
      ))}
    </div>
  );
}

export function ChangesPanel({ sessionId }: { readonly sessionId: string }) {
  const gitStatus = useGitStatus(sessionId);
  const prStatus = usePrStatus(sessionId);
  const [expandedFile, setExpandedFile] = useState<string | undefined>(undefined);
  const [commitMessage, setCommitMessage] = useState("");
  const [promptFeedback, setPromptFeedback] = useState<string | undefined>(undefined);
  const feedbackTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  useEffect(
    () => () => {
      if (feedbackTimerRef.current !== undefined) {
        clearTimeout(feedbackTimerRef.current);
      }
    },
    [],
  );

  const showPromptFeedback = (label: string) => {
    setPromptFeedback(label);
    if (feedbackTimerRef.current !== undefined) {
      clearTimeout(feedbackTimerRef.current);
    }
    feedbackTimerRef.current = setTimeout(() => {
      feedbackTimerRef.current = undefined;
      setPromptFeedback(undefined);
    }, 2500);
  };

  const handleRefresh = () => {
    void invalidateSessionWorkspace(sessionId);
  };

  const noHostFeedback = () => m.inspector_prompt_no_host();

  const handleCommit = () => {
    if (!postInspectorPrompt(sessionId, buildCommitPrompt(commitMessage))) {
      showPromptFeedback(noHostFeedback());
      return;
    }
    setCommitMessage("");
    showPromptFeedback(m.inspector_prompt_commit_sent());
  };

  const handleCreatePr = () => {
    if (!postInspectorPrompt(sessionId, buildCreatePrPrompt(gitStatus.data?.branch))) {
      showPromptFeedback(noHostFeedback());
      return;
    }
    showPromptFeedback(m.inspector_prompt_pr_sent());
  };

  if (gitStatus.isPending) {
    return (
      <div className="flex min-h-0 flex-1 items-center justify-center p-6 text-xs text-muted-foreground">
        {m.inspector_loading_git_status()}
      </div>
    );
  }

  if (gitStatus.isError) {
    return (
      <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 p-6">
        <p className="text-center text-xs text-destructive">
          {describeConnectError(gitStatus.error)}
        </p>
        <Button variant="outline" size="sm" onClick={handleRefresh}>
          <RefreshCw className="size-4" />
          {m.common_retry()}
        </Button>
      </div>
    );
  }

  const status = gitStatus.data;
  if (status === undefined || !status.isGitRepo) {
    return (
      <div className="flex min-h-0 flex-1 flex-col items-center justify-center p-5">
        <EmptyState
          icon={<FolderGit2 className="size-5" />}
          title={m.inspector_not_git_title()}
          description={
            status?.worktreePath
              ? m.inspector_not_git_with_path({ path: status.worktreePath })
              : m.inspector_not_git_scratch()
          }
          action={
            <Button variant="outline" size="sm" onClick={handleRefresh} className="mt-2">
              <RefreshCw className="size-4" />
              {m.inspector_refresh()}
            </Button>
          }
        />
      </div>
    );
  }

  const files = status.files;
  const worktreeDisplay = formatWorktreeDisplayPath(status.worktreePath);
  const showAheadBehind = status.baseBranch.length > 0 || status.ahead > 0 || status.behind > 0;
  const pr = prStatus.data;

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex shrink-0 flex-col gap-2 border-b border-border px-4 py-3.5">
        <div className="flex items-center gap-2 text-[13px]">
          <GitBranch className="size-3.5 shrink-0 text-muted-foreground" />
          <span
            className="min-w-0 flex-1 truncate font-mono text-xs text-foreground"
            title={status.branch || "(detached)"}
          >
            {status.branch || "(detached)"}
          </span>
          {showAheadBehind ? (
            <span className="shrink-0 text-xs text-muted-foreground">
              {status.baseBranch.length > 0
                ? m.inspector_from_branch({ branch: status.baseBranch })
                : ""}
              ↑{status.ahead} ↓{status.behind}
            </span>
          ) : null}
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={m.inspector_refresh_changes()}
            title={m.inspector_refresh()}
            onClick={handleRefresh}
            className="size-6 shrink-0 text-muted-foreground hover:text-foreground"
          >
            <RefreshCw className={cn("size-4", gitStatus.isFetching && "animate-spin")} />
          </Button>
        </div>

        <div className="flex items-center gap-2 text-xs text-muted-foreground">
          {worktreeDisplay.length > 0 ? (
            <span className="min-w-0 flex-1 truncate font-mono" title={status.worktreePath}>
              {worktreeDisplay}
            </span>
          ) : (
            <span className="flex-1" />
          )}
          {pr?.hasPr ? (
            <a
              href={pr.url}
              target="_blank"
              rel="noreferrer"
              className="inline-flex shrink-0 items-center gap-1 text-xs text-foreground/90 underline-offset-4 hover:underline"
              title={pr.title || `PR #${pr.prNumber}`}
            >
              <span>#{pr.prNumber}</span>
              {pr.state ? <span className="text-muted-foreground">· {pr.state}</span> : null}
              <ExternalLink className="size-3.5 text-muted-foreground" />
            </a>
          ) : (
            <span className="shrink-0">{m.inspector_no_pr()}</span>
          )}
        </div>
      </div>

      <div className="flex shrink-0 items-center justify-between px-4 pt-3 pb-1.5 text-xs">
        <span className="font-medium text-muted-foreground">
          {files.length === 0
            ? m.inspector_working_tree_clean()
            : files.length === 1
              ? m.inspector_uncommitted_files_one({ count: files.length })
              : m.inspector_uncommitted_files_other({ count: files.length })}
        </span>
        {status.totalInsertions > 0 || status.totalDeletions > 0 ? (
          <span className="flex items-center gap-1.5 font-mono text-xs">
            {status.totalInsertions > 0 ? (
              <span className="text-diff-added">+{status.totalInsertions}</span>
            ) : null}
            {status.totalDeletions > 0 ? (
              <span className="text-diff-removed">−{status.totalDeletions}</span>
            ) : null}
          </span>
        ) : null}
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-3">
        {files.length === 0 ? (
          <div className="px-2 py-8 text-center text-xs text-muted-foreground">
            {m.inspector_no_uncommitted_changes()}
          </div>
        ) : (
          <div className="flex flex-col gap-px">
            {files.map((file) => {
              const parts = splitPathParts(file.path);
              const isExpanded = expandedFile === file.path;
              return (
                <div key={file.path} className="flex flex-col">
                  <button
                    type="button"
                    aria-expanded={isExpanded}
                    onClick={() => setExpandedFile(isExpanded ? undefined : file.path)}
                    title={file.oldPath.length > 0 ? `${file.oldPath} → ${file.path}` : file.path}
                    className={cn(
                      "flex h-7 w-full items-center gap-1.5 rounded-md px-2 text-left text-xs text-foreground/90 transition-colors hover:bg-muted hover:text-foreground",
                      "focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                      isExpanded && "bg-muted/70 text-foreground",
                    )}
                  >
                    {isExpanded ? (
                      <ChevronDown className="size-3.5 shrink-0 text-muted-foreground" />
                    ) : (
                      <ChevronRight className="size-3.5 shrink-0 text-muted-foreground" />
                    )}
                    <span
                      className={cn(
                        "w-4 shrink-0 font-mono text-[11px] font-semibold",
                        statusColorClass(file.status),
                      )}
                    >
                      {file.status || "M"}
                    </span>
                    <span className="min-w-0 flex-1 truncate">
                      <span>{parts.name}</span>
                      {parts.dir.length > 0 ? (
                        <span className="ml-1.5 text-xs text-muted-foreground">{parts.dir}</span>
                      ) : null}
                    </span>
                    {file.staged && !file.unstaged ? (
                      <span className="rounded bg-muted px-1 text-[10px] text-muted-foreground">
                        {m.inspector_staged()}
                      </span>
                    ) : null}
                    {file.insertions > 0 ? (
                      <span className="shrink-0 font-mono text-xs text-diff-added">
                        +{file.insertions}
                      </span>
                    ) : null}
                    {file.deletions > 0 ? (
                      <span className="shrink-0 font-mono text-xs text-diff-removed">
                        −{file.deletions}
                      </span>
                    ) : null}
                  </button>

                  {isExpanded ? (
                    <div className="mx-1 my-1.5 overflow-hidden rounded-lg border border-border bg-background">
                      {file.status === "?" && !file.staged ? (
                        <UntrackedFileDiff sessionId={sessionId} filePath={file.path} />
                      ) : (
                        <TrackedFileDiff sessionId={sessionId} file={file} />
                      )}
                    </div>
                  ) : null}
                </div>
              );
            })}
          </div>
        )}
      </div>

      <div className="flex shrink-0 flex-col gap-2 border-t border-border px-4 pt-3 pb-4">
        <label htmlFor="inspector-commit-msg" className="sr-only">
          {m.inspector_commit_label()}
        </label>
        <Input
          id="inspector-commit-msg"
          value={commitMessage}
          onChange={(event) => setCommitMessage(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.nativeEvent.isComposing && files.length > 0) {
              event.preventDefault();
              handleCommit();
            }
          }}
          placeholder={m.inspector_commit_placeholder()}
          className="h-8.5 bg-background text-[13px]"
        />
        <div className="flex gap-2">
          <Button
            type="button"
            size="sm"
            className="h-8.5 flex-1"
            disabled={files.length === 0}
            onClick={handleCommit}
          >
            {m.inspector_commit()}
          </Button>
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="h-8.5 flex-1"
            onClick={handleCreatePr}
          >
            {m.inspector_create_pr()}
          </Button>
        </div>
        {promptFeedback !== undefined ? (
          <p role="status" className="text-center text-[11px] text-muted-foreground">
            {promptFeedback}
          </p>
        ) : null}
      </div>
    </div>
  );
}
