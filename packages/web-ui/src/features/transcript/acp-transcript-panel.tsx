// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  AgentProvider,
  AskKind,
  PermissionOptionKind,
  PromptDispatchMode,
  SessionStatus,
  type AskOption,
  type AskRequest,
  type Session,
} from "@soramux/proto-ts";
import ArrowDown from "~icons/solar/arrow-down-linear";
import ArrowUp from "~icons/solar/arrow-up-linear";
import ChatSquare from "~icons/solar/chat-square-linear";
import Check from "~icons/solar/check-linear";
import ChevronRight from "~icons/solar/alt-arrow-right-linear";
import Command from "~icons/solar/command-linear";
import DangerCircle from "~icons/solar/danger-circle-linear";
import FileIcon from "~icons/solar/file-linear";
import Loader from "~icons/solar/loader-linear";
import Magnifer from "~icons/solar/magnifer-linear";
import Pen from "~icons/solar/pen-linear";
import Square from "~icons/solar/stop-linear";
import Shield from "~icons/solar/shield-linear";
import { useMemo, useRef, useState } from "react";
import { useProjects } from "../../api/workspace";
import { AttachmentPreviewDialog } from "../composer/attachment-preview-dialog";
import { ComposerAttachmentTray, type DraftAttachment } from "../composer/composer-attachment-tray";
import { PromptEditor, type PromptEditorHandle } from "../composer/prompt-editor";
import { useComposerAttachments } from "../composer/use-composer-attachments";
import { usePendingAsks, useResolveAsk } from "../../api/asks";
import { useSubagents } from "../../api/coordination";
import { describeConnectError } from "../../api/errors";
import {
  useCheckpoints,
  useDeleteQueuedPrompt,
  useEnqueuePrompt,
  usePromptQueue,
  useRewindSession,
  useSetSessionGoal,
  useUpdateQueuedPrompt,
} from "../../api/session-turns";
import {
  useCancelPrompt,
  useSendPrompt,
  useSetSessionMode,
  useTranscript,
} from "../../api/sessions";
import { Button } from "../../components/ui/button";
import { EmptyState } from "../../components/ui/empty-state";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { Kbd } from "../../components/ui/kbd";
import { Textarea } from "../../components/ui/textarea";
import { cn } from "../../components/ui/cn";
import { m } from "../../paraglide/messages.js";
import { getActiveLocale } from "../../platform/locale";
import { diffCards, type DiffSummary } from "./diff";
import { foldTranscript, type TranscriptItem, type ToolTranscriptItem } from "./fold";
import { SessionModelPicker } from "./session-model-picker";
import { groupToolCalls, type ToolGroupCategory } from "./tool-groups";
import { useScrollFollow } from "./use-scroll-follow";
import { TranscriptAttachmentStrip, UserPromptText } from "./transcript-attachments";
import { SubagentTaskCard } from "../subagents/subagent-task-card";
import {
  CheckpointStrip,
  mapUserItemsToCheckpoints,
  summarizeTurnCheckpoints,
  type TurnCheckpointSummary,
} from "./checkpoint-strip";
import { ForkSessionDialog } from "./fork-session-dialog";
import { PromptQueueDrawer, parseComposerSlashCommand } from "./prompt-queue-drawer";
import { SecretAskInput } from "./secret-ask-input";

interface ModeOption {
  readonly id: string;
  readonly name: string;
}

function parseModes(acpInitJson: string): {
  readonly modes: readonly ModeOption[];
  readonly currentModeId: string | undefined;
} {
  try {
    const value: unknown = JSON.parse(acpInitJson);
    if (typeof value !== "object" || value === null || !("modes" in value)) {
      return { modes: [], currentModeId: undefined };
    }
    const modes = (value as { modes: unknown }).modes;
    if (typeof modes !== "object" || modes === null) {
      return { modes: [], currentModeId: undefined };
    }
    const state = modes as { currentModeId?: unknown; availableModes?: unknown };
    const currentModeId = typeof state.currentModeId === "string" ? state.currentModeId : undefined;
    const available = Array.isArray(state.availableModes) ? state.availableModes : [];
    const parsed: ModeOption[] = [];
    for (const entry of available) {
      if (
        typeof entry === "object" &&
        entry !== null &&
        "id" in entry &&
        "name" in entry &&
        typeof (entry as { id: unknown }).id === "string" &&
        typeof (entry as { name: unknown }).name === "string"
      ) {
        parsed.push({
          id: (entry as { id: string }).id,
          name: (entry as { name: string }).name,
        });
      }
    }
    return { modes: parsed, currentModeId };
  } catch {
    return { modes: [], currentModeId: undefined };
  }
}

function providerLabel(provider: AgentProvider): string {
  switch (provider) {
    case AgentProvider.CLAUDE_CODE:
      return "Claude Code";
    case AgentProvider.CODEX:
      return "Codex";
    case AgentProvider.ANTIGRAVITY:
      return "Antigravity";
    case AgentProvider.OPENCODE:
      return "OpenCode";
    case AgentProvider.CURSOR:
      return "Cursor";
    case AgentProvider.CUSTOM:
      return m.transcript_custom_agent();
    default:
      return m.transcript_acp_agent();
  }
}

function isTerminal(status: SessionStatus): boolean {
  return (
    status === SessionStatus.STOPPED ||
    status === SessionStatus.COMPLETED ||
    status === SessionStatus.FAILED
  );
}

function isTurnActive(status: SessionStatus): boolean {
  return status === SessionStatus.RUNNING || status === SessionStatus.WAITING_ASK;
}

function InlineCode({ text }: { readonly text: string }) {
  const parts = text.split(/(`[^`\n]+`)/g);
  return (
    <>
      {parts.map((part, index) =>
        part.startsWith("`") && part.endsWith("`") && part.length > 2 ? (
          <code
            key={`${part}-${index}`}
            className="bg-s3 px-1 font-mono text-[0.92em] text-foreground"
          >
            {part.slice(1, -1)}
          </code>
        ) : (
          part
        ),
      )}
    </>
  );
}

function MarkdownishText({ text }: { readonly text: string }) {
  const segments = text.split(/```/);
  return (
    <>
      {segments.map((segment, index) =>
        index % 2 === 1 ? (
          <pre
            key={`code-${index}`}
            className="my-3 overflow-x-auto bg-s1 p-3 font-mono text-[12px] leading-5 text-tx2"
          >
            {segment.replace(/^\w*\n/, "")}
          </pre>
        ) : (
          <InlineCode key={`text-${index}`} text={segment} />
        ),
      )}
    </>
  );
}

function AgentProse({ text }: { readonly text: string }) {
  const paragraphs = text.split(/\n{2,}/);
  return (
    <div className="space-y-3 text-[14px] leading-6 text-foreground">
      {paragraphs.map((paragraph, index) => {
        const heading = /^(#{1,3})\s+(.+)$/.exec(paragraph);
        if (heading !== null) {
          return (
            <p key={index} className="font-semibold text-foreground">
              {heading[2]}
            </p>
          );
        }
        const list = paragraph.split("\n").every((line) => /^\s*([-*]|\d+\.)\s+/.test(line));
        if (list) {
          return (
            <ul key={index} className="ml-4 list-disc space-y-0.5">
              {paragraph.split("\n").map((line, lineIndex) => (
                <li key={lineIndex}>
                  <MarkdownishText text={line.replace(/^\s*([-*]|\d+\.)\s+/, "")} />
                </li>
              ))}
            </ul>
          );
        }
        return (
          <p key={index} className="whitespace-pre-wrap break-words">
            <MarkdownishText text={paragraph} />
          </p>
        );
      })}
    </div>
  );
}

function DiffCard({ summary }: { readonly summary: DiffSummary }) {
  return (
    <div className="overflow-hidden bg-s1">
      <div className="flex min-h-7 items-center gap-2 bg-s2 px-3 text-[12px] leading-[18px]">
        <FileIcon className="size-3.5 shrink-0 text-tx3" aria-hidden="true" />
        <span className="min-w-0 flex-1 truncate font-mono text-tx2">{summary.path}</span>
        <span className="shrink-0 font-mono text-[11px] tabular-nums text-ok">
          +{summary.additions}
        </span>
        <span className="shrink-0 font-mono text-[11px] tabular-nums text-err">
          −{summary.removals}
        </span>
      </div>
      <div className="max-h-72 overflow-auto py-1 font-mono text-[12px] leading-5">
        {summary.lines.map((line, index) => (
          <div
            key={`${line.kind}-${index}`}
            className={cn(
              "flex min-h-5",
              line.kind === "add" && "bg-diff-added-bg",
              line.kind === "remove" && "bg-diff-removed-bg",
            )}
          >
            <span className="w-10 shrink-0 pr-3 text-right text-tx3 select-none" aria-hidden="true">
              {line.kind === "add" ? "+" : line.kind === "remove" ? "−" : " "}
            </span>
            <code
              className={cn(
                "min-w-0 flex-1 pr-2 whitespace-pre-wrap break-all",
                line.kind === "add"
                  ? "text-diff-added"
                  : line.kind === "remove"
                    ? "text-diff-removed"
                    : "text-tx2",
              )}
            >
              {line.text || " "}
            </code>
          </div>
        ))}
      </div>
    </div>
  );
}

function toolSubtitle(tool: ToolTranscriptItem): string | undefined {
  const location = tool.locations[0];
  if (location === undefined || tool.title.includes(location)) {
    return undefined;
  }
  return location;
}

function ToolCallGroup({
  category,
  label,
  tools,
}: {
  readonly category: ToolGroupCategory;
  readonly label: string;
  readonly tools: readonly ToolTranscriptItem[];
}) {
  const running = tools.some((tool) => tool.status === "in_progress" || tool.status === "pending");
  const failed = tools.some((tool) => tool.status === "failed");
  const [openState, setOpenState] = useState<boolean | undefined>(undefined);
  const open = openState ?? running;
  const additions = tools.reduce(
    (count, tool) => count + diffCards(tool.content).reduce((sum, diff) => sum + diff.additions, 0),
    0,
  );
  const removals = tools.reduce(
    (count, tool) => count + diffCards(tool.content).reduce((sum, diff) => sum + diff.removals, 0),
    0,
  );
  const GroupIcon = category === "edit" ? Pen : category === "command" ? Command : Magnifer;
  const displayLabel = running
    ? tools.length === 1
      ? m.transcript_group_running_one({ count: tools.length })
      : m.transcript_group_running_other({ count: tools.length })
    : label;
  return (
    <div className="overflow-hidden bg-s1">
      <button
        type="button"
        className={cn(
          "flex h-8 w-full items-center gap-2 px-3 text-left text-[13px] leading-none font-medium transition-colors hover:bg-s2 hover:text-foreground",
          running || failed ? "text-foreground" : "text-tx2",
        )}
        aria-expanded={open}
        onClick={() => setOpenState(!open)}
      >
        <ChevronRight
          className={cn("size-3.5 shrink-0 text-tx3 transition-transform", open && "rotate-90")}
        />
        <GroupIcon className="size-3.5 shrink-0 text-tx2" aria-hidden="true" />
        <span className="min-w-0 flex-1 truncate">{displayLabel}</span>
        {additions > 0 ? (
          <span className="shrink-0 font-mono text-[12px] tabular-nums text-ok">+{additions}</span>
        ) : null}
        {removals > 0 ? (
          <span className="shrink-0 font-mono text-[12px] tabular-nums text-err">−{removals}</span>
        ) : null}
        {running ? (
          <Loader className="size-3.5 shrink-0 text-ac pulse-dot" aria-hidden="true" />
        ) : null}
        {failed ? (
          <span className="shrink-0 text-[12px] font-normal text-err">{m.common_failed()}</span>
        ) : null}
      </button>
      {open ? (
        <div>
          {tools.map((tool) => {
            const subtitle = toolSubtitle(tool);
            const diffs = diffCards(tool.content);
            return (
              <div key={tool.toolCallId}>
                <div className="flex min-h-7 items-center gap-2 border-t border-bg px-3 pl-8 font-mono text-[12px] leading-[18px] text-tx2">
                  <span className="w-[52px] shrink-0 truncate text-[11px] text-tx3">
                    {tool.toolKind ?? m.inspector_tool_kind_fallback()}
                  </span>
                  <span className="min-w-0 flex-1 break-words">
                    <span className="text-tx2">{tool.title}</span>
                    {subtitle === undefined ? null : (
                      <span className="block truncate text-tx3">{subtitle}</span>
                    )}
                  </span>
                  {tool.status === "failed" ? (
                    <span className="shrink-0 text-[11px] text-err">{m.common_failed()}</span>
                  ) : null}
                </div>
                {diffs.map((diff, index) => (
                  <DiffCard key={`${diff.path}-${index}`} summary={diff} />
                ))}
              </div>
            );
          })}
        </div>
      ) : null}
    </div>
  );
}

function ThoughtItem({ text }: { readonly text: string }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="flex flex-col gap-2">
      <button
        type="button"
        className="flex items-center gap-1.5 self-start text-[13px] leading-5 text-tx3 transition-colors hover:text-tx2"
        aria-expanded={open}
        onClick={() => setOpen((current) => !current)}
      >
        <ChevronRight
          className={cn("size-3.5 shrink-0 transition-transform", open && "rotate-90")}
        />
        {m.transcript_thought()}
      </button>
      {open ? (
        <p className="border-l-2 border-s3 pl-2.5 text-[13px] leading-5 whitespace-pre-wrap text-tx3">
          {text}
        </p>
      ) : null}
    </div>
  );
}

function PlanItem({ item }: { readonly item: Extract<TranscriptItem, { kind: "plan" }> }) {
  const completed = item.entries.filter((entry) => entry.status === "completed").length;
  return (
    <div className="bg-s2 px-3.5 py-3">
      <div className="mb-2 flex items-center justify-between gap-3">
        <span className="text-[11px] leading-4 font-semibold tracking-[0.06em] text-tx3 uppercase">
          {m.transcript_plan()}
        </span>
        <span className="font-mono text-[12px] tabular-nums text-tx3">
          {completed} / {item.entries.length}
        </span>
      </div>
      <ul className="flex flex-col gap-1.5 text-[13px] leading-5">
        {item.entries.map((entry, index) => (
          <li key={`${entry.content}-${index}`} className="flex items-center gap-2">
            {entry.status === "completed" ? (
              <Check className="size-3.5 shrink-0 text-ok" aria-hidden="true" />
            ) : entry.status === "in_progress" ? (
              <span className="mx-1 size-1.5 shrink-0 bg-ok pulse-dot" aria-hidden="true" />
            ) : (
              <span
                className="mx-1 size-1.5 shrink-0 border-[1.5px] border-status-idle"
                aria-hidden="true"
              />
            )}
            <span
              className={cn(
                entry.status === "completed"
                  ? "text-tx3 line-through"
                  : entry.status === "in_progress"
                    ? "text-foreground"
                    : "text-tx2",
              )}
            >
              {entry.content}
            </span>
          </li>
        ))}
      </ul>
    </div>
  );
}

function UsageItem({ item }: { readonly item: Extract<TranscriptItem, { kind: "usage" }> }) {
  const usedPercent = item.size > 0 ? Math.min(100, (item.used / item.size) * 100) : 0;
  return (
    <div className="flex items-center gap-2.5 px-0.5 text-[12px] leading-[18px] text-tx3">
      <span className="shrink-0">{m.transcript_context()}</span>
      <span className="h-1 min-w-0 max-w-[220px] flex-1 overflow-hidden bg-s3">
        <span className="block h-full bg-ac" style={{ width: `${usedPercent}%` }} />
      </span>
      <span className="min-w-0 truncate font-mono tabular-nums">
        {m.transcript_tokens({
          used: item.used.toLocaleString(getActiveLocale()),
          size: item.size.toLocaleString(getActiveLocale()),
        })}
        {item.costUsd !== undefined ? ` · $${item.costUsd.toFixed(4)}` : ""}
      </span>
    </div>
  );
}

function ModeItem({ item }: { readonly item: Extract<TranscriptItem, { kind: "mode" }> }) {
  return (
    <div className="flex items-center gap-2.5 text-[12px] leading-[18px] text-tx3">
      <span className="h-px w-6 shrink-0 bg-line" aria-hidden="true" />
      <span className="shrink-0">{m.transcript_mode_changed({ mode: item.modeId })}</span>
      <span className="h-px min-w-6 flex-1 bg-line" aria-hidden="true" />
    </div>
  );
}

function PermissionButton({
  option,
  disabled,
  onSelect,
}: {
  readonly option: AskOption;
  readonly disabled: boolean;
  readonly onSelect: () => void;
}) {
  const variant =
    option.permissionKind === PermissionOptionKind.ALLOW_ONCE
      ? "primary"
      : option.permissionKind === PermissionOptionKind.REJECT_ONCE ||
          option.permissionKind === PermissionOptionKind.REJECT_ALWAYS
        ? "destructive"
        : "default";
  const shortcut =
    option.permissionKind === PermissionOptionKind.ALLOW_ONCE
      ? "⏎"
      : option.permissionKind === PermissionOptionKind.ALLOW_ALWAYS
        ? "⇧⏎"
        : option.permissionKind === PermissionOptionKind.REJECT_ONCE ||
            option.permissionKind === PermissionOptionKind.REJECT_ALWAYS
          ? "Esc"
          : undefined;
  return (
    <Button variant={variant} size="sm" disabled={disabled} onClick={onSelect}>
      {option.label}
      {shortcut === undefined ? null : (
        <Kbd className={cn(variant === "primary" && "bg-ac-ink/15 text-ac-ink")}>{shortcut}</Kbd>
      )}
    </Button>
  );
}

function permissionRank(kind: PermissionOptionKind): number {
  switch (kind) {
    case PermissionOptionKind.ALLOW_ONCE:
      return 0;
    case PermissionOptionKind.ALLOW_ALWAYS:
      return 1;
    case PermissionOptionKind.REJECT_ONCE:
      return 2;
    case PermissionOptionKind.REJECT_ALWAYS:
      return 3;
    default:
      return 4;
  }
}

function isRejectOption(option: AskOption): boolean {
  return (
    option.permissionKind === PermissionOptionKind.REJECT_ONCE ||
    option.permissionKind === PermissionOptionKind.REJECT_ALWAYS
  );
}

function AskCard({
  ask,
  providerName,
  position,
  total,
}: {
  readonly ask: AskRequest;
  readonly providerName: string;
  readonly position: number;
  readonly total: number;
}) {
  const resolveAsk = useResolveAsk();
  const [answer, setAnswer] = useState("");
  const busy = resolveAsk.isPending;
  const isPermission = ask.kind === AskKind.PERMISSION || ask.options.length > 0;
  const HeadingIcon = isPermission ? Shield : ChatSquare;
  const orderedOptions = [...ask.options].sort(
    (left, right) => permissionRank(left.permissionKind) - permissionRank(right.permissionKind),
  );
  const allowOptions = orderedOptions.filter((option) => !isRejectOption(option));
  const rejectOptions = orderedOptions.filter(isRejectOption);

  const isSecret = ask.kind === AskKind.SECRET;
  const resolve = async (request: {
    selectedOptionId?: string;
    answer?: string;
    cancelled?: boolean;
  }) => {
    try {
      await resolveAsk.mutateAsync({
        askId: ask.askId,
        selectedOptionId: request.selectedOptionId ?? "",
        answer: request.answer ?? "",
        cancelled: request.cancelled ?? false,
        resolvedByClient: "web-ui",
      });
    } catch {
      // The mutation error is rendered below.
    }
  };

  return (
    <section
      role="alertdialog"
      aria-label={m.transcript_permission_request()}
      className="flex flex-col bg-s2 shadow-[inset_0_2px_0_var(--warn),var(--shadow-soft)]"
    >
      <div className="flex items-center gap-2.5 px-4 pt-3.5 pb-2.5">
        <span className="text-warn" aria-hidden="true">
          <HeadingIcon className="size-[18px]" />
        </span>
        <div className="flex min-w-0 flex-1 flex-col">
          <p className="truncate text-[14px] leading-[22px] font-semibold text-foreground">
            {isPermission ? m.transcript_approval_needed() : ask.question}
          </p>
          <p className="truncate text-[12px] leading-[18px] text-tx2">
            {isPermission
              ? ask.question || m.transcript_permission_request()
              : m.transcript_ask_provider({ provider: providerName })}
          </p>
        </div>
        {total > 1 ? (
          <span className="shrink-0 font-mono text-[11px] tabular-nums text-warn">
            {m.transcript_ask_position({ current: position, total })}
          </span>
        ) : null}
      </div>

      {isPermission && ask.acpToolCallJson.length > 0 ? (
        <div className="px-4">
          <div className="bg-terminal-background px-3 py-2.5 font-mono text-[12.5px] leading-5 text-terminal-foreground">
            <span className="text-ok">$</span>{" "}
            <span className="break-all">
              {toolCallCommand(ask.acpToolCallJson) ?? toolCallTitle(ask.acpToolCallJson)}
            </span>
          </div>
        </div>
      ) : null}

      {isSecret ? (
        <SecretAskInput
          busy={busy}
          onSubmitSecret={(secretValue) => resolve({ answer: secretValue })}
          onDismiss={() => resolve({ cancelled: true })}
        />
      ) : ask.options.length > 0 ? (
        <div className="flex flex-wrap items-center gap-2 px-4 py-3.5">
          {allowOptions.map((option) => (
            <PermissionButton
              key={option.optionId}
              option={option}
              disabled={busy}
              onSelect={() => void resolve({ selectedOptionId: option.optionId })}
            />
          ))}
          {rejectOptions.length > 0 ? <span className="min-w-2 flex-1" /> : null}
          {rejectOptions.map((option) => (
            <PermissionButton
              key={option.optionId}
              option={option}
              disabled={busy}
              onSelect={() => void resolve({ selectedOptionId: option.optionId })}
            />
          ))}
        </div>
      ) : ask.suggestedOptions.length > 0 ? (
        <div className="flex flex-wrap gap-2 px-4 py-3.5">
          {ask.suggestedOptions.map((option) => (
            <Button
              key={option}
              variant="default"
              size="sm"
              disabled={busy}
              onClick={() => void resolve({ answer: option })}
            >
              {option}
            </Button>
          ))}
        </div>
      ) : (
        <form
          className="flex flex-col gap-2 px-4 pt-1 pb-4"
          onSubmit={(event) => {
            event.preventDefault();
            if (answer.trim().length > 0) {
              void resolve({ answer: answer.trim() });
            }
          }}
        >
          <Textarea
            rows={3}
            aria-label={m.transcript_answer_aria()}
            className={cn(
              "min-h-20 text-[13px] leading-5",
              ask.kind === AskKind.ELICITATION && "font-mono text-[12px]",
            )}
            placeholder={
              ask.kind === AskKind.ELICITATION
                ? m.transcript_answer_json_placeholder()
                : m.transcript_answer_placeholder()
            }
            value={answer}
            onChange={(event) => setAnswer(event.target.value)}
          />
          <div className="flex items-center justify-between gap-3">
            <span className="min-w-0 truncate text-[12px] text-tx3">
              {ask.kind === AskKind.ELICITATION
                ? m.transcript_answer_hint()
                : m.transcript_answer_placeholder()}
            </span>
            <Button
              type="submit"
              variant="primary"
              size="sm"
              disabled={busy || answer.trim().length === 0}
            >
              {m.transcript_answer()}
            </Button>
          </div>
        </form>
      )}

      {resolveAsk.error ? (
        <p className="px-4 pb-3 text-[11px] text-err">{describeConnectError(resolveAsk.error)}</p>
      ) : null}
    </section>
  );
}

function toolCallTitle(rawJson: string): string {
  try {
    const value: unknown = JSON.parse(rawJson);
    if (typeof value === "object" && value !== null && "title" in value) {
      const title = (value as { title: unknown }).title;
      if (typeof title === "string") {
        return title;
      }
    }
  } catch {
    // Fall through to the generic label.
  }
  return m.inspector_tool_details();
}

function toolCallCommand(rawJson: string): string | undefined {
  try {
    const value: unknown = JSON.parse(rawJson);
    if (typeof value === "object" && value !== null && "rawInput" in value) {
      const rawInput = (value as { rawInput: unknown }).rawInput;
      if (typeof rawInput === "object" && rawInput !== null && "command" in rawInput) {
        const command = (rawInput as { command: unknown }).command;
        if (typeof command === "string" && command.length > 0) {
          return command;
        }
      }
    }
  } catch {
    // Fall through to the title.
  }
  return undefined;
}

function GoalBanner({ session }: { readonly session: Session }) {
  const setGoal = useSetSessionGoal();
  if (session.goal.trim().length === 0) {
    return null;
  }
  const maxIters = session.goalMaxIterations > 0 ? session.goalMaxIterations : 5;
  return (
    <section
      aria-label={m.spec02_goal_banner_title({
        iteration: session.goalIteration,
        max: maxIters,
      })}
      className="flex flex-wrap items-center gap-2.5 bg-s2 px-3.5 py-2.5 shadow-[inset_2px_0_0_var(--ac)]"
    >
      <span className="font-mono text-[11px] font-semibold tracking-[0.04em] text-ac uppercase">
        {m.spec02_goal_banner_title({
          iteration: session.goalIteration,
          max: maxIters,
        })}
      </span>
      {session.goalPaused ? (
        <span className="bg-s3 px-1.5 py-0.5 text-[11px] text-warn">
          {m.spec02_goal_paused_badge()}
        </span>
      ) : null}
      <span className="min-w-0 flex-1 truncate text-[13px] text-foreground">{session.goal}</span>
      <Button
        type="button"
        variant="ghost"
        size="sm"
        disabled={setGoal.isPending}
        onClick={() => {
          void setGoal.mutateAsync({
            sessionId: session.sessionId,
            goal: session.goal,
            maxIterations: maxIters,
            paused: !session.goalPaused,
          });
        }}
        className="h-6 px-2 text-[11.5px]"
      >
        {session.goalPaused ? m.spec02_goal_resume() : m.spec02_goal_pause()}
      </Button>
      <Button
        type="button"
        variant="ghost"
        size="sm"
        disabled={setGoal.isPending}
        onClick={() => {
          void setGoal.mutateAsync({
            sessionId: session.sessionId,
            goal: "",
            maxIterations: 0,
            paused: false,
          });
        }}
        className="h-6 px-2 text-[11.5px] text-tx3 hover:text-err"
      >
        {m.spec02_goal_clear()}
      </Button>
    </section>
  );
}

function AssistantRow({
  item,
  checkpoint,
  rewindDisabled = false,
  onRewind,
  onFork,
}: {
  readonly item: TranscriptItem;
  readonly checkpoint?: TurnCheckpointSummary | undefined;
  readonly rewindDisabled?: boolean;
  readonly onRewind?: ((checkpointId: string, restoreFiles: boolean) => void) | undefined;
  readonly onFork?: ((checkpointId: string, isSideChat: boolean) => void) | undefined;
}) {
  switch (item.kind) {
    case "user":
      return (
        <div className="flex flex-col items-end gap-1.5">
          <TranscriptAttachmentStrip attachments={item.attachments} />
          {item.text.length === 0 ? null : (
            <div className="max-w-[78%] bg-s3 px-4 py-3 text-[14px] leading-[22px] break-words whitespace-pre-wrap">
              <UserPromptText text={item.text} />
            </div>
          )}
          {checkpoint !== undefined && onRewind !== undefined && onFork !== undefined ? (
            <CheckpointStrip
              summary={checkpoint}
              disabled={rewindDisabled}
              onRewind={onRewind}
              onFork={onFork}
            />
          ) : null}
        </div>
      );
    case "message":
      return <AgentProse text={item.text} />;
    case "thought":
      return <ThoughtItem text={item.text} />;
    case "plan":
      return <PlanItem item={item} />;
    case "mode":
      return <ModeItem item={item} />;
    case "usage":
      return <UsageItem item={item} />;
    case "tool":
      return null;
  }
}

function Composer({
  session,
  onOpenForkDialog,
}: {
  readonly session: Session;
  readonly onOpenForkDialog: (options: {
    readonly checkpointId: string;
    readonly isSideChat: boolean;
    readonly defaultPrompt: string;
  }) => void;
}) {
  const sendPrompt = useSendPrompt();
  const cancelPrompt = useCancelPrompt();
  const setMode = useSetSessionMode();
  const promptQueue = usePromptQueue(session.sessionId);
  const enqueuePrompt = useEnqueuePrompt();
  const updateQueuedPrompt = useUpdateQueuedPrompt();
  const deleteQueuedPrompt = useDeleteQueuedPrompt();
  const setSessionGoal = useSetSessionGoal();
  const [prompt, setPrompt] = useState("");
  const draft = useComposerAttachments(prompt, setPrompt);
  const editorRef = useRef<PromptEditorHandle>(null);
  const projects = useProjects();
  const projectId =
    projects.data?.projects.find((project) => project.projectId === session.projectId)?.projectId ??
    session.projectId;
  const modeInfo = useMemo(() => parseModes(session.acpInitJson), [session.acpInitJson]);
  const running = isTurnActive(session.status);
  const terminal = isTerminal(session.status);
  const provider = providerLabel(session.provider);
  const modeValue = session.currentModeId || modeInfo.currentModeId || "";
  // The Default/Plan pill in SessionModelPicker covers those two ACP modes; keep the full mode
  // selector only for agents that advertise additional modes.
  const hasExtraModes = modeInfo.modes.some((mode) => mode.id !== "default" && mode.id !== "plan");

  const uploading = draft.attachments.some((attachment) => attachment.status === "uploading");

  const handleSlashIfPresent = async (): Promise<boolean> => {
    const parsed = parseComposerSlashCommand(prompt);
    if (parsed.kind === "none") {
      return false;
    }
    if (parsed.kind === "goal-set") {
      await setSessionGoal.mutateAsync({
        sessionId: session.sessionId,
        goal: parsed.goal,
        maxIterations: 5,
        paused: false,
      });
      setPrompt("");
      draft.reset();
      return true;
    }
    if (parsed.kind === "goal-clear") {
      await setSessionGoal.mutateAsync({
        sessionId: session.sessionId,
        goal: "",
        maxIterations: 0,
        paused: false,
      });
      setPrompt("");
      draft.reset();
      return true;
    }
    if (parsed.kind === "fork" || parsed.kind === "side") {
      onOpenForkDialog({
        checkpointId: "",
        isSideChat: parsed.kind === "side",
        defaultPrompt: parsed.initialPrompt,
      });
      setPrompt("");
      draft.reset();
      return true;
    }
    return false;
  };

  const dispatchQueuedOrSteer = async (mode: PromptDispatchMode) => {
    if (terminal || uploading) {
      return;
    }
    try {
      if (await handleSlashIfPresent()) {
        return;
      }
      const text = prompt.trim();
      const attachmentIds = draft.attachmentIdsFor(prompt);
      const resourcePaths = draft.resourcePathsFor(prompt);
      if (text.length === 0 && attachmentIds.length === 0 && resourcePaths.length === 0) {
        return;
      }
      await enqueuePrompt.mutateAsync({
        sessionId: session.sessionId,
        text,
        attachmentIds,
        resourcePaths,
        mode,
      });
      setPrompt("");
      draft.reset();
    } catch {
      // Mutation error rendered below.
    }
  };

  const submit = async () => {
    if (terminal || uploading) {
      return;
    }
    try {
      if (await handleSlashIfPresent()) {
        return;
      }
    } catch {
      return;
    }
    if (running) {
      await dispatchQueuedOrSteer(PromptDispatchMode.QUEUE);
      return;
    }
    const text = prompt.trim();
    const attachmentIds = draft.attachmentIdsFor(prompt);
    const resourcePaths = draft.resourcePathsFor(prompt);
    if (text.length === 0 && attachmentIds.length === 0 && resourcePaths.length === 0) {
      return;
    }
    try {
      await sendPrompt.mutateAsync({
        sessionId: session.sessionId,
        text,
        attachmentIds,
        resourcePaths,
      });
      setPrompt("");
      draft.reset();
    } catch {
      // The mutation error is rendered below.
    }
  };

  if (terminal) {
    const failed = session.status === SessionStatus.FAILED;
    return (
      <div className="flex items-center gap-3 border-t border-bg bg-side px-3.5 py-3">
        <span className="inline-flex shrink-0 items-center gap-1.5 text-[12px] leading-4 font-medium text-tx2">
          <span
            className={cn("size-1.5", failed ? "bg-err" : "bg-status-idle")}
            aria-hidden="true"
          />
          {failed ? m.session_status_error() : m.session_status_stopped()}
        </span>
        <span className="min-w-0 flex-1 truncate text-[13px] leading-5 text-tx2">
          {m.transcript_prompt_stopped()}
        </span>
      </div>
    );
  }

  return (
    <div className="flex flex-col">
      <div
        className={cn(
          "bg-s1 focus-within:bg-s2",
          session.status === SessionStatus.WAITING_ASK && "opacity-60",
        )}
      >
        <span id="session-followup-label" className="sr-only">
          {m.transcript_followup_label()}
        </span>
        <ComposerAttachmentTray
          attachments={draft.attachments}
          onPreview={draft.setPreview}
          onInsertRef={(attachment: DraftAttachment) =>
            editorRef.current?.insertAttachment(attachment)
          }
          onRemove={draft.removeAttachment}
          disabled={terminal}
        />
        <PromptEditor
          ref={editorRef}
          value={prompt}
          onChange={setPrompt}
          attachments={draft.attachments}
          onAttachmentsChange={draft.setAttachments}
          onSubmit={() => void submit()}
          disabled={terminal}
          queueDrawer={
            <PromptQueueDrawer
              items={promptQueue.data?.items ?? []}
              busy={updateQueuedPrompt.isPending || deleteQueuedPrompt.isPending}
              canSteer={!terminal}
              onUpdate={(req) => {
                void updateQueuedPrompt.mutateAsync({
                  sessionId: session.sessionId,
                  queueId: req.queueId,
                  ...(req.text === undefined ? {} : { text: req.text }),
                  ...(req.newPosition === undefined ? {} : { newPosition: req.newPosition }),
                  steerNow: req.steerNow ?? false,
                });
              }}
              onDelete={(queueId) => {
                void deleteQueuedPrompt.mutateAsync({
                  sessionId: session.sessionId,
                  queueId,
                });
              }}
            />
          }
          {...(running
            ? {
                runningActions: {
                  canDispatch: draft.canSubmit && !uploading,
                  busy: enqueuePrompt.isPending || setSessionGoal.isPending,
                  onQueue: () => void dispatchQueuedOrSteer(PromptDispatchMode.QUEUE),
                  onSteerNow: () => void dispatchQueuedOrSteer(PromptDispatchMode.STEER),
                },
              }
            : {})}
          labelledBy="session-followup-label"
          sessionId={session.sessionId}
          {...(projectId.length === 0 ? {} : { projectId })}
          placeholder={
            terminal
              ? m.transcript_prompt_stopped()
              : session.status === SessionStatus.WAITING_ASK
                ? m.transcript_prompt_waiting()
                : running
                  ? m.transcript_prompt_running()
                  : m.transcript_prompt_reply()
          }
          minHeightClassName="min-h-12"
          footer={
            <>
              <SessionModelPicker session={session} providerName={provider} disabled={terminal} />
              {hasExtraModes ? (
                <Select
                  value={modeValue.length > 0 ? modeValue : undefined}
                  disabled={setMode.isPending || terminal}
                  onValueChange={(modeId) => {
                    void setMode.mutateAsync({ sessionId: session.sessionId, modeId });
                  }}
                >
                  <SelectTrigger
                    size="sm"
                    aria-label={m.transcript_agent_mode()}
                    className="h-7 w-auto gap-1 border-0 bg-transparent px-2 text-xs shadow-none dark:bg-transparent"
                  >
                    <SelectValue placeholder={m.transcript_mode_placeholder()} />
                  </SelectTrigger>
                  <SelectContent align="start">
                    {modeInfo.modes.map((mode) => (
                      <SelectItem key={mode.id} value={mode.id}>
                        {mode.name}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              ) : null}
              <span className="flex-1" />
              {running ? (
                <Button
                  size="sm"
                  aria-label={m.transcript_stop_agent()}
                  title={m.transcript_stop_shortcut()}
                  disabled={cancelPrompt.isPending}
                  onClick={() => void cancelPrompt.mutateAsync({ sessionId: session.sessionId })}
                >
                  <Square className="size-3.5" />
                  {m.transcript_stop()}
                  <Kbd>Esc</Kbd>
                </Button>
              ) : (
                <Button
                  variant="primary"
                  size="icon-sm"
                  aria-label={m.transcript_send()}
                  disabled={
                    terminal ||
                    sendPrompt.isPending ||
                    !draft.canSubmit ||
                    draft.attachments.some((attachment) => attachment.status === "uploading")
                  }
                  onClick={() => void submit()}
                >
                  <ArrowUp className="size-4" />
                </Button>
              )}
            </>
          }
        />
      </div>
      <AttachmentPreviewDialog
        preview={draft.preview}
        open={draft.preview !== undefined}
        onOpenChange={(open) => {
          if (!open) {
            draft.setPreview(undefined);
          }
        }}
      />
      {sendPrompt.error ? (
        <p className="mt-1.5 px-1 text-[11px] text-err">{describeConnectError(sendPrompt.error)}</p>
      ) : null}
      {cancelPrompt.error ? (
        <p className="mt-1.5 px-1 text-[11px] text-err">
          {describeConnectError(cancelPrompt.error)}
        </p>
      ) : null}
      {setMode.error ? (
        <p className="mt-1.5 px-1 text-[11px] text-err">{describeConnectError(setMode.error)}</p>
      ) : null}
      {enqueuePrompt.error ? (
        <p className="mt-1.5 px-1 text-[11px] text-err">
          {describeConnectError(enqueuePrompt.error)}
        </p>
      ) : null}
      {setSessionGoal.error ? (
        <p className="mt-1.5 px-1 text-[11px] text-err">
          {describeConnectError(setSessionGoal.error)}
        </p>
      ) : null}
    </div>
  );
}

interface AcpTranscriptPanelProps {
  readonly session: Session;
}

export function AcpTranscriptPanel({ session }: AcpTranscriptPanelProps) {
  const transcriptQuery = useTranscript(session.sessionId);
  const checkpointsQuery = useCheckpoints(session.sessionId);
  const rewindSession = useRewindSession();
  const asks = usePendingAsks();
  const subagents = useSubagents(session.sessionId, true);
  const [forkDialog, setForkDialog] = useState<{
    readonly open: boolean;
    readonly checkpointId: string;
    readonly isSideChat: boolean;
    readonly defaultPrompt: string;
  }>({
    open: false,
    checkpointId: "",
    isSideChat: false,
    defaultPrompt: "",
  });
  const items = useMemo(
    () => foldTranscript(transcriptQuery.data?.updates ?? []),
    [transcriptQuery.data?.updates],
  );
  const rows = useMemo(() => groupToolCalls(items), [items]);
  const checkpointByUserItemId = useMemo(() => {
    const summaries = summarizeTurnCheckpoints(checkpointsQuery.data?.checkpoints ?? []);
    const userItemIds = items.filter((item) => item.kind === "user").map((item) => item.id);
    return mapUserItemsToCheckpoints(userItemIds, summaries);
  }, [checkpointsQuery.data?.checkpoints, items]);
  const sessionAsks = useMemo(
    () => (asks.data?.asks ?? []).filter((ask) => ask.sessionId === session.sessionId),
    [asks.data?.asks, session.sessionId],
  );
  const subagentTasks = subagents.data?.tasks ?? [];
  const hasSubagents = subagentTasks.length > 0;
  const providerName = providerLabel(session.provider);
  const scroll = useScrollFollow();

  return (
    <div className="flex h-full min-h-0 w-full flex-1 flex-col overflow-hidden">
      <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
        <div
          ref={scroll.ref}
          onScroll={scroll.onScroll}
          className="min-h-0 w-full flex-1 overflow-auto px-8 pt-6 pb-3"
        >
          <div className="mx-auto flex w-full max-w-[760px] flex-col gap-4">
            <GoalBanner session={session} />
            {rewindSession.error ? (
              <p className="bg-s2 px-3 py-2 text-[12px] text-err">
                {describeConnectError(rewindSession.error)}
              </p>
            ) : null}
            {transcriptQuery.isPending ? (
              <p className="text-[13px] text-tx3">{m.transcript_loading()}</p>
            ) : null}
            {transcriptQuery.isError ? (
              <div role="alert" className="flex items-center gap-3 bg-s2 px-3 py-2.5">
                <DangerCircle className="size-4 shrink-0 text-err" aria-hidden="true" />
                <span className="min-w-0 flex-1 text-[13px] leading-5 text-tx2">
                  {describeConnectError(transcriptQuery.error)}
                </span>
                <Button variant="default" size="sm" onClick={() => void transcriptQuery.refetch()}>
                  {m.common_retry()}
                </Button>
              </div>
            ) : null}
            {rows.length === 0 && !hasSubagents && !transcriptQuery.isPending ? (
              <EmptyState
                icon={<ChatSquare className="size-5" />}
                title={m.transcript_empty_title()}
                description={m.transcript_empty_description()}
                className="py-16"
              />
            ) : null}

            {rows.map((row) =>
              row.kind === "tool-group" ? (
                <ToolCallGroup
                  key={row.id}
                  category={row.category}
                  label={row.label}
                  tools={row.tools}
                />
              ) : (
                <AssistantRow
                  key={row.item.id}
                  item={row.item}
                  checkpoint={
                    row.item.kind === "user" ? checkpointByUserItemId.get(row.item.id) : undefined
                  }
                  rewindDisabled={rewindSession.isPending}
                  onRewind={(checkpointId, restoreFiles) => {
                    void rewindSession.mutateAsync({
                      sessionId: session.sessionId,
                      checkpointId,
                      restoreFiles,
                    });
                  }}
                  onFork={(checkpointId, isSideChat) => {
                    setForkDialog({
                      open: true,
                      checkpointId,
                      isSideChat,
                      defaultPrompt: "",
                    });
                  }}
                />
              ),
            )}

            {!hasSubagents ? null : (
              <div className="space-y-2">
                <p className="text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
                  {m.subagent_section_title()}
                </p>
                {subagentTasks.map((task) => (
                  <SubagentTaskCard key={task.taskId} task={task} />
                ))}
              </div>
            )}
          </div>
        </div>

        {!scroll.pinned ? (
          <div className="pointer-events-none absolute right-0 bottom-2 left-0 flex justify-center">
            <Button
              variant="secondary"
              size="sm"
              className="pointer-events-auto shadow-soft"
              onClick={scroll.jumpToLatest}
            >
              <ArrowDown className="size-4" />
              {m.transcript_jump_latest()}
            </Button>
          </div>
        ) : null}
      </div>
      <div className="shrink-0 px-8 pb-5">
        <div className="mx-auto flex w-full max-w-[760px] flex-col gap-3">
          {sessionAsks.map((ask, index) => (
            <AskCard
              key={ask.askId}
              ask={ask}
              providerName={providerName}
              position={index + 1}
              total={sessionAsks.length}
            />
          ))}
          <Composer
            session={session}
            onOpenForkDialog={({ checkpointId, isSideChat, defaultPrompt }) => {
              setForkDialog({
                open: true,
                checkpointId,
                isSideChat,
                defaultPrompt,
              });
            }}
          />
        </div>
      </div>
      <ForkSessionDialog
        open={forkDialog.open}
        onOpenChange={(open) => setForkDialog((prev) => ({ ...prev, open }))}
        session={session}
        providerName={providerName}
        checkpointId={forkDialog.checkpointId}
        isSideChat={forkDialog.isSideChat}
        defaultPrompt={forkDialog.defaultPrompt}
      />
    </div>
  );
}
