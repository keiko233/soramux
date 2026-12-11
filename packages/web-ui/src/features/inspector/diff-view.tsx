// SPDX-License-Identifier: AGPL-3.0-or-later

import { useMemo, useState } from "react";
import ChatSquare from "~icons/solar/chat-square-linear";
import CloseIcon from "~icons/solar/close-linear";
import TrashIcon from "~icons/solar/trash-bin-trash-linear";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { Input } from "../../components/ui/input";
import { Textarea } from "../../components/ui/textarea";
import { m } from "../../paraglide/messages.js";
import {
  createDraftDiffReviewComment,
  formatLineRangeLabel,
  type DiffCommentSide,
  type DraftDiffReviewComment,
} from "./diff-review-comments";
import {
  pairDiffRowsForSplitView,
  parseDiffHunks,
  parseDiffRows,
  type DiffRow,
  type ParsedDiffHunk,
} from "./git-diff-parser";

export type DiffViewMode = "unified" | "split";

const ROW_STYLES: Record<DiffRow["kind"], string> = {
  hunk: "bg-s2 text-tx3",
  added: "bg-diff-added-bg text-diff-added",
  removed: "bg-diff-removed-bg text-diff-removed",
  meta: "text-tx3",
  context: "text-tx2",
};

export function DiffCode({
  rows,
  className,
}: {
  readonly rows: readonly DiffRow[];
  readonly className?: string;
}) {
  return (
    <div className={cn("overflow-x-auto bg-s1 font-mono text-xs leading-5", className)}>
      <div className="min-w-max">
        {rows.map((row, index) => (
          <div
            key={`${row.kind}-${index}`}
            className={cn("flex min-h-5 whitespace-pre", ROW_STYLES[row.kind])}
          >
            <span className="w-10 shrink-0 pr-3 text-right text-tx3 tabular-nums select-none">
              {row.number ?? ""}
            </span>
            <code className="pr-4 font-mono">{row.text.length > 0 ? row.text : " "}</code>
          </div>
        ))}
      </div>
    </div>
  );
}

interface ActiveAnnotationDraft {
  readonly side: DiffCommentSide;
  readonly startLine: number;
  readonly endLine: number;
  readonly snippet: string;
}

function InlineCommentComposer({
  filePath,
  draft,
  onSave,
  onCancel,
}: {
  readonly filePath: string;
  readonly draft: ActiveAnnotationDraft;
  readonly onSave: (comment: DraftDiffReviewComment) => void;
  readonly onCancel: () => void;
}) {
  const [endLineText, setEndLineText] = useState(String(draft.endLine));
  const [body, setBody] = useState("");
  const [suggestion, setSuggestion] = useState("");

  const handleSubmit = () => {
    const trimmed = body.trim();
    if (trimmed.length === 0) {
      return;
    }
    const parsedEnd = Number.parseInt(endLineText, 10);
    const resolvedEnd = Number.isFinite(parsedEnd) && parsedEnd > 0 ? parsedEnd : draft.endLine;
    onSave(
      createDraftDiffReviewComment({
        path: filePath,
        startLine: draft.startLine,
        endLine: resolvedEnd,
        side: draft.side,
        body: trimmed,
        suggestion,
        snippet: draft.snippet,
      }),
    );
  };

  return (
    <div className="mx-2 my-1.5 flex flex-col gap-2 border border-background bg-s2 p-2.5 font-sans text-xs">
      <div className="flex items-center gap-2">
        <ChatSquare className="size-3.5 shrink-0 text-tx2" />
        <span className="font-mono text-[11px] text-tx2">
          {filePath}:L{draft.startLine}
        </span>
        <span className="text-[11px] text-tx3">→</span>
        <Input
          value={endLineText}
          onChange={(event) => setEndLineText(event.target.value)}
          aria-label="End line"
          className="h-5 w-14 bg-s1 px-1.5 font-mono text-[11px]"
        />
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          onClick={onCancel}
          className="ml-auto size-5 text-tx3 hover:text-foreground"
        >
          <CloseIcon className="size-3" />
        </Button>
      </div>
      <Textarea
        value={body}
        onChange={(event) => setBody(event.target.value)}
        placeholder={m.spec01_review_comment_placeholder()}
        rows={2}
        className="min-h-14 bg-s1 text-xs"
      />
      <Textarea
        value={suggestion}
        onChange={(event) => setSuggestion(event.target.value)}
        placeholder={m.spec01_review_suggestion_placeholder()}
        rows={2}
        className="min-h-12 bg-s1 font-mono text-[11px]"
      />
      <div className="flex justify-end gap-1.5">
        <Button type="button" variant="ghost" size="sm" className="h-6 text-xs" onClick={onCancel}>
          {m.ui_close()}
        </Button>
        <Button
          type="button"
          variant="primary"
          size="sm"
          className="h-6 text-xs"
          disabled={body.trim().length === 0}
          onClick={handleSubmit}
        >
          {m.spec01_review_save_comment()}
        </Button>
      </div>
    </div>
  );
}

function AttachedCommentsList({
  comments,
  onRemoveComment,
}: {
  readonly comments: readonly DraftDiffReviewComment[];
  readonly onRemoveComment?: ((commentId: string) => void) | undefined;
}) {
  if (comments.length === 0) {
    return null;
  }
  return (
    <div className="mx-2 my-1 flex flex-col gap-1 font-sans">
      {comments.map((comment) => (
        <div
          key={comment.id}
          className="flex items-start gap-2 border border-background bg-s2 px-2.5 py-1.5 text-xs text-tx2"
        >
          <ChatSquare className="mt-0.5 size-3.5 shrink-0 text-ac" />
          <div className="min-w-0 flex-1">
            <div className="font-mono text-[11px] text-tx3">{formatLineRangeLabel(comment)}</div>
            <p className="whitespace-pre-wrap text-foreground">{comment.body}</p>
            {comment.suggestion !== undefined ? (
              <pre className="mt-1 overflow-x-auto bg-s1 px-2 py-1 font-mono text-[11px] text-ok">
                {comment.suggestion}
              </pre>
            ) : null}
          </div>
          {onRemoveComment !== undefined ? (
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              onClick={() => onRemoveComment(comment.id)}
              className="size-5 shrink-0 text-tx3 hover:text-err"
            >
              <TrashIcon className="size-3" />
            </Button>
          ) : null}
        </div>
      ))}
    </div>
  );
}

function HunkActionHeader({
  header,
  hunk,
  onStageHunk,
  onUnstageHunk,
  onDiscardHunk,
  busy,
}: {
  readonly header: string;
  readonly hunk: ParsedDiffHunk | undefined;
  readonly onStageHunk?: ((hunk: ParsedDiffHunk) => void) | undefined;
  readonly onUnstageHunk?: ((hunk: ParsedDiffHunk) => void) | undefined;
  readonly onDiscardHunk?: ((hunk: ParsedDiffHunk) => void) | undefined;
  readonly busy?: boolean | undefined;
}) {
  const [confirmDiscard, setConfirmDiscard] = useState(false);

  return (
    <div className="flex min-h-6 items-center gap-2 bg-s2 px-2 text-xs text-tx3">
      <code className="min-w-0 flex-1 truncate font-mono">{header}</code>
      {hunk !== undefined ? (
        <div className="flex shrink-0 items-center gap-1 font-sans">
          {onStageHunk !== undefined ? (
            <button
              type="button"
              disabled={busy}
              onClick={() => onStageHunk(hunk)}
              className="h-5 bg-s3 px-1.5 text-[11px] text-tx2 hover:bg-ac hover:text-ac-ink disabled:opacity-50"
            >
              {m.spec01_stage()}
            </button>
          ) : null}
          {onUnstageHunk !== undefined ? (
            <button
              type="button"
              disabled={busy}
              onClick={() => onUnstageHunk(hunk)}
              className="h-5 bg-s3 px-1.5 text-[11px] text-tx2 hover:text-foreground disabled:opacity-50"
            >
              {m.spec01_unstage()}
            </button>
          ) : null}
          {onDiscardHunk !== undefined ? (
            confirmDiscard ? (
              <button
                type="button"
                disabled={busy}
                onClick={() => {
                  setConfirmDiscard(false);
                  onDiscardHunk(hunk);
                }}
                onBlur={() => setConfirmDiscard(false)}
                className="h-5 bg-err/20 px-1.5 text-[11px] font-medium text-err hover:bg-err/30 disabled:opacity-50"
              >
                {m.spec01_discard_confirm()}
              </button>
            ) : (
              <button
                type="button"
                disabled={busy}
                onClick={() => setConfirmDiscard(true)}
                className="h-5 bg-s3 px-1.5 text-[11px] text-tx3 hover:text-err disabled:opacity-50"
              >
                {m.spec01_discard()}
              </button>
            )
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

export function InteractiveDiffView({
  filePath,
  diffText,
  mode,
  comments = [],
  onAddComment,
  onRemoveComment,
  onStageHunk,
  onUnstageHunk,
  onDiscardHunk,
  busy = false,
  className,
}: {
  readonly filePath: string;
  readonly diffText: string;
  readonly mode: DiffViewMode;
  readonly comments?: readonly DraftDiffReviewComment[];
  readonly onAddComment?: ((comment: DraftDiffReviewComment) => void) | undefined;
  readonly onRemoveComment?: ((commentId: string) => void) | undefined;
  readonly onStageHunk?: ((hunk: ParsedDiffHunk) => void) | undefined;
  readonly onUnstageHunk?: ((hunk: ParsedDiffHunk) => void) | undefined;
  readonly onDiscardHunk?: ((hunk: ParsedDiffHunk) => void) | undefined;
  readonly busy?: boolean;
  readonly className?: string;
}) {
  const rows = useMemo(() => parseDiffRows(diffText), [diffText]);
  const hunks = useMemo(() => parseDiffHunks(diffText), [diffText]);
  const splitPairs = useMemo(() => pairDiffRowsForSplitView(rows), [rows]);
  const [activeDraft, setActiveDraft] = useState<ActiveAnnotationDraft | undefined>(undefined);

  const fileComments = useMemo(
    () => comments.filter((comment) => comment.path === filePath),
    [comments, filePath],
  );

  const openAnnotation = (
    side: DiffCommentSide,
    lineNumber: number | undefined,
    snippet: string,
    shiftKey: boolean,
  ) => {
    if (onAddComment === undefined || lineNumber === undefined) {
      return;
    }
    if (shiftKey && activeDraft !== undefined && activeDraft.side === side) {
      setActiveDraft({
        side,
        startLine: Math.min(activeDraft.startLine, lineNumber),
        endLine: Math.max(activeDraft.startLine, lineNumber),
        snippet: `${activeDraft.snippet}\n${snippet}`,
      });
      return;
    }
    setActiveDraft({
      side,
      startLine: lineNumber,
      endLine: lineNumber,
      snippet,
    });
  };

  const commentsAtLine = (side: DiffCommentSide, lineNumber: number | undefined) => {
    if (lineNumber === undefined) {
      return [];
    }
    return fileComments.filter(
      (comment) => comment.side === side && comment.endLine === lineNumber,
    );
  };

  if (mode === "split") {
    return (
      <div className={cn("overflow-x-auto bg-s1 font-mono text-xs leading-5", className)}>
        <div className="min-w-[540px]">
          {splitPairs.map((pair, idx) => {
            if (pair.hunkHeader !== undefined) {
              const hunk = pair.hunkIndex === undefined ? undefined : hunks[pair.hunkIndex];
              return (
                <HunkActionHeader
                  key={`split-hunk-${idx}`}
                  header={pair.hunkHeader}
                  hunk={hunk}
                  onStageHunk={onStageHunk}
                  onUnstageHunk={onUnstageHunk}
                  onDiscardHunk={onDiscardHunk}
                  busy={busy}
                />
              );
            }
            if (pair.metaText !== undefined) {
              return (
                <div key={`split-meta-${idx}`} className="px-3 text-tx3">
                  {pair.metaText}
                </div>
              );
            }
            const leftNum = pair.left?.oldNumber ?? pair.left?.number;
            const rightNum = pair.right?.newNumber ?? pair.right?.number;
            const leftAttached =
              pair.left?.kind === "removed" ? commentsAtLine("LEFT", leftNum) : [];
            const rightAttached = commentsAtLine("RIGHT", rightNum);
            const showComposer =
              activeDraft !== undefined &&
              ((activeDraft.side === "LEFT" &&
                pair.left?.kind === "removed" &&
                activeDraft.endLine === leftNum) ||
                (activeDraft.side === "RIGHT" && activeDraft.endLine === rightNum));

            return (
              <div key={`split-row-${idx}`} className="flex flex-col">
                <div className="grid grid-cols-2 divide-x divide-background">
                  <div
                    className={cn(
                      "flex min-h-5 overflow-hidden whitespace-pre",
                      pair.left === undefined ? "bg-s1" : ROW_STYLES[pair.left.kind],
                    )}
                  >
                    <button
                      type="button"
                      disabled={onAddComment === undefined || leftNum === undefined}
                      title={leftNum === undefined ? undefined : m.spec01_review_add_comment()}
                      onClick={(event) =>
                        openAnnotation("LEFT", leftNum, pair.left?.text ?? "", event.shiftKey)
                      }
                      className="w-9 shrink-0 pr-2 text-right text-tx3 tabular-nums select-none hover:text-ac disabled:pointer-events-none"
                    >
                      {leftNum ?? ""}
                    </button>
                    <code className="truncate pr-2 font-mono">{pair.left?.text ?? " "}</code>
                  </div>
                  <div
                    className={cn(
                      "flex min-h-5 overflow-hidden whitespace-pre",
                      pair.right === undefined ? "bg-s1" : ROW_STYLES[pair.right.kind],
                    )}
                  >
                    <button
                      type="button"
                      disabled={onAddComment === undefined || rightNum === undefined}
                      title={rightNum === undefined ? undefined : m.spec01_review_add_comment()}
                      onClick={(event) =>
                        openAnnotation("RIGHT", rightNum, pair.right?.text ?? "", event.shiftKey)
                      }
                      className="w-9 shrink-0 pr-2 text-right text-tx3 tabular-nums select-none hover:text-ac disabled:pointer-events-none"
                    >
                      {rightNum ?? ""}
                    </button>
                    <code className="truncate pr-2 font-mono">{pair.right?.text ?? " "}</code>
                  </div>
                </div>
                <AttachedCommentsList
                  comments={[...leftAttached, ...rightAttached]}
                  onRemoveComment={onRemoveComment}
                />
                {showComposer && activeDraft !== undefined && onAddComment !== undefined ? (
                  <InlineCommentComposer
                    filePath={filePath}
                    draft={activeDraft}
                    onSave={(comment) => {
                      onAddComment(comment);
                      setActiveDraft(undefined);
                    }}
                    onCancel={() => setActiveDraft(undefined)}
                  />
                ) : null}
              </div>
            );
          })}
        </div>
      </div>
    );
  }

  const unifiedRows = useMemo(() => {
    const items: { readonly row: DiffRow; readonly hunk: ParsedDiffHunk | undefined }[] = [];
    let nextHunk = 0;
    for (const row of rows) {
      if (row.kind === "hunk") {
        items.push({ row, hunk: hunks[nextHunk] });
        nextHunk += 1;
      } else {
        items.push({ row, hunk: undefined });
      }
    }
    return items;
  }, [hunks, rows]);

  return (
    <div className={cn("overflow-x-auto bg-s1 font-mono text-xs leading-5", className)}>
      <div className="min-w-max">
        {unifiedRows.map(({ row, hunk: currentHunk }, index) => {
          if (row.kind === "hunk") {
            return (
              <HunkActionHeader
                key={`hunk-${index}`}
                header={row.text}
                hunk={currentHunk}
                onStageHunk={onStageHunk}
                onUnstageHunk={onUnstageHunk}
                onDiscardHunk={onDiscardHunk}
                busy={busy}
              />
            );
          }

          const side: DiffCommentSide = row.kind === "removed" ? "LEFT" : "RIGHT";
          const lineNum =
            side === "LEFT" ? (row.oldNumber ?? row.number) : (row.newNumber ?? row.number);
          const attached = commentsAtLine(side, lineNum);
          const showComposer =
            activeDraft !== undefined &&
            activeDraft.side === side &&
            activeDraft.endLine === lineNum;

          return (
            <div key={`${row.kind}-${index}`} className="flex flex-col">
              <div className={cn("flex min-h-5 whitespace-pre", ROW_STYLES[row.kind])}>
                <button
                  type="button"
                  disabled={onAddComment === undefined || lineNum === undefined}
                  title={lineNum === undefined ? undefined : m.spec01_review_add_comment()}
                  onClick={(event) => openAnnotation(side, lineNum, row.text, event.shiftKey)}
                  className="w-10 shrink-0 pr-3 text-right text-tx3 tabular-nums select-none hover:text-ac disabled:pointer-events-none"
                >
                  {lineNum ?? ""}
                </button>
                <code className="pr-4 font-mono">{row.text.length > 0 ? row.text : " "}</code>
              </div>
              <AttachedCommentsList comments={attached} onRemoveComment={onRemoveComment} />
              {showComposer && activeDraft !== undefined && onAddComment !== undefined ? (
                <InlineCommentComposer
                  filePath={filePath}
                  draft={activeDraft}
                  onSave={(comment) => {
                    onAddComment(comment);
                    setActiveDraft(undefined);
                  }}
                  onCancel={() => setActiveDraft(undefined)}
                />
              ) : null}
            </div>
          );
        })}
      </div>
    </div>
  );
}
