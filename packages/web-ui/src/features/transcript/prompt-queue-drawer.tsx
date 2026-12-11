// SPDX-License-Identifier: AGPL-3.0-or-later

import type { QueuedPromptItem } from "@soramux/proto-ts";
import ArrowDown from "~icons/solar/arrow-down-linear";
import ArrowUp from "~icons/solar/arrow-up-linear";
import Check from "~icons/solar/check-linear";
import CloseIcon from "~icons/solar/close-linear";
import Layers from "~icons/solar/layers-linear";
import Pen from "~icons/solar/pen-linear";
import Trash from "~icons/solar/trash-bin-trash-linear";
import { useState } from "react";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { m } from "../../paraglide/messages.js";

export type ParsedSlashCommand =
  | { readonly kind: "none"; readonly text: string }
  | { readonly kind: "goal-set"; readonly goal: string }
  | { readonly kind: "goal-clear" }
  | { readonly kind: "fork"; readonly initialPrompt: string }
  | { readonly kind: "side"; readonly initialPrompt: string };

/**
 * Parses `/goal`, `/fork`, and `/side` (plus `/btw` alias) composer commands.
 */
export function parseComposerSlashCommand(raw: string): ParsedSlashCommand {
  const trimmed = raw.trim();
  if (!trimmed.startsWith("/")) {
    return { kind: "none", text: trimmed };
  }
  const spaceIndex = trimmed.search(/\s/);
  const head = (spaceIndex === -1 ? trimmed : trimmed.slice(0, spaceIndex)).toLowerCase();
  const rest = spaceIndex === -1 ? "" : trimmed.slice(spaceIndex + 1).trim();

  if (head === "/goal") {
    if (rest.length === 0 || rest.toLowerCase() === "clear" || rest.toLowerCase() === "off") {
      return { kind: "goal-clear" };
    }
    return { kind: "goal-set", goal: rest };
  }
  if (head === "/fork") {
    return { kind: "fork", initialPrompt: rest };
  }
  if (head === "/side" || head === "/btw") {
    return { kind: "side", initialPrompt: rest };
  }
  return { kind: "none", text: trimmed };
}

/**
 * Computes the target 0-indexed queue position when moving `queueId` up or down.
 * Returns `undefined` when the move is a no-op or `queueId` is not present.
 */
export function computeMovedQueuePosition(
  items: readonly QueuedPromptItem[],
  queueId: string,
  direction: "up" | "down",
): number | undefined {
  const currentIndex = items.findIndex((item) => item.queueId === queueId);
  if (currentIndex === -1) {
    return undefined;
  }
  const nextIndex = direction === "up" ? currentIndex - 1 : currentIndex + 1;
  if (nextIndex < 0 || nextIndex >= items.length) {
    return undefined;
  }
  return nextIndex;
}

export interface PromptQueueDrawerProps {
  readonly items: readonly QueuedPromptItem[];
  readonly busy?: boolean;
  readonly canSteer?: boolean;
  readonly onUpdate: (request: {
    readonly queueId: string;
    readonly text?: string;
    readonly newPosition?: number;
    readonly steerNow?: boolean;
  }) => void;
  readonly onDelete: (queueId: string) => void;
}

export function PromptQueueDrawer({
  items,
  busy = false,
  canSteer = true,
  onUpdate,
  onDelete,
}: PromptQueueDrawerProps) {
  const [editingId, setEditingId] = useState<string | undefined>(undefined);
  const [draftText, setDraftText] = useState("");

  if (items.length === 0) {
    return null;
  }

  return (
    <section
      aria-label={m.spec02_queue_drawer_title({ count: items.length })}
      className="border-b border-bg bg-s2 px-3.5 py-2"
    >
      <div className="mb-1.5 flex items-center gap-1.5 text-[11px] leading-4 font-semibold tracking-[0.04em] text-tx3 uppercase">
        <Layers className="size-3.5 shrink-0 text-ac" aria-hidden="true" />
        <span>{m.spec02_queue_drawer_title({ count: items.length })}</span>
      </div>
      <ul className="flex max-h-40 flex-col gap-1 overflow-y-auto">
        {items.map((item, index) => {
          const isEditing = editingId === item.queueId;
          const upTarget = computeMovedQueuePosition(items, item.queueId, "up");
          const downTarget = computeMovedQueuePosition(items, item.queueId, "down");
          return (
            <li
              key={item.queueId}
              className="flex min-h-7 items-center gap-1.5 bg-s1 px-2.5 py-1 text-[12.5px] leading-5"
            >
              <span className="w-4 shrink-0 font-mono text-[11px] tabular-nums text-tx3">
                {index + 1}.
              </span>
              {isEditing ? (
                <>
                  <Input
                    value={draftText}
                    aria-label={m.spec02_queue_edit()}
                    onChange={(event) => setDraftText(event.target.value)}
                    onKeyDown={(event) => {
                      if (event.key === "Enter" && draftText.trim().length > 0) {
                        event.preventDefault();
                        onUpdate({ queueId: item.queueId, text: draftText.trim() });
                        setEditingId(undefined);
                      } else if (event.key === "Escape") {
                        event.preventDefault();
                        setEditingId(undefined);
                      }
                    }}
                    className="h-7 min-w-0 flex-1 text-[12.5px]"
                  />
                  <Button
                    type="button"
                    variant="primary"
                    size="icon-sm"
                    disabled={busy || draftText.trim().length === 0}
                    aria-label={m.spec02_queue_save()}
                    title={m.spec02_queue_save()}
                    onClick={() => {
                      onUpdate({ queueId: item.queueId, text: draftText.trim() });
                      setEditingId(undefined);
                    }}
                  >
                    <Check className="size-3.5" />
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    aria-label={m.spec02_queue_cancel_edit()}
                    title={m.spec02_queue_cancel_edit()}
                    onClick={() => setEditingId(undefined)}
                  >
                    <CloseIcon className="size-3.5" />
                  </Button>
                </>
              ) : (
                <>
                  <span className="min-w-0 flex-1 truncate text-foreground">{item.text}</span>
                  {canSteer ? (
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      disabled={busy}
                      onClick={() => onUpdate({ queueId: item.queueId, steerNow: true })}
                      className="h-6 px-2 text-[11px] text-ac hover:text-ac"
                    >
                      {m.spec02_queue_steer()}
                    </Button>
                  ) : null}
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    disabled={busy || upTarget === undefined}
                    aria-label={m.spec02_queue_move_up()}
                    title={m.spec02_queue_move_up()}
                    onClick={() => {
                      if (upTarget !== undefined) {
                        onUpdate({ queueId: item.queueId, newPosition: upTarget });
                      }
                    }}
                    className="size-6 text-tx3"
                  >
                    <ArrowUp className="size-3.5" />
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    disabled={busy || downTarget === undefined}
                    aria-label={m.spec02_queue_move_down()}
                    title={m.spec02_queue_move_down()}
                    onClick={() => {
                      if (downTarget !== undefined) {
                        onUpdate({ queueId: item.queueId, newPosition: downTarget });
                      }
                    }}
                    className="size-6 text-tx3"
                  >
                    <ArrowDown className="size-3.5" />
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    disabled={busy}
                    aria-label={m.spec02_queue_edit()}
                    title={m.spec02_queue_edit()}
                    onClick={() => {
                      setDraftText(item.text);
                      setEditingId(item.queueId);
                    }}
                    className="size-6 text-tx3"
                  >
                    <Pen className="size-3.5" />
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    disabled={busy}
                    aria-label={m.spec02_queue_delete()}
                    title={m.spec02_queue_delete()}
                    onClick={() => onDelete(item.queueId)}
                    className="size-6 text-tx3 hover:text-err"
                  >
                    <Trash className="size-3.5" />
                  </Button>
                </>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
