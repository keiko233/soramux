// SPDX-License-Identifier: AGPL-3.0-or-later

import type { SessionCheckpoint } from "@soramux/proto-ts";
import ChatRound from "~icons/solar/chat-round-linear";
import GitBranch from "~icons/solar/git-branch-linear";
import MenuDots from "~icons/solar/menu-dots-linear";
import RotateCcw from "~icons/solar/rotate-anticlockwise-linear";
import { Button } from "../../components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "../../components/ui/dropdown-menu";
import { m } from "../../paraglide/messages.js";

export interface TurnCheckpointSummary {
  readonly turnNumber: number;
  readonly rewindCheckpointId: string;
  readonly forkCheckpointId: string;
  readonly hasGitTree: boolean;
  readonly filesChanged: number;
  readonly insertions: number;
  readonly deletions: number;
  readonly promptExcerpt: string;
}

/**
 * Pairs `pre_turn` and `post_turn` checkpoints by 1-indexed `turnNumber` while
 * excluding safety `pre_rewind` backups from per-turn transcript badges.
 *
 * - `rewindCheckpointId` prefers `pre_turn` ("Rewind / Edit from here" undoes
 *   this turn and later turns), falling back to `post_turn` when `pre_turn` is absent.
 * - `forkCheckpointId` prefers `post_turn` (forking after this turn's completed
 *   edits), falling back to `pre_turn` while the turn is still running.
 */
export function summarizeTurnCheckpoints(
  checkpoints: readonly SessionCheckpoint[],
): TurnCheckpointSummary[] {
  const byTurn = new Map<
    number,
    { pre?: SessionCheckpoint | undefined; post?: SessionCheckpoint | undefined }
  >();

  for (const ckpt of checkpoints) {
    if (ckpt.phase !== "pre_turn" && ckpt.phase !== "post_turn") {
      continue;
    }
    const current = byTurn.get(ckpt.turnNumber) ?? {};
    if (ckpt.phase === "pre_turn") {
      current.pre = ckpt;
    } else {
      current.post = ckpt;
    }
    byTurn.set(ckpt.turnNumber, current);
  }

  const summaries: TurnCheckpointSummary[] = [];
  const sortedTurns = [...byTurn.keys()].sort((a, b) => a - b);
  for (const turnNumber of sortedTurns) {
    const pair = byTurn.get(turnNumber);
    if (pair === undefined) {
      continue;
    }
    const rewindTarget = pair.pre ?? pair.post;
    const forkTarget = pair.post ?? pair.pre;
    if (rewindTarget === undefined || forkTarget === undefined) {
      continue;
    }
    summaries.push({
      turnNumber,
      rewindCheckpointId: rewindTarget.checkpointId,
      forkCheckpointId: forkTarget.checkpointId,
      hasGitTree: rewindTarget.treeOid.trim().length > 0,
      filesChanged: pair.post?.filesChanged ?? 0,
      insertions: pair.post?.insertions ?? 0,
      deletions: pair.post?.deletions ?? 0,
      promptExcerpt: pair.pre?.promptExcerpt || pair.post?.promptExcerpt || "",
    });
  }
  return summaries;
}

/**
 * Maps folded user-message row IDs (in chronological order) to their 1-indexed
 * turn checkpoint summaries.
 */
export function mapUserItemsToCheckpoints(
  userItemIds: readonly string[],
  summaries: readonly TurnCheckpointSummary[],
): ReadonlyMap<string, TurnCheckpointSummary> {
  const byTurn = new Map<number, TurnCheckpointSummary>();
  for (const summary of summaries) {
    byTurn.set(summary.turnNumber, summary);
  }
  const out = new Map<string, TurnCheckpointSummary>();
  userItemIds.forEach((itemId, index) => {
    const match = byTurn.get(index + 1);
    if (match !== undefined) {
      out.set(itemId, match);
    }
  });
  return out;
}

export interface CheckpointStripProps {
  readonly summary: TurnCheckpointSummary;
  readonly disabled?: boolean;
  readonly onRewind: (checkpointId: string, restoreFiles: boolean) => void;
  readonly onFork: (checkpointId: string, isSideChat: boolean) => void;
}

export function CheckpointStrip({
  summary,
  disabled = false,
  onRewind,
  onFork,
}: CheckpointStripProps) {
  return (
    <div className="flex items-center gap-1.5 text-[11px] leading-4 text-tx3">
      <span className="font-mono">{m.spec02_checkpoint_turn({ turn: summary.turnNumber })}</span>
      {summary.filesChanged > 0 ? (
        <span className="bg-s2 px-1.5 py-0.5 font-mono text-[10.5px] tabular-nums text-tx2">
          {m.spec02_checkpoint_stats({
            files: summary.filesChanged,
            ins: summary.insertions,
            del: summary.deletions,
          })}
        </span>
      ) : null}
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            disabled={disabled}
            aria-label={m.spec02_checkpoint_actions()}
            title={m.spec02_checkpoint_actions()}
            className="size-6 text-tx3 hover:text-foreground"
          >
            <MenuDots className="size-3.5" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-56">
          <DropdownMenuItem
            disabled={disabled}
            onSelect={() => onRewind(summary.rewindCheckpointId, false)}
          >
            <RotateCcw className="size-3.5 text-tx2" />
            <span>{m.spec02_rewind_conversation_only()}</span>
          </DropdownMenuItem>
          <DropdownMenuItem
            disabled={disabled || !summary.hasGitTree}
            onSelect={() => onRewind(summary.rewindCheckpointId, true)}
          >
            <RotateCcw className="size-3.5 text-warn" />
            <span>{m.spec02_rewind_conversation_and_files()}</span>
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem
            disabled={disabled}
            onSelect={() => onFork(summary.forkCheckpointId, false)}
          >
            <GitBranch className="size-3.5 text-tx2" />
            <span>{m.spec02_fork_from_here()}</span>
          </DropdownMenuItem>
          <DropdownMenuItem
            disabled={disabled}
            onSelect={() => onFork(summary.forkCheckpointId, true)}
          >
            <ChatRound className="size-3.5 text-tx2" />
            <span>{m.spec02_side_chat_from_here()}</span>
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );
}
