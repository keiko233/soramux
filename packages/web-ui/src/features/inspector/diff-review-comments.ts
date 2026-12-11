// SPDX-License-Identifier: AGPL-3.0-or-later

export type DiffCommentSide = "LEFT" | "RIGHT";

export interface DraftDiffReviewComment {
  readonly id: string;
  readonly path: string;
  readonly startLine: number;
  readonly endLine: number;
  readonly side: DiffCommentSide;
  readonly body: string;
  readonly suggestion?: string;
  readonly snippet?: string;
}

export interface FormattedDiffReviewBatch {
  readonly text: string;
  readonly resourcePaths: string[];
}

export function createDraftDiffReviewComment(input: {
  readonly id?: string;
  readonly path: string;
  readonly startLine: number;
  readonly endLine: number;
  readonly side: DiffCommentSide;
  readonly body: string;
  readonly suggestion?: string;
  readonly snippet?: string;
}): DraftDiffReviewComment {
  const normalizedPath = input.path.trim().replace(/\\/g, "/");
  const first = Math.max(1, Math.trunc(input.startLine));
  const second = Math.max(1, Math.trunc(input.endLine));
  const startLine = Math.min(first, second);
  const endLine = Math.max(first, second);
  const trimmedSuggestion = input.suggestion?.trimEnd() ?? "";
  const trimmedSnippet = input.snippet?.trimEnd() ?? "";

  return {
    id:
      input.id ??
      `${normalizedPath}:${input.side}:${startLine}-${endLine}:${Math.random().toString(36).slice(2, 9)}`,
    path: normalizedPath,
    startLine,
    endLine,
    side: input.side,
    body: input.body.trim(),
    ...(trimmedSuggestion.length > 0 ? { suggestion: trimmedSuggestion } : {}),
    ...(trimmedSnippet.length > 0 ? { snippet: trimmedSnippet } : {}),
  };
}

export function formatLineRangeLabel(
  comment: Pick<DraftDiffReviewComment, "startLine" | "endLine" | "side">,
): string {
  const range =
    comment.startLine === comment.endLine
      ? `L${comment.startLine}`
      : `L${comment.startLine}-L${comment.endLine}`;
  return comment.side === "LEFT" ? `${range} (old)` : range;
}

/**
 * Formats accumulated inline diff review comments into a deterministic,
 * token-efficient Markdown review payload for `SessionService.SendPrompt`
 * along with deduplicated `resourcePaths` (ADR 0016 §5.2).
 */
export function formatDiffReviewBatch(
  comments: readonly DraftDiffReviewComment[],
): FormattedDiffReviewBatch {
  const valid = comments.filter(
    (comment) => comment.path.trim().length > 0 && comment.body.trim().length > 0,
  );
  if (valid.length === 0) {
    return { text: "", resourcePaths: [] };
  }

  const ordered = [...valid].sort((a, b) => {
    const byPath = a.path.localeCompare(b.path);
    if (byPath !== 0) {
      return byPath;
    }
    if (a.startLine !== b.startLine) {
      return a.startLine - b.startLine;
    }
    return a.endLine - b.endLine;
  });

  const resourcePaths: string[] = [];
  const seenPaths = new Set<string>();
  for (const comment of ordered) {
    if (!seenPaths.has(comment.path)) {
      seenPaths.add(comment.path);
      resourcePaths.push(comment.path);
    }
  }

  const sections: string[] = [
    `Please address the following ${ordered.length === 1 ? "inline diff review comment" : `${ordered.length} inline diff review comments`}:`,
  ];

  ordered.forEach((comment, idx) => {
    const location =
      comment.startLine === comment.endLine
        ? `${comment.path}:${comment.startLine}`
        : `${comment.path}:${comment.startLine}-${comment.endLine}`;
    const sideAttr = comment.side === "LEFT" ? "OLD" : "NEW";
    const linesAttr =
      comment.startLine === comment.endLine
        ? `${comment.startLine}`
        : `${comment.startLine}-${comment.endLine}`;

    const block: string[] = [
      `### ${idx + 1}. \`${location}\` (${sideAttr})`,
      `<diff_review_comment file="${comment.path}" side="${sideAttr}" lines="${linesAttr}">`,
    ];
    if (comment.snippet !== undefined && comment.snippet.length > 0) {
      block.push("```diff", comment.snippet, "```");
    }
    block.push(comment.body);
    if (comment.suggestion !== undefined && comment.suggestion.length > 0) {
      block.push("```suggestion", comment.suggestion, "```");
    }
    block.push("</diff_review_comment>");
    sections.push(block.join("\n"));
  });

  return {
    text: sections.join("\n\n"),
    resourcePaths,
  };
}
