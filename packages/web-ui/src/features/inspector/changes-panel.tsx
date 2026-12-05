// SPDX-License-Identifier: AGPL-3.0-or-later

import type { GitFileChange } from "@soramux/proto-ts";
import { useEffect, useMemo, useRef, useState } from "react";
import Check from "~icons/solar/check-linear";
import ChevronDown from "~icons/solar/alt-arrow-down-linear";
import ChevronRight from "~icons/solar/alt-arrow-right-linear";
import ExternalLink from "~icons/solar/square-arrow-right-up-linear";
import FolderGit2 from "~icons/solar/folder-git-linear";
import GitBranch from "~icons/solar/git-branch-linear";
import GitPullRequest from "~icons/solar/git-pull-request-linear";
import RefreshCw from "~icons/solar/refresh-linear";
import { describeConnectError } from "../../api/errors";
import {
  invalidateSessionWorkspace,
  useGitDiff,
  useGitStatus,
  usePrStatus,
  useReadFile,
} from "../../api/workspace";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { EmptyState } from "../../components/ui/empty-state";
import { Input } from "../../components/ui/input";
import { m } from "../../paraglide/messages.js";
import { postInspectorPrompt } from "../../platform/use-window-lifecycle";
import { useSessionPromptDispatch } from "./session-prompt-bridge";
import { DiffCode } from "./diff-view";
import {
  buildCommitPrompt,
  buildCreatePrPrompt,
  extractFileDiff,
  parseDiffRows,
  splitPathParts,
  type DiffRow,
} from "./git-diff-parser";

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

function StatusTag({ status }: { readonly status: string }) {
  const letter = status.length > 0 ? status : "M";
  return (
    <span
      className={cn(
        "inline-flex w-5 shrink-0 items-center justify-center text-[11px] leading-none font-medium",
        statusColorClass(letter),
      )}
    >
      {letter}
    </span>
  );
}

function formatDiffDir(dir: string): string {
  if (dir.length === 0) {
    return "";
  }
  const segments = dir.split("/");
  if (segments.length <= 1) {
    return `${dir}/`;
  }
  return `…/${segments[segments.length - 1]}/`;
}

function UntrackedFileDiff({
  sessionId,
  filePath,
}: {
  readonly sessionId: string;
  readonly filePath: string;
}) {
  const file = useReadFile(sessionId, filePath, { maxBytes: 65_536, enabled: true });

  const rows = useMemo<readonly DiffRow[]>(() => {
    if (file.data === undefined || file.data.isBinary) {
      return [];
    }
    const lines = new TextDecoder().decode(file.data.content).split("\n");
    if (lines.length > 0 && lines[lines.length - 1] === "") {
      lines.pop();
    }
    return lines.map((line, index) => ({
      kind: "added" as const,
      number: index + 1,
      text: `+${line}`,
    }));
  }, [file.data]);

  if (file.isPending) {
    return <p className="px-3 py-2 text-xs text-tx3">{m.inspector_loading_file_preview()}</p>;
  }
  if (file.isError) {
    return <p className="px-3 py-2 text-xs text-destructive">{describeConnectError(file.error)}</p>;
  }
  if (file.data?.isBinary) {
    return <p className="px-3 py-2 text-xs text-tx3">{m.inspector_binary_preview()}</p>;
  }
  if (rows.length === 0) {
    return <p className="px-3 py-2 text-xs text-tx3">{m.inspector_empty_file()}</p>;
  }

  return (
    <>
      <DiffCode rows={rows} />
      {file.data?.truncated ? (
        <p className="px-3.5 py-2.5 text-[11px] text-tx3">{m.inspector_preview_truncated()}</p>
      ) : null}
    </>
  );
}

interface DiffSection {
  readonly label?: string;
  readonly diff: string;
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

  const sections = useMemo<readonly DiffSection[]>(() => {
    const next: DiffSection[] = [];
    if (file.staged && stagedDiff.data !== undefined) {
      const staged = extractFileDiff(stagedDiff.data.unifiedDiff, file.path, file.oldPath);
      if (staged !== undefined) {
        next.push({
          ...(file.unstaged ? { label: m.inspector_staged() } : {}),
          diff: staged,
        });
      }
    }
    if ((file.unstaged || !file.staged) && unstagedDiff.data !== undefined) {
      const unstaged = extractFileDiff(unstagedDiff.data.unifiedDiff, file.path, file.oldPath);
      if (unstaged !== undefined) {
        next.push({
          ...(file.staged ? { label: m.inspector_unstaged() } : {}),
          diff: unstaged,
        });
      }
    }
    return next;
  }, [file.oldPath, file.path, file.staged, file.unstaged, stagedDiff.data, unstagedDiff.data]);

  const loading =
    (file.staged && stagedDiff.isPending) ||
    ((file.unstaged || !file.staged) && unstagedDiff.isPending);
  const error = stagedDiff.error ?? unstagedDiff.error;

  if (loading) {
    return <p className="px-3 py-2 text-xs text-tx3">{m.inspector_loading_diff()}</p>;
  }
  if (error !== null && error !== undefined) {
    return <p className="px-3 py-2 text-xs text-destructive">{describeConnectError(error)}</p>;
  }
  if (sections.length === 0) {
    return <p className="px-3 py-2 text-xs text-tx3">{m.inspector_no_textual_diff()}</p>;
  }

  return (
    <div className="bg-s1 py-1">
      {sections.map((section, index) => (
        <div key={`${file.path}-${section.label ?? "diff"}-${index}`}>
          {section.label !== undefined ? (
            <p className="px-3.5 pt-2 pb-1 text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
              {section.label}
            </p>
          ) : null}
          <DiffCode rows={parseDiffRows(section.diff)} />
        </div>
      ))}
    </div>
  );
}

export function ChangesPanel({ sessionId }: { readonly sessionId: string }) {
  const gitStatus = useGitStatus(sessionId);
  const prStatus = usePrStatus(sessionId);
  const promptDispatch = useSessionPromptDispatch();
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
    const prompt = buildCommitPrompt(commitMessage);
    const dispatchedLocally = promptDispatch(sessionId, prompt);
    if (!dispatchedLocally && !postInspectorPrompt(sessionId, prompt)) {
      showPromptFeedback(noHostFeedback());
      return;
    }
    setCommitMessage("");
    showPromptFeedback(m.inspector_prompt_commit_sent());
  };

  const handleCreatePr = () => {
    const prompt = buildCreatePrPrompt(gitStatus.data?.branch);
    const dispatchedLocally = promptDispatch(sessionId, prompt);
    if (!dispatchedLocally && !postInspectorPrompt(sessionId, prompt)) {
      showPromptFeedback(noHostFeedback());
      return;
    }
    showPromptFeedback(m.inspector_prompt_pr_sent());
  };

  if (gitStatus.isPending) {
    return (
      <div className="flex h-full min-h-0 w-full flex-1 items-center justify-center p-6 text-xs text-tx3">
        {m.inspector_loading_git_status()}
      </div>
    );
  }

  if (gitStatus.isError) {
    return (
      <div className="flex h-full min-h-0 w-full flex-1 flex-col items-center justify-center gap-3 p-6">
        <p className="text-center text-xs text-destructive">
          {describeConnectError(gitStatus.error)}
        </p>
        <Button variant="outline" size="sm" onClick={handleRefresh}>
          <RefreshCw className="size-3.5" />
          {m.common_retry()}
        </Button>
      </div>
    );
  }

  const status = gitStatus.data;
  if (status === undefined || !status.isGitRepo) {
    return (
      <div className="flex h-full min-h-0 w-full flex-1 flex-col items-center justify-center p-5">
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
              <RefreshCw className="size-3.5" />
              {m.inspector_refresh()}
            </Button>
          }
        />
      </div>
    );
  }

  const files = status.files;
  const showAheadBehind = status.ahead > 0 || status.behind > 0;
  const pr = prStatus.data;
  const branchLabel = status.branch.length > 0 ? status.branch : m.inspector_detached_head();
  const branchMeta = [
    status.baseBranch.length > 0 ? m.inspector_from_branch({ branch: status.baseBranch }) : "",
    showAheadBehind ? `↑${status.ahead} ↓${status.behind}` : "",
  ]
    .filter((part) => part.length > 0)
    .join(" · ");

  return (
    <div className="flex h-full min-h-0 w-full flex-1 flex-col overflow-hidden">
      <div className="flex shrink-0 items-center gap-2 px-3.5 pt-3 pb-1">
        <span
          className="inline-flex h-6 min-w-0 items-center gap-1 bg-s2 px-2 text-tx2"
          title={status.worktreePath}
        >
          <GitBranch className="size-3.5 shrink-0" />
          <span className="max-w-[190px] truncate font-mono text-xs">{branchLabel}</span>
        </span>
        <span className="min-w-0 flex-1 truncate text-xs text-tx3">{branchMeta}</span>
        {pr?.hasPr ? (
          <a
            href={pr.url}
            target="_blank"
            rel="noreferrer"
            className="inline-flex shrink-0 items-center gap-1 text-xs text-tx2 hover:text-foreground"
            title={pr.title || `#${pr.prNumber}`}
          >
            <span>#{pr.prNumber}</span>
            {pr.state ? <span className="text-tx3">· {pr.state}</span> : null}
            <ExternalLink className="size-3.5" />
          </a>
        ) : (
          <span className="shrink-0 text-xs text-tx3">{m.inspector_no_pr()}</span>
        )}
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label={m.inspector_refresh_changes()}
          title={m.inspector_refresh()}
          onClick={handleRefresh}
          className="size-6 shrink-0 text-tx2 hover:text-foreground"
        >
          <RefreshCw className={cn("size-3.5", gitStatus.isFetching && "animate-spin")} />
        </Button>
      </div>

      <div className="flex shrink-0 items-center gap-2 px-3.5 pt-2 pb-1.5">
        <span className="min-w-0 flex-1 truncate text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
          {files.length === 0
            ? m.inspector_working_tree_clean()
            : files.length === 1
              ? m.inspector_uncommitted_files_one({ count: files.length })
              : m.inspector_uncommitted_files_other({ count: files.length })}
        </span>
        {status.totalInsertions > 0 ? (
          <span className="font-mono text-xs text-ok tabular-nums">+{status.totalInsertions}</span>
        ) : null}
        {status.totalDeletions > 0 ? (
          <span className="font-mono text-xs text-err tabular-nums">−{status.totalDeletions}</span>
        ) : null}
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-2">
        {files.length === 0 ? (
          <div className="flex h-full items-center justify-center px-2 py-8">
            <EmptyState
              icon={<FolderGit2 className="size-5" />}
              title={m.inspector_no_changes()}
              description={m.inspector_no_uncommitted_changes()}
            />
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
                      "flex h-7 w-full items-center gap-2 px-2 text-left text-[12.5px] text-tx2 transition-colors hover:bg-s2 hover:text-foreground",
                      "focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
                      isExpanded && "bg-s3 text-foreground",
                    )}
                  >
                    {isExpanded ? (
                      <ChevronDown className="size-3 shrink-0 text-tx3" />
                    ) : (
                      <ChevronRight className="size-3 shrink-0 text-tx3" />
                    )}
                    <StatusTag status={file.status} />
                    <span className="min-w-0 flex-1 truncate font-mono text-xs">
                      {parts.dir.length > 0 ? (
                        <span className="text-tx3">{formatDiffDir(parts.dir)}</span>
                      ) : null}
                      {parts.name}
                    </span>
                    {file.staged && !file.unstaged ? (
                      <span className="inline-flex h-5 shrink-0 items-center bg-ac px-1 text-[11px] leading-none font-medium text-ac-ink">
                        {m.inspector_staged()}
                      </span>
                    ) : null}
                    {file.insertions > 0 || file.deletions > 0 ? (
                      <>
                        <span className="shrink-0 font-mono text-[11px] text-ok tabular-nums">
                          +{file.insertions}
                        </span>
                        <span className="shrink-0 font-mono text-[11px] text-err tabular-nums">
                          −{file.deletions}
                        </span>
                      </>
                    ) : null}
                  </button>

                  {isExpanded ? (
                    <div className="mx-1 mt-0.5 mb-2 overflow-hidden bg-s1">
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

      <div className="flex shrink-0 flex-col gap-2 border-t border-background bg-side px-3.5 pt-3 pb-3.5">
        <label htmlFor="inspector-commit-msg" className="text-xs font-medium text-tx2">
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
          className="h-7 bg-s2 text-[13px]"
        />
        <div className="flex gap-2">
          <Button
            type="button"
            size="sm"
            className="h-6 flex-1"
            disabled={files.length === 0}
            onClick={handleCommit}
          >
            <Check className="size-3.5" />
            {m.inspector_commit()}
          </Button>
          <Button
            type="button"
            variant="primary"
            size="sm"
            className="h-6 flex-1"
            onClick={handleCreatePr}
          >
            <GitPullRequest className="size-3.5" />
            {m.inspector_create_pr()}
          </Button>
        </div>
        <p className="text-[11px] leading-4 text-tx3">{m.inspector_commit_hint()}</p>
        {promptFeedback !== undefined ? (
          <p role="status" className="text-center text-[11px] text-tx3">
            {promptFeedback}
          </p>
        ) : null}
      </div>
    </div>
  );
}
