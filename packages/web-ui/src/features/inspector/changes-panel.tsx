// SPDX-License-Identifier: AGPL-3.0-or-later

import { GitDiffScope, type GitFileChange } from "@soramux/proto-ts";
import { useEffect, useMemo, useRef, useState } from "react";
import ArrowUpIcon from "~icons/solar/arrow-up-linear";
import BotIcon from "~icons/solar/bot-linear";
import Check from "~icons/solar/check-linear";
import ChatSquare from "~icons/solar/chat-square-linear";
import ChevronDown from "~icons/solar/alt-arrow-down-linear";
import ChevronRight from "~icons/solar/alt-arrow-right-linear";
import ExternalLink from "~icons/solar/square-arrow-right-up-linear";
import FolderGit2 from "~icons/solar/folder-git-linear";
import GitBranch from "~icons/solar/git-branch-linear";
import GitPullRequest from "~icons/solar/git-pull-request-linear";
import RefreshCw from "~icons/solar/refresh-linear";
import { describeConnectError } from "../../api/errors";
import { useSendPrompt } from "../../api/sessions";
import { invalidateSessionWorkspace, useGitStatus, usePrStatus } from "../../api/workspace";
import {
  useCreatePullRequest,
  useDiscardGitChanges,
  useGitCommit,
  useGitPush,
  useScopedGitDiff,
  useSetFileViewed,
  useStageGitChanges,
  useUnstageGitChanges,
  useViewedFiles,
} from "../../api/workspace-git";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../components/ui/dialog";
import { EmptyState } from "../../components/ui/empty-state";
import { Input } from "../../components/ui/input";
import { Textarea } from "../../components/ui/textarea";
import { m } from "../../paraglide/messages.js";
import { postInspectorPrompt } from "../../platform/use-window-lifecycle";
import { formatDiffReviewBatch, type DraftDiffReviewComment } from "./diff-review-comments";
import { InteractiveDiffView, type DiffViewMode } from "./diff-view";
import {
  buildCommitPrompt,
  buildCreatePrPrompt,
  computeDiffContentHash,
  extractFileDiff,
  serializeHunkPatch,
  splitPathParts,
  type ParsedDiffHunk,
} from "./git-diff-parser";
import { useSessionPromptDispatch } from "./session-prompt-bridge";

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

function extractDiffPathsFromSectionHeaders(unifiedDiff: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const line of unifiedDiff.split("\n")) {
    if (!line.startsWith("+++ b/")) {
      continue;
    }
    const path = line.slice("+++ b/".length).trim();
    if (path.length > 0 && !seen.has(path)) {
      seen.add(path);
      out.push(path);
    }
  }
  return out;
}

export function ChangesPanel({ sessionId }: { readonly sessionId: string }) {
  const gitStatus = useGitStatus(sessionId);
  const prStatus = usePrStatus(sessionId);
  const viewedFilesQuery = useViewedFiles(sessionId);
  const setFileViewed = useSetFileViewed();
  const stageMutation = useStageGitChanges();
  const unstageMutation = useUnstageGitChanges();
  const discardMutation = useDiscardGitChanges();
  const commitMutation = useGitCommit();
  const pushMutation = useGitPush();
  const createPrMutation = useCreatePullRequest();
  const sendPromptMutation = useSendPrompt();
  const promptDispatch = useSessionPromptDispatch();

  const [scope, setScope] = useState<GitDiffScope>(GitDiffScope.ALL_UNCOMMITTED);
  const [viewMode, setViewMode] = useState<DiffViewMode>("unified");
  const [expandedFile, setExpandedFile] = useState<string | undefined>(undefined);
  const [confirmDiscardPath, setConfirmDiscardPath] = useState<string | undefined>(undefined);
  const [commitMessage, setCommitMessage] = useState("");
  const [stageAllIfEmpty, setStageAllIfEmpty] = useState(true);
  const [amendCommit, setAmendCommit] = useState(false);
  const [reviewComments, setReviewComments] = useState<readonly DraftDiffReviewComment[]>([]);
  const [feedback, setFeedback] = useState<string | undefined>(undefined);
  const [prDialogOpen, setPrDialogOpen] = useState(false);
  const [prTitle, setPrTitle] = useState("");
  const [prBody, setPrBody] = useState("");
  const [prBaseBranch, setPrBaseBranch] = useState("");
  const [prDraft, setPrDraft] = useState(false);
  const [prPushFirst, setPrPushFirst] = useState(true);
  const feedbackTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const scopedDiff = useScopedGitDiff({
    sessionId,
    scope,
    includeUntracked: scope !== GitDiffScope.STAGED,
    enabled: gitStatus.data?.isGitRepo === true,
  });

  useEffect(
    () => () => {
      if (feedbackTimerRef.current !== undefined) {
        clearTimeout(feedbackTimerRef.current);
      }
    },
    [],
  );

  const showFeedback = (label: string) => {
    setFeedback(label);
    if (feedbackTimerRef.current !== undefined) {
      clearTimeout(feedbackTimerRef.current);
    }
    feedbackTimerRef.current = setTimeout(() => {
      feedbackTimerRef.current = undefined;
      setFeedback(undefined);
    }, 3500);
  };

  const handleRefresh = () => {
    void invalidateSessionWorkspace(sessionId);
  };

  const viewedByPath = useMemo(() => {
    const map = new Map<string, string>();
    for (const record of viewedFilesQuery.data?.files ?? []) {
      map.set(record.path, record.contentHash);
    }
    return map;
  }, [viewedFilesQuery.data?.files]);

  const statusFiles = useMemo(() => gitStatus.data?.files ?? [], [gitStatus.data?.files]);

  const visibleFiles = useMemo<readonly GitFileChange[]>(() => {
    if (scope === GitDiffScope.STAGED) {
      return statusFiles.filter((file) => file.staged);
    }
    if (scope === GitDiffScope.UNSTAGED) {
      return statusFiles.filter((file) => file.unstaged);
    }
    if (scope === GitDiffScope.BRANCH_BASE && scopedDiff.data !== undefined) {
      const byPath = new Map(statusFiles.map((file) => [file.path, file]));
      const diffPaths = extractDiffPathsFromSectionHeaders(scopedDiff.data.unifiedDiff);
      for (const path of diffPaths) {
        if (!byPath.has(path)) {
          byPath.set(path, {
            $typeName: "soramux.v1.GitFileChange",
            path,
            oldPath: "",
            status: "M",
            insertions: 0,
            deletions: 0,
            staged: false,
            unstaged: false,
          });
        }
      }
      return [...byPath.values()].sort((a, b) => a.path.localeCompare(b.path));
    }
    return statusFiles;
  }, [scope, scopedDiff.data, statusFiles]);

  const fileDiffAndHashes = useMemo(() => {
    const rawDiff = scopedDiff.data?.unifiedDiff ?? "";
    const map = new Map<string, { readonly diff: string | undefined; readonly hash: string }>();
    for (const file of visibleFiles) {
      const diff = extractFileDiff(rawDiff, file.path, file.oldPath);
      map.set(file.path, {
        diff,
        hash: computeDiffContentHash(diff ?? "", file),
      });
    }
    return map;
  }, [scopedDiff.data?.unifiedDiff, visibleFiles]);

  const viewedCount = useMemo(() => {
    let count = 0;
    for (const file of visibleFiles) {
      const currentHash = fileDiffAndHashes.get(file.path)?.hash;
      const savedHash = viewedByPath.get(file.path);
      if (currentHash !== undefined && savedHash === currentHash) {
        count += 1;
      }
    }
    return count;
  }, [fileDiffAndHashes, viewedByPath, visibleFiles]);

  const gitBusy =
    stageMutation.isPending ||
    unstageMutation.isPending ||
    discardMutation.isPending ||
    commitMutation.isPending ||
    pushMutation.isPending ||
    createPrMutation.isPending;

  const handleToggleViewed = (file: GitFileChange, currentlyViewed: boolean) => {
    const hash = fileDiffAndHashes.get(file.path)?.hash ?? computeDiffContentHash("", file);
    setFileViewed.mutate(
      {
        sessionId,
        path: file.path,
        contentHash: hash,
        viewed: !currentlyViewed,
      },
      {
        onError: (err) => showFeedback(describeConnectError(err)),
      },
    );
  };

  const handleCommit = () => {
    const trimmed = commitMessage.trim();
    if (trimmed.length === 0 && !amendCommit) {
      return;
    }
    commitMutation.mutate(
      {
        sessionId,
        message: trimmed,
        stageAllIfNothingStaged: stageAllIfEmpty,
        amend: amendCommit,
        signoff: false,
        generateMessage: trimmed.length === 0,
      },
      {
        onSuccess: (res) => {
          setCommitMessage("");
          setAmendCommit(false);
          showFeedback(
            m.spec01_commit_success({
              sha: res.commitSha.slice(0, 7) || res.branch,
            }),
          );
        },
        onError: (err) => showFeedback(describeConnectError(err)),
      },
    );
  };

  const handlePush = () => {
    pushMutation.mutate(
      {
        sessionId,
        remote: "origin",
        setUpstream: true,
        forceWithLease: amendCommit,
      },
      {
        onSuccess: (res) => {
          showFeedback(
            m.spec01_push_success({
              upstream: res.upstreamRef || `${res.remote}/${res.branch}`,
            }),
          );
        },
        onError: (err) => showFeedback(describeConnectError(err)),
      },
    );
  };

  const handleOpenPrDialog = () => {
    const defaultTitle =
      commitMessage.trim().length > 0
        ? commitMessage.trim()
        : (gitStatus.data?.branch ?? "").replace(/[-_/]+/g, " ");
    setPrTitle(defaultTitle);
    setPrBaseBranch((gitStatus.data?.baseBranch ?? "").replace(/^origin\//, ""));
    setPrDialogOpen(true);
  };

  const handleSubmitCreatePr = () => {
    const title = prTitle.trim();
    if (title.length === 0) {
      return;
    }
    createPrMutation.mutate(
      {
        sessionId,
        title,
        body: prBody.trim(),
        baseBranch: prBaseBranch.trim(),
        draft: prDraft,
        pushFirst: prPushFirst,
      },
      {
        onSuccess: (res) => {
          setPrDialogOpen(false);
          setPrBody("");
          showFeedback(res.url || `#${res.prNumber}`);
        },
        onError: (err) => showFeedback(describeConnectError(err)),
      },
    );
  };

  const handleAskAgentFallback = () => {
    const prompt =
      statusFiles.length > 0
        ? buildCommitPrompt(commitMessage)
        : buildCreatePrPrompt(gitStatus.data?.branch);
    const dispatchedLocally = promptDispatch(sessionId, prompt);
    if (dispatchedLocally || postInspectorPrompt(sessionId, prompt)) {
      showFeedback(m.inspector_prompt_commit_sent());
      return;
    }
    sendPromptMutation.mutate(
      {
        sessionId,
        text: prompt,
        resourcePaths: [],
        contentJson: "",
        attachmentIds: [],
      },
      {
        onSuccess: () => showFeedback(m.inspector_prompt_commit_sent()),
        onError: (err) => showFeedback(describeConnectError(err)),
      },
    );
  };

  const handleSubmitReviewBatch = () => {
    const batch = formatDiffReviewBatch(reviewComments);
    if (batch.text.length === 0) {
      return;
    }
    const count = reviewComments.length;
    sendPromptMutation.mutate(
      {
        sessionId,
        text: batch.text,
        resourcePaths: batch.resourcePaths,
        contentJson: "",
        attachmentIds: [],
      },
      {
        onSuccess: () => {
          setReviewComments([]);
          showFeedback(m.spec01_review_sent({ count }));
        },
        onError: (err) => {
          if (promptDispatch(sessionId, batch.text) || postInspectorPrompt(sessionId, batch.text)) {
            setReviewComments([]);
            showFeedback(m.spec01_review_sent({ count }));
            return;
          }
          showFeedback(describeConnectError(err));
        },
      },
    );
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

  const showAheadBehind = status.ahead > 0 || status.behind > 0;
  const pr = prStatus.data;
  const branchLabel = status.branch.length > 0 ? status.branch : m.inspector_detached_head();
  const branchMeta = [
    status.baseBranch.length > 0 ? m.inspector_from_branch({ branch: status.baseBranch }) : "",
    showAheadBehind ? `↑${status.ahead} ↓${status.behind}` : "",
  ]
    .filter((part) => part.length > 0)
    .join(" · ");
  const hasAnyStaged = statusFiles.some((file) => file.staged);
  const hasAnyUnstaged = statusFiles.some((file) => file.unstaged);
  const canCommit =
    !gitBusy &&
    (amendCommit ||
      (commitMessage.trim().length > 0 &&
        (hasAnyStaged || (stageAllIfEmpty && statusFiles.length > 0))));

  const scopeOptions: readonly { readonly scope: GitDiffScope; readonly label: string }[] = [
    { scope: GitDiffScope.ALL_UNCOMMITTED, label: m.spec01_scope_all_uncommitted() },
    { scope: GitDiffScope.UNSTAGED, label: m.spec01_scope_unstaged() },
    { scope: GitDiffScope.STAGED, label: m.spec01_scope_staged() },
    { scope: GitDiffScope.BRANCH_BASE, label: m.spec01_scope_branch_base() },
  ];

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

      <div className="flex shrink-0 flex-wrap items-center gap-1.5 px-3.5 pt-1.5 pb-1">
        <div className="inline-flex items-center bg-s2 p-0.5">
          {scopeOptions.map((item) => (
            <button
              key={item.scope}
              type="button"
              onClick={() => setScope(item.scope)}
              className={cn(
                "h-5 px-1.5 text-[11px] transition-colors",
                scope === item.scope
                  ? "bg-s4 font-medium text-foreground"
                  : "text-tx3 hover:text-foreground",
              )}
            >
              {item.label}
            </button>
          ))}
        </div>

        <div className="ml-auto inline-flex items-center bg-s2 p-0.5">
          <button
            type="button"
            onClick={() => setViewMode("unified")}
            className={cn(
              "h-5 px-1.5 text-[11px]",
              viewMode === "unified"
                ? "bg-s4 font-medium text-foreground"
                : "text-tx3 hover:text-foreground",
            )}
          >
            {m.spec01_view_unified()}
          </button>
          <button
            type="button"
            onClick={() => setViewMode("split")}
            className={cn(
              "h-5 px-1.5 text-[11px]",
              viewMode === "split"
                ? "bg-s4 font-medium text-foreground"
                : "text-tx3 hover:text-foreground",
            )}
          >
            {m.spec01_view_split()}
          </button>
        </div>
      </div>

      <div className="flex shrink-0 items-center gap-2 px-3.5 pt-1 pb-1.5">
        <span className="min-w-0 flex-1 truncate text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
          {visibleFiles.length === 0
            ? m.inspector_working_tree_clean()
            : visibleFiles.length === 1
              ? m.inspector_uncommitted_files_one({ count: visibleFiles.length })
              : m.inspector_uncommitted_files_other({ count: visibleFiles.length })}
        </span>
        {visibleFiles.length > 0 ? (
          <span className="text-[11px] text-tx3 tabular-nums">
            {m.spec01_viewed_progress({ viewed: viewedCount, total: visibleFiles.length })}
          </span>
        ) : null}
        {hasAnyUnstaged ? (
          <button
            type="button"
            disabled={gitBusy}
            onClick={() =>
              stageMutation.mutate(
                { sessionId, paths: [], stageAll: true, unifiedPatch: "" },
                { onError: (err) => showFeedback(describeConnectError(err)) },
              )
            }
            className="text-[11px] text-tx2 hover:text-foreground disabled:opacity-50"
          >
            {m.spec01_stage_all()}
          </button>
        ) : null}
        {hasAnyStaged ? (
          <button
            type="button"
            disabled={gitBusy}
            onClick={() =>
              unstageMutation.mutate(
                { sessionId, paths: [], unstageAll: true, unifiedPatch: "" },
                { onError: (err) => showFeedback(describeConnectError(err)) },
              )
            }
            className="text-[11px] text-tx2 hover:text-foreground disabled:opacity-50"
          >
            {m.spec01_unstage_all()}
          </button>
        ) : null}
        {status.totalInsertions > 0 ? (
          <span className="font-mono text-xs text-ok tabular-nums">+{status.totalInsertions}</span>
        ) : null}
        {status.totalDeletions > 0 ? (
          <span className="font-mono text-xs text-err tabular-nums">−{status.totalDeletions}</span>
        ) : null}
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-2">
        {visibleFiles.length === 0 ? (
          <div className="flex h-full items-center justify-center px-2 py-8">
            <EmptyState
              icon={<FolderGit2 className="size-5" />}
              title={m.inspector_no_changes()}
              description={m.inspector_no_uncommitted_changes()}
            />
          </div>
        ) : (
          <div className="flex flex-col gap-px">
            {visibleFiles.map((file) => {
              const parts = splitPathParts(file.path);
              const isExpanded = expandedFile === file.path;
              const entry = fileDiffAndHashes.get(file.path);
              const savedHash = viewedByPath.get(file.path);
              const isViewed = savedHash !== undefined && savedHash === entry?.hash;
              const isModifiedSinceViewed = savedHash !== undefined && savedHash !== entry?.hash;
              const isConfirmingDiscard = confirmDiscardPath === file.path;

              const handleHunkStage =
                file.unstaged && scope !== GitDiffScope.STAGED && scope !== GitDiffScope.BRANCH_BASE
                  ? (hunk: ParsedDiffHunk) => {
                      const patch = serializeHunkPatch(file, hunk);
                      stageMutation.mutate(
                        { sessionId, paths: [], stageAll: false, unifiedPatch: patch },
                        { onError: (err) => showFeedback(describeConnectError(err)) },
                      );
                    }
                  : undefined;

              const handleHunkUnstage =
                file.staged && scope !== GitDiffScope.UNSTAGED && scope !== GitDiffScope.BRANCH_BASE
                  ? (hunk: ParsedDiffHunk) => {
                      const patch = serializeHunkPatch(file, hunk);
                      unstageMutation.mutate(
                        { sessionId, paths: [], unstageAll: false, unifiedPatch: patch },
                        { onError: (err) => showFeedback(describeConnectError(err)) },
                      );
                    }
                  : undefined;

              const handleHunkDiscard =
                file.unstaged && scope !== GitDiffScope.STAGED && scope !== GitDiffScope.BRANCH_BASE
                  ? (hunk: ParsedDiffHunk) => {
                      const patch = serializeHunkPatch(file, hunk);
                      discardMutation.mutate(
                        {
                          sessionId,
                          paths: [],
                          unifiedPatch: patch,
                          confirmDestructive: true,
                        },
                        { onError: (err) => showFeedback(describeConnectError(err)) },
                      );
                    }
                  : undefined;

              return (
                <div key={file.path} className="flex flex-col">
                  <div
                    className={cn(
                      "flex h-7 w-full items-center gap-1.5 px-2 text-[12.5px] text-tx2 transition-colors hover:bg-s2 hover:text-foreground",
                      isExpanded && "bg-s3 text-foreground",
                    )}
                  >
                    <button
                      type="button"
                      aria-expanded={isExpanded}
                      onClick={() => setExpandedFile(isExpanded ? undefined : file.path)}
                      title={file.oldPath.length > 0 ? `${file.oldPath} → ${file.path}` : file.path}
                      className="flex min-w-0 flex-1 items-center gap-1.5 text-left focus-visible:outline-none"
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
                    </button>

                    {isModifiedSinceViewed ? (
                      <span className="shrink-0 bg-warn/20 px-1 text-[10px] text-warning">
                        {m.spec01_viewed_modified()}
                      </span>
                    ) : null}

                    {file.staged && !file.unstaged ? (
                      <span className="inline-flex h-4 shrink-0 items-center bg-ac px-1 text-[10px] leading-none font-medium text-ac-ink">
                        {m.inspector_staged()}
                      </span>
                    ) : null}

                    {file.unstaged ? (
                      <button
                        type="button"
                        disabled={gitBusy}
                        onClick={() =>
                          stageMutation.mutate(
                            { sessionId, paths: [file.path], stageAll: false, unifiedPatch: "" },
                            { onError: (err) => showFeedback(describeConnectError(err)) },
                          )
                        }
                        className="shrink-0 bg-s2 px-1.5 py-0.5 text-[10px] text-tx2 hover:bg-ac hover:text-ac-ink disabled:opacity-50"
                      >
                        {m.spec01_stage()}
                      </button>
                    ) : null}

                    {file.staged ? (
                      <button
                        type="button"
                        disabled={gitBusy}
                        onClick={() =>
                          unstageMutation.mutate(
                            { sessionId, paths: [file.path], unstageAll: false, unifiedPatch: "" },
                            { onError: (err) => showFeedback(describeConnectError(err)) },
                          )
                        }
                        className="shrink-0 bg-s2 px-1.5 py-0.5 text-[10px] text-tx2 hover:text-foreground disabled:opacity-50"
                      >
                        {m.spec01_unstage()}
                      </button>
                    ) : null}

                    {file.unstaged ? (
                      isConfirmingDiscard ? (
                        <button
                          type="button"
                          disabled={gitBusy}
                          onClick={() => {
                            setConfirmDiscardPath(undefined);
                            discardMutation.mutate(
                              {
                                sessionId,
                                paths: [file.path],
                                unifiedPatch: "",
                                confirmDestructive: true,
                              },
                              { onError: (err) => showFeedback(describeConnectError(err)) },
                            );
                          }}
                          onBlur={() => setConfirmDiscardPath(undefined)}
                          className="shrink-0 bg-err/20 px-1.5 py-0.5 text-[10px] font-medium text-err hover:bg-err/30 disabled:opacity-50"
                        >
                          {m.spec01_discard_confirm()}
                        </button>
                      ) : (
                        <button
                          type="button"
                          disabled={gitBusy}
                          onClick={() => setConfirmDiscardPath(file.path)}
                          className="shrink-0 bg-s2 px-1.5 py-0.5 text-[10px] text-tx3 hover:text-err disabled:opacity-50"
                        >
                          {m.spec01_discard()}
                        </button>
                      )
                    ) : null}

                    <label
                      title={m.spec01_viewed()}
                      className="inline-flex shrink-0 cursor-pointer items-center gap-1 text-[10px] text-tx3 select-none hover:text-foreground"
                    >
                      <input
                        type="checkbox"
                        checked={isViewed}
                        onChange={() => handleToggleViewed(file, isViewed)}
                        className="size-3 accent-current"
                      />
                      <span>{m.spec01_viewed()}</span>
                    </label>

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
                  </div>

                  {isExpanded ? (
                    <div className="mx-1 mt-0.5 mb-2 overflow-hidden bg-s1">
                      {scopedDiff.isPending ? (
                        <p className="px-3 py-2 text-xs text-tx3">{m.inspector_loading_diff()}</p>
                      ) : scopedDiff.isError ? (
                        <p className="px-3 py-2 text-xs text-destructive">
                          {describeConnectError(scopedDiff.error)}
                        </p>
                      ) : entry?.diff === undefined ? (
                        <p className="px-3 py-2 text-xs text-tx3">
                          {m.inspector_no_textual_diff()}
                        </p>
                      ) : (
                        <InteractiveDiffView
                          filePath={file.path}
                          diffText={entry.diff}
                          mode={viewMode}
                          comments={reviewComments}
                          onAddComment={(comment) =>
                            setReviewComments((prev) => [...prev, comment])
                          }
                          onRemoveComment={(commentId) =>
                            setReviewComments((prev) =>
                              prev.filter((item) => item.id !== commentId),
                            )
                          }
                          onStageHunk={handleHunkStage}
                          onUnstageHunk={handleHunkUnstage}
                          onDiscardHunk={handleHunkDiscard}
                          busy={gitBusy}
                        />
                      )}
                    </div>
                  ) : null}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {reviewComments.length > 0 ? (
        <div className="flex shrink-0 items-center justify-between gap-2 border-t border-background bg-s2 px-3.5 py-2">
          <Button
            type="button"
            variant="primary"
            size="sm"
            className="h-6 flex-1 text-xs"
            disabled={sendPromptMutation.isPending}
            onClick={handleSubmitReviewBatch}
          >
            <ChatSquare className="size-3.5" />
            {m.spec01_review_submit({ count: reviewComments.length })}
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-6 text-xs text-tx3"
            onClick={() => setReviewComments([])}
          >
            {m.ui_close()}
          </Button>
        </div>
      ) : null}

      <div className="flex shrink-0 flex-col gap-2 border-t border-background bg-side px-3.5 pt-3 pb-3.5">
        <div className="flex items-center justify-between">
          <label htmlFor="inspector-commit-msg" className="text-xs font-medium text-tx2">
            {m.inspector_commit_label()}
          </label>
          <button
            type="button"
            onClick={handleAskAgentFallback}
            className="inline-flex items-center gap-1 text-[11px] text-tx3 hover:text-foreground"
          >
            <BotIcon className="size-3" />
            {m.spec01_ask_agent_commit()}
          </button>
        </div>
        <Input
          id="inspector-commit-msg"
          value={commitMessage}
          onChange={(event) => setCommitMessage(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.nativeEvent.isComposing && canCommit) {
              event.preventDefault();
              handleCommit();
            }
          }}
          placeholder={m.inspector_commit_placeholder()}
          className="h-7 bg-s2 text-[13px]"
        />
        <div className="flex flex-wrap items-center gap-3 text-[11px] text-tx3">
          <label className="inline-flex cursor-pointer items-center gap-1.5 select-none">
            <input
              type="checkbox"
              checked={stageAllIfEmpty}
              onChange={(event) => setStageAllIfEmpty(event.target.checked)}
              className="size-3 accent-current"
            />
            <span>{m.spec01_stage_if_empty()}</span>
          </label>
          <label className="inline-flex cursor-pointer items-center gap-1.5 select-none">
            <input
              type="checkbox"
              checked={amendCommit}
              onChange={(event) => setAmendCommit(event.target.checked)}
              className="size-3 accent-current"
            />
            <span>{m.spec01_amend()}</span>
          </label>
        </div>
        <div className="flex gap-1.5">
          <Button
            type="button"
            size="sm"
            className="h-6 flex-1"
            disabled={!canCommit}
            onClick={handleCommit}
          >
            <Check className="size-3.5" />
            {m.inspector_commit()}
          </Button>
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="h-6"
            disabled={gitBusy}
            onClick={handlePush}
          >
            <ArrowUpIcon className="size-3.5" />
            {m.spec01_push()}
          </Button>
          <Button
            type="button"
            variant="primary"
            size="sm"
            className="h-6 flex-1"
            disabled={gitBusy}
            onClick={handleOpenPrDialog}
          >
            <GitPullRequest className="size-3.5" />
            {m.inspector_create_pr()}
          </Button>
        </div>
        {feedback !== undefined ? (
          <p role="status" className="truncate text-center text-[11px] text-tx2" title={feedback}>
            {feedback}
          </p>
        ) : null}
      </div>

      <Dialog open={prDialogOpen} onOpenChange={setPrDialogOpen}>
        <DialogContent className="sm:max-w-md">
          <DialogHeader>
            <DialogTitle>{m.spec01_pr_dialog_title()}</DialogTitle>
          </DialogHeader>
          <div className="flex flex-col gap-3 px-6 pb-4">
            <Input
              value={prTitle}
              onChange={(event) => setPrTitle(event.target.value)}
              placeholder={m.spec01_pr_title_placeholder()}
              className="bg-s2 text-xs"
            />
            <Textarea
              value={prBody}
              onChange={(event) => setPrBody(event.target.value)}
              placeholder={m.spec01_pr_body_placeholder()}
              rows={4}
              className="bg-s2 text-xs"
            />
            <Input
              value={prBaseBranch}
              onChange={(event) => setPrBaseBranch(event.target.value)}
              placeholder={m.spec01_pr_base_placeholder()}
              className="bg-s2 font-mono text-xs"
            />
            <div className="flex items-center gap-4 text-xs text-tx2">
              <label className="inline-flex cursor-pointer items-center gap-1.5 select-none">
                <input
                  type="checkbox"
                  checked={prPushFirst}
                  onChange={(event) => setPrPushFirst(event.target.checked)}
                  className="size-3.5 accent-current"
                />
                <span>{m.spec01_pr_push_first()}</span>
              </label>
              <label className="inline-flex cursor-pointer items-center gap-1.5 select-none">
                <input
                  type="checkbox"
                  checked={prDraft}
                  onChange={(event) => setPrDraft(event.target.checked)}
                  className="size-3.5 accent-current"
                />
                <span>{m.spec01_pr_draft()}</span>
              </label>
            </div>
          </div>
          <DialogFooter showCloseButton>
            <Button
              type="button"
              variant="primary"
              disabled={prTitle.trim().length === 0 || createPrMutation.isPending}
              onClick={handleSubmitCreatePr}
            >
              {m.spec01_pr_submit()}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
