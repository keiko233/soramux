// SPDX-License-Identifier: AGPL-3.0-or-later

import { CornerDownLeft, Square } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { SessionStatus, type Session } from "@soramux/proto-ts";
import { describeConnectError } from "../../api/errors";
import {
  useCancelPrompt,
  useSendPrompt,
  useSetSessionMode,
  useTranscript,
} from "../../api/sessions";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { EmptyState } from "../../components/ui/empty-state";
import { NativeSelect, TextArea } from "../../components/ui/form";
import { cn } from "../../components/ui/cn";
import { foldTranscript, toolItemText, type TranscriptItem } from "./fold";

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

function agentName(acpInitJson: string): string {
  try {
    const value: unknown = JSON.parse(acpInitJson);
    if (typeof value !== "object" || value === null || !("agentInfo" in value)) {
      return "ACP Agent";
    }
    const info = (value as { agentInfo: unknown }).agentInfo;
    if (
      typeof info === "object" &&
      info !== null &&
      "name" in info &&
      typeof (info as { name: unknown }).name === "string"
    ) {
      return (info as { name: string }).name;
    }
  } catch {
    // Fall through to the generic label.
  }
  return "ACP Agent";
}

function ToolItem({ item }: { readonly item: Extract<TranscriptItem, { kind: "tool" }> }) {
  const tone =
    item.status === "completed"
      ? "success"
      : item.status === "failed"
        ? "destructive"
        : item.status === "in_progress"
          ? "secondary"
          : "muted";
  const body = toolItemText(item);
  return (
    <div className="rounded-lg border border-border bg-card/50 p-2.5">
      <div className="flex items-center gap-2">
        <Badge variant={tone}>{item.status ?? "pending"}</Badge>
        <span className="truncate text-xs font-medium text-foreground">{item.title}</span>
        {item.toolKind ? (
          <span className="text-[10px] text-muted-foreground">{item.toolKind}</span>
        ) : null}
      </div>
      {body.length > 0 ? (
        <pre className="mt-1.5 max-h-48 overflow-auto whitespace-pre-wrap font-mono text-[10px] text-muted-foreground">
          {body}
        </pre>
      ) : null}
    </div>
  );
}

function PlanItem({ item }: { readonly item: Extract<TranscriptItem, { kind: "plan" }> }) {
  return (
    <div className="rounded-lg border border-border bg-card/50 p-2.5">
      <p className="mb-1.5 text-[10px] font-semibold uppercase tracking-wide text-muted-foreground">
        Plan
      </p>
      <ul className="space-y-1">
        {item.entries.map((entry, index) => (
          <li key={`${entry.content}-${index}`} className="flex items-start gap-2 text-xs">
            <span
              className={cn(
                "mt-1 inline-block size-2 shrink-0 rounded-full",
                entry.status === "completed"
                  ? "bg-success"
                  : entry.status === "in_progress"
                    ? "bg-warning"
                    : "bg-muted-foreground/40",
              )}
            />
            <span
              className={cn(
                "text-muted-foreground",
                entry.status === "completed" && "line-through opacity-70",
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

function TranscriptRow({ item }: { readonly item: TranscriptItem }) {
  switch (item.kind) {
    case "message":
      return (
        <div className="flex gap-2">
          <span className="mt-0.5 shrink-0 text-[10px] font-semibold uppercase tracking-wide text-muted-foreground">
            Agent
          </span>
          <p className="min-w-0 whitespace-pre-wrap break-words text-sm leading-relaxed text-foreground">
            {item.text}
          </p>
        </div>
      );
    case "thought":
      return (
        <div className="border-l-2 border-border pl-2">
          <span className="text-[10px] font-semibold uppercase tracking-wide text-muted-foreground">
            Thinking
          </span>
          <p className="whitespace-pre-wrap break-words text-xs italic leading-relaxed text-muted-foreground">
            {item.text}
          </p>
        </div>
      );
    case "tool":
      return <ToolItem item={item} />;
    case "plan":
      return <PlanItem item={item} />;
    case "mode":
      return (
        <p className="text-[10px] text-muted-foreground">
          Mode changed to <span className="text-foreground/80">{item.modeId}</span>
        </p>
      );
    case "usage": {
      const usedPercent = item.size > 0 ? Math.min(100, (item.used / item.size) * 100) : 0;
      return (
        <div className="space-y-1">
          <div className="flex items-center justify-between text-[10px] text-muted-foreground">
            <span>Context</span>
            <span>
              {item.used.toLocaleString()} / {item.size.toLocaleString()} tokens
              {item.costUsd !== undefined ? ` · $${item.costUsd.toFixed(4)}` : ""}
            </span>
          </div>
          <div className="h-1 overflow-hidden rounded-full bg-muted">
            <div className="h-full rounded-full bg-primary" style={{ width: `${usedPercent}%` }} />
          </div>
        </div>
      );
    }
  }
}

interface AcpTranscriptPanelProps {
  readonly session: Session;
}

export function AcpTranscriptPanel({ session }: AcpTranscriptPanelProps) {
  const transcriptQuery = useTranscript(session.sessionId);
  const sendPrompt = useSendPrompt();
  const cancelPrompt = useCancelPrompt();
  const setMode = useSetSessionMode();
  const [prompt, setPrompt] = useState("");
  const scrollRef = useRef<HTMLDivElement>(null);
  const modeInfo = useMemo(() => parseModes(session.acpInitJson), [session.acpInitJson]);
  const items = useMemo(
    () => foldTranscript(transcriptQuery.data?.updates ?? []),
    [transcriptQuery.data?.updates],
  );

  useEffect(() => {
    const element = scrollRef.current;
    const lastItem = items.at(-1);
    if (element !== null && lastItem !== undefined) {
      element.scrollTop = element.scrollHeight;
    }
  }, [items]);

  const running = session.status === SessionStatus.RUNNING;
  const submit = async () => {
    const text = prompt.trim();
    if (text.length === 0) {
      return;
    }
    try {
      await sendPrompt.mutateAsync({ sessionId: session.sessionId, text });
      setPrompt("");
    } catch {
      // The mutation error is rendered below.
    }
  };

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border px-3 py-2">
        <div className="flex items-center gap-2">
          <span className="text-xs font-medium text-foreground">
            {agentName(session.acpInitJson)}
          </span>
          {session.currentModeId ? <Badge variant="muted">{session.currentModeId}</Badge> : null}
        </div>
        <div className="flex items-center gap-2">
          {modeInfo.modes.length > 0 ? (
            <NativeSelect
              aria-label="Agent mode"
              className="w-36 py-1"
              value={session.currentModeId || modeInfo.currentModeId || ""}
              disabled={setMode.isPending}
              onChange={(event) => {
                if (event.target.value.length > 0) {
                  void setMode.mutateAsync({
                    sessionId: session.sessionId,
                    modeId: event.target.value,
                  });
                }
              }}
            >
              {modeInfo.modes.map((mode) => (
                <option key={mode.id} value={mode.id}>
                  {mode.name}
                </option>
              ))}
            </NativeSelect>
          ) : null}
          {running ? (
            <Button
              variant="ghost"
              size="sm"
              disabled={cancelPrompt.isPending}
              onClick={() => void cancelPrompt.mutateAsync({ sessionId: session.sessionId })}
            >
              <Square className="size-3" />
              Cancel
            </Button>
          ) : null}
        </div>
      </div>

      <div ref={scrollRef} className="min-h-0 flex-1 space-y-3 overflow-auto p-3">
        {transcriptQuery.isPending ? (
          <p className="text-xs text-muted-foreground">Loading transcript…</p>
        ) : null}
        {transcriptQuery.isError ? (
          <p className="text-xs text-destructive">{describeConnectError(transcriptQuery.error)}</p>
        ) : null}
        {!transcriptQuery.isPending && !transcriptQuery.isError && items.length === 0 ? (
          <EmptyState
            title="No transcript yet"
            description="Send the first prompt to start the ACP conversation."
          />
        ) : null}
        {items.map((item) => (
          <TranscriptRow key={item.id} item={item} />
        ))}
      </div>

      <div className="px-4 pb-4">
        <div className="mx-auto flex w-full max-w-[760px] items-end gap-2">
          <TextArea
            aria-label="Prompt"
            className="min-h-16 rounded-2xl bg-card"
            placeholder={running ? "Agent is working…" : "Send a prompt to the agent…"}
            value={prompt}
            onChange={(event) => setPrompt(event.target.value)}
          />
          <Button
            size="default"
            disabled={running || sendPrompt.isPending || prompt.trim().length === 0}
            onClick={() => void submit()}
          >
            <CornerDownLeft className="size-3.5" />
            Send
          </Button>
        </div>
        {sendPrompt.error ? (
          <p className="mt-1.5 text-[10px] text-destructive">
            {describeConnectError(sendPrompt.error)}
          </p>
        ) : null}
        {setMode.error ? (
          <p className="mt-1.5 text-[10px] text-destructive">
            {describeConnectError(setMode.error)}
          </p>
        ) : null}
      </div>
    </div>
  );
}
