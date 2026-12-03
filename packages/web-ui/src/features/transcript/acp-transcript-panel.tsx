// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  AgentProvider,
  AskKind,
  PermissionOptionKind,
  SessionStatus,
  type AskOption,
  type AskRequest,
  type Session,
} from "@soramux/proto-ts";
import ArrowDown from "~icons/solar/arrow-down-linear";
import ChevronRight from "~icons/solar/alt-arrow-right-linear";
import CornerDownLeft from "~icons/solar/arrow-left-down-linear";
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
            className="rounded border border-border bg-card px-1 py-px font-mono text-[0.92em] text-foreground"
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
            className="my-2 overflow-x-auto rounded-lg border border-border bg-card p-3 font-mono text-[12px] leading-relaxed text-foreground/85"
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
    <div className="space-y-2.5 text-[14px] leading-[1.7] text-foreground/90">
      {paragraphs.map((paragraph, index) => {
        const heading = /^(#{1,3})\s+(.+)$/.exec(paragraph);
        if (heading !== null) {
          return (
            <p key={index} className="font-medium text-foreground">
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
    <div className="overflow-hidden rounded-lg border border-border bg-card">
      <div className="flex items-center gap-2 border-b border-border px-3 py-1.5 text-[12px]">
        <span className="min-w-0 flex-1 truncate font-mono text-muted-foreground">
          {summary.path}
        </span>
        <span className="text-diff-added">+{summary.additions}</span>
        <span className="text-diff-removed">−{summary.removals}</span>
      </div>
      <div className="max-h-72 overflow-auto py-1.5 font-mono text-[12px] leading-[1.65]">
        {summary.lines.map((line, index) => (
          <div
            key={`${line.kind}-${index}`}
            className={cn(
              "flex min-h-5 gap-2 px-3",
              line.kind === "add" && "bg-diff-added-bg/70 text-diff-added",
              line.kind === "remove" && "bg-diff-removed-bg/70 text-diff-removed",
              line.kind === "context" && "text-muted-foreground",
            )}
          >
            <span className="w-2 shrink-0 select-none opacity-80" aria-hidden="true">
              {line.kind === "add" ? "+" : line.kind === "remove" ? "−" : " "}
            </span>
            <span className="whitespace-pre-wrap break-all">{line.text || " "}</span>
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
  const [open, setOpen] = useState(category === "edit");
  const diffCount = tools.reduce((count, tool) => count + diffCards(tool.content).length, 0);
  return (
    <div className="overflow-hidden rounded-[10px] border border-border">
      <button
        type="button"
        className="flex h-7 w-full items-center gap-2 px-3 text-left text-xs text-muted-foreground transition-colors hover:bg-muted/60 hover:text-foreground"
        aria-expanded={open}
        onClick={() => setOpen((current) => !current)}
      >
        <ChevronRight
          className={cn("size-3.5 shrink-0 transition-transform", open && "rotate-90")}
        />
        <span className="flex-1">{label}</span>
        {diffCount > 0 ? (
          <span className="text-[11px] text-muted-foreground/70">
            {diffCount === 1
              ? m.inspector_diff_count_one({ count: diffCount })
              : m.inspector_diff_count_other({ count: diffCount })}
          </span>
        ) : null}
      </button>
      {open ? (
        <div className="space-y-2 border-t border-border px-3 py-2">
          {tools.map((tool) => {
            const subtitle = toolSubtitle(tool);
            const diffs = diffCards(tool.content);
            return (
              <div key={tool.toolCallId} className="space-y-2">
                <div className="flex items-start gap-2 font-mono text-[12px] text-muted-foreground">
                  <span className="w-[54px] shrink-0 text-[11px] text-muted-foreground/70">
                    {tool.toolKind ?? m.inspector_tool_kind_fallback()}
                  </span>
                  <span className="min-w-0 flex-1 break-words">
                    <span className="text-foreground/80">{tool.title}</span>
                    {subtitle === undefined ? null : (
                      <span className="block truncate text-muted-foreground/60">{subtitle}</span>
                    )}
                  </span>
                  {tool.status === "failed" ? (
                    <span className="text-[11px] text-destructive">{m.common_failed()}</span>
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

function PlanItem({ item }: { readonly item: Extract<TranscriptItem, { kind: "plan" }> }) {
  return (
    <div className="space-y-1.5 border-l-2 border-border pl-3 text-xs">
      <p className="text-[10px] font-medium uppercase tracking-wide text-muted-foreground/70">
        {m.transcript_plan()}
      </p>
      <ul className="space-y-1">
        {item.entries.map((entry, index) => (
          <li
            key={`${entry.content}-${index}`}
            className="flex items-start gap-2 text-muted-foreground"
          >
            <span
              className={cn(
                "mt-1 inline-block size-1.5 shrink-0 rounded-full",
                entry.status === "completed"
                  ? "bg-success"
                  : entry.status === "in_progress"
                    ? "bg-warning"
                    : "bg-muted-foreground/40",
              )}
            />
            <span className={cn(entry.status === "completed" && "line-through opacity-60")}>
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
    <div className="space-y-1 text-[10px] text-muted-foreground">
      <div className="flex items-center justify-between">
        <span>{m.transcript_context()}</span>
        <span>
          {m.transcript_tokens({
            used: item.used.toLocaleString(getActiveLocale()),
            size: item.size.toLocaleString(getActiveLocale()),
          })}
          {item.costUsd !== undefined ? ` · $${item.costUsd.toFixed(4)}` : ""}
        </span>
      </div>
      <div className="h-1 overflow-hidden rounded-full bg-muted">
        <div className="h-full rounded-full bg-primary" style={{ width: `${usedPercent}%` }} />
      </div>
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
  const allow =
    option.permissionKind === PermissionOptionKind.ALLOW_ONCE ||
    option.permissionKind === PermissionOptionKind.ALLOW_ALWAYS;
  const always = option.permissionKind === PermissionOptionKind.ALLOW_ALWAYS;
  return (
    <Button
      variant={allow && !always ? "default" : allow ? "outline" : "ghost"}
      size="sm"
      disabled={disabled}
      onClick={onSelect}
    >
      {option.label}
    </Button>
  );
}

function AskCard({ ask }: { readonly ask: AskRequest }) {
  const resolveAsk = useResolveAsk();
  const [answer, setAnswer] = useState("");
  const busy = resolveAsk.isPending;

  const resolve = async (request: { selectedOptionId?: string; answer?: string }) => {
    try {
      await resolveAsk.mutateAsync({
        askId: ask.askId,
        selectedOptionId: request.selectedOptionId ?? "",
        answer: request.answer ?? "",
        resolvedByClient: "web-ui",
      });
    } catch {
      // The mutation error is rendered below.
    }
  };

  return (
    <section
      aria-label={m.transcript_permission_request()}
      className="flex flex-col gap-3 rounded-xl border border-warning/40 bg-warning/5 p-3.5"
    >
      <div className="flex items-start gap-2.5">
        <Shield className="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
        <div className="min-w-0 flex-1 space-y-1.5">
          <p className="text-sm font-medium text-foreground">
            {ask.question || m.transcript_approval_needed()}
          </p>
          {ask.acpToolCallJson.length > 0 ? (
            <p className="truncate font-mono text-[11px] text-muted-foreground">
              {toolCallTitle(ask.acpToolCallJson)}
            </p>
          ) : null}
        </div>
      </div>

      {ask.options.length > 0 ? (
        <div className="flex flex-wrap gap-2">
          {ask.options.map((option) => (
            <PermissionButton
              key={option.optionId}
              option={option}
              disabled={busy}
              onSelect={() => void resolve({ selectedOptionId: option.optionId })}
            />
          ))}
        </div>
      ) : ask.suggestedOptions.length > 0 ? (
        <div className="flex flex-wrap gap-2">
          {ask.suggestedOptions.map((option) => (
            <Button
              key={option}
              variant="outline"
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
          className="flex gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            if (answer.trim().length > 0) {
              void resolve({ answer: answer.trim() });
            }
          }}
        >
          <input
            aria-label={m.transcript_answer_aria()}
            className="h-8 min-w-0 flex-1 rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/40"
            placeholder={
              ask.kind === AskKind.ELICITATION
                ? m.transcript_answer_json_placeholder()
                : m.transcript_answer_placeholder()
            }
            value={answer}
            onChange={(event) => setAnswer(event.target.value)}
          />
          <Button type="submit" size="sm" disabled={busy || answer.trim().length === 0}>
            {m.transcript_answer()}
          </Button>
        </form>
      )}

      {resolveAsk.error ? (
        <p className="text-[11px] text-destructive">{describeConnectError(resolveAsk.error)}</p>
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

function AssistantRow({ item }: { readonly item: TranscriptItem }) {
  switch (item.kind) {
    case "user":
      return (
        <div className="flex flex-col items-end gap-1.5">
          <TranscriptAttachmentStrip attachments={item.attachments} />
          {item.text.length === 0 ? null : (
            <div className="max-w-[80%] rounded-2xl bg-secondary px-3.5 py-2.5 text-sm leading-relaxed whitespace-pre-wrap break-words">
              <UserPromptText text={item.text} />
            </div>
          )}
        </div>
      );
    case "message":
      return <AgentProse text={item.text} />;
    case "thought":
      return (
        <p className="border-l-2 border-border pl-2.5 text-xs italic leading-relaxed whitespace-pre-wrap text-muted-foreground/80">
          {item.text}
        </p>
      );
    case "plan":
      return <PlanItem item={item} />;
    case "mode":
      return (
        <p className="text-[10px] text-muted-foreground/70">
          {m.transcript_mode_changed({ mode: item.modeId })}
        </p>
      );
    case "usage":
      return <UsageItem item={item} />;
    case "tool":
      return null;
  }
}

function Composer({ session }: { readonly session: Session }) {
  const sendPrompt = useSendPrompt();
  const cancelPrompt = useCancelPrompt();
  const setMode = useSetSessionMode();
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

  const submit = async () => {
    const text = prompt.trim();
    const attachmentIds = draft.attachmentIdsFor(prompt);
    const resourcePaths = draft.resourcePathsFor(prompt);
    if (
      (text.length === 0 && attachmentIds.length === 0 && resourcePaths.length === 0) ||
      terminal ||
      running ||
      draft.attachments.some((attachment) => attachment.status === "uploading")
    ) {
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

  return (
    <div className="shrink-0 px-6 pb-4">
      <div className="mx-auto w-full max-w-[760px] rounded-2xl border border-border bg-card shadow-[0_1px_2px_rgba(0,0,0,0.4),0_8px_24px_rgba(0,0,0,0.25)]">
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
          labelledBy="session-followup-label"
          sessionId={session.sessionId}
          {...(projectId.length === 0 ? {} : { projectId })}
          placeholder={
            terminal
              ? m.transcript_prompt_stopped()
              : running
                ? m.transcript_prompt_running()
                : m.transcript_prompt_reply()
          }
          className="rounded-2xl"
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
                  size="icon-sm"
                  aria-label={m.transcript_stop_agent()}
                  title={m.transcript_stop_shortcut()}
                  disabled={cancelPrompt.isPending}
                  className="rounded-full"
                  onClick={() => void cancelPrompt.mutateAsync({ sessionId: session.sessionId })}
                >
                  <Square className="size-3.5" />
                </Button>
              ) : (
                <Button
                  size="icon-sm"
                  aria-label={m.transcript_send()}
                  disabled={
                    terminal ||
                    sendPrompt.isPending ||
                    !draft.canSubmit ||
                    draft.attachments.some((attachment) => attachment.status === "uploading")
                  }
                  className="rounded-full"
                  onClick={() => void submit()}
                >
                  <CornerDownLeft className="size-4" />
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
        <p className="mx-auto mt-1.5 max-w-[760px] text-[10px] text-destructive">
          {describeConnectError(sendPrompt.error)}
        </p>
      ) : null}
      {cancelPrompt.error ? (
        <p className="mx-auto mt-1.5 max-w-[760px] text-[10px] text-destructive">
          {describeConnectError(cancelPrompt.error)}
        </p>
      ) : null}
      {setMode.error ? (
        <p className="mx-auto mt-1.5 max-w-[760px] text-[10px] text-destructive">
          {describeConnectError(setMode.error)}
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
  const asks = usePendingAsks();
  const subagents = useSubagents(session.sessionId, true);
  const items = useMemo(
    () => foldTranscript(transcriptQuery.data?.updates ?? []),
    [transcriptQuery.data?.updates],
  );
  const rows = useMemo(() => groupToolCalls(items), [items]);
  const sessionAsks = useMemo(
    () => (asks.data?.asks ?? []).filter((ask) => ask.sessionId === session.sessionId),
    [asks.data?.asks, session.sessionId],
  );
  const subagentTasks = subagents.data?.tasks ?? [];
  const hasSubagents = subagentTasks.length > 0;
  const scroll = useScrollFollow();

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="relative min-h-0 flex-1">
        <div
          ref={scroll.ref}
          onScroll={scroll.onScroll}
          className="h-full overflow-auto px-6 pt-2 pb-6"
        >
          <div className="mx-auto flex w-full max-w-[760px] flex-col gap-5">
            {transcriptQuery.isPending ? (
              <p className="text-xs text-muted-foreground">{m.transcript_loading()}</p>
            ) : null}
            {transcriptQuery.isError ? (
              <p className="text-xs text-destructive">
                {describeConnectError(transcriptQuery.error)}
              </p>
            ) : null}
            {rows.length === 0 &&
            sessionAsks.length === 0 &&
            !hasSubagents &&
            !transcriptQuery.isPending ? (
              <EmptyState
                title={m.transcript_empty_title()}
                description={m.transcript_empty_description()}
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
                <AssistantRow key={row.item.id} item={row.item} />
              ),
            )}

            {!hasSubagents ? null : (
              <div className="space-y-2">
                <p className="text-[10px] font-medium tracking-wide text-muted-foreground">
                  {m.subagent_section_title()}
                </p>
                {subagentTasks.map((task) => (
                  <SubagentTaskCard key={task.taskId} task={task} />
                ))}
              </div>
            )}

            {sessionAsks.map((ask) => (
              <AskCard key={ask.askId} ask={ask} />
            ))}
          </div>
        </div>

        {!scroll.pinned ? (
          <div className="pointer-events-none absolute right-0 bottom-2 left-0 flex justify-center">
            <Button
              variant="secondary"
              size="sm"
              className="pointer-events-auto rounded-full border border-border shadow-lg"
              onClick={scroll.jumpToLatest}
            >
              <ArrowDown className="size-4" />
              {m.transcript_jump_latest()}
            </Button>
          </div>
        ) : null}
      </div>
      <Composer session={session} />
    </div>
  );
}
