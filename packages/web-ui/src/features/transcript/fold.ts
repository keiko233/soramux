// SPDX-License-Identifier: AGPL-3.0-or-later

import type {
  ContentBlock,
  PlanEntry,
  SessionUpdate,
  ToolCall,
  ToolCallContent,
  ToolCallUpdate,
} from "@agentclientprotocol/sdk";
import type { AcpUpdate } from "@soramux/proto-ts";

interface MessageTranscriptItem {
  readonly kind: "message" | "thought" | "user";
  readonly id: string;
  readonly messageId: string | undefined;
  readonly text: string;
}

export interface ToolTranscriptItem {
  readonly kind: "tool";
  readonly id: string;
  readonly toolCallId: string;
  readonly title: string;
  readonly toolKind: string | undefined;
  readonly status: string | undefined;
  readonly content: readonly ToolCallContent[];
  readonly locations: readonly string[];
}

interface PlanTranscriptItem {
  readonly kind: "plan";
  readonly id: string;
  readonly entries: readonly PlanEntry[];
}

interface ModeTranscriptItem {
  readonly kind: "mode";
  readonly id: string;
  readonly modeId: string;
}

interface UsageTranscriptItem {
  readonly kind: "usage";
  readonly id: string;
  readonly used: number;
  readonly size: number;
  readonly costUsd: number | undefined;
}

export type TranscriptItem =
  | MessageTranscriptItem
  | ToolTranscriptItem
  | PlanTranscriptItem
  | ModeTranscriptItem
  | UsageTranscriptItem;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/**
 * Parses verbatim ACP `session/update` JSON against the official SDK union.
 * Malformed or unrecognized payloads are ignored rather than crashing the UI.
 */
export function parseSessionUpdate(rawJson: string): SessionUpdate | undefined {
  let value: unknown;
  try {
    value = JSON.parse(rawJson);
  } catch {
    return undefined;
  }
  if (!isRecord(value) || typeof value.sessionUpdate !== "string") {
    return undefined;
  }
  switch (value.sessionUpdate) {
    case "agent_message_chunk":
    case "user_message_chunk":
    case "agent_thought_chunk":
      if (!isRecord(value.content) || typeof value.content.type !== "string") {
        return undefined;
      }
      break;
    case "tool_call":
      if (typeof value.toolCallId !== "string" || typeof value.title !== "string") {
        return undefined;
      }
      break;
    case "tool_call_update":
      if (typeof value.toolCallId !== "string") {
        return undefined;
      }
      break;
    case "plan":
      if (!Array.isArray(value.entries)) {
        return undefined;
      }
      break;
    case "current_mode_update":
      if (typeof value.currentModeId !== "string") {
        return undefined;
      }
      break;
    case "usage_update":
      if (typeof value.used !== "number" || typeof value.size !== "number") {
        return undefined;
      }
      break;
    default:
      return undefined;
  }
  return value as unknown as SessionUpdate;
}

function contentText(content: ContentBlock): string {
  switch (content.type) {
    case "text":
      return content.text;
    case "image":
      return "[image]";
    case "audio":
      return "[audio]";
    case "resource_link":
      return `[${content.name}](${content.uri})`;
    case "resource":
      return "[resource]";
    default:
      return "[content]";
  }
}

function toolText(content: readonly ToolCallContent[]): string {
  return content
    .map((item) => {
      if (item.type === "content") {
        return contentText(item.content);
      }
      if (item.type === "diff") {
        return `${item.path} (diff)`;
      }
      if (item.type === "terminal") {
        return `[terminal ${item.terminalId}]`;
      }
      return "[session]";
    })
    .join("\n");
}

function toolItem(update: ToolCall | ToolCallUpdate, id: string): ToolTranscriptItem {
  return {
    kind: "tool",
    id,
    toolCallId: update.toolCallId,
    title: update.title ?? "Tool call",
    toolKind: update.kind ?? undefined,
    status: update.status ?? undefined,
    content: update.content ?? [],
    locations: (update.locations ?? []).map((location) => location.path),
  };
}

function applyToolUpdate(
  item: ToolTranscriptItem,
  update: ToolCallUpdate | ToolCall,
): ToolTranscriptItem {
  return {
    ...item,
    title: update.title ?? item.title,
    toolKind: update.kind ?? item.toolKind,
    status: update.status ?? item.status,
    content: update.content ?? item.content,
    locations:
      update.locations === undefined || update.locations === null
        ? item.locations
        : update.locations.map((location) => location.path),
  };
}

/**
 * Turns raw `AcpUpdate` rows into render items:
 * - consecutive message/thought chunks coalesce,
 * - `tool_call_update` folds onto its `tool_call` by `toolCallId`,
 * - plan/mode/usage updates replace the prior item of the same kind.
 */
export function foldTranscript(updates: readonly AcpUpdate[]): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  const toolIndexes = new Map<string, number>();

  for (const update of updates) {
    const parsed = parseSessionUpdate(update.updateJson);
    if (parsed === undefined) {
      continue;
    }
    const id = `u${update.index.toString()}`;

    switch (parsed.sessionUpdate) {
      case "agent_message_chunk":
      case "user_message_chunk":
      case "agent_thought_chunk": {
        const kind =
          parsed.sessionUpdate === "agent_thought_chunk"
            ? "thought"
            : parsed.sessionUpdate === "user_message_chunk"
              ? "user"
              : "message";
        const text = contentText(parsed.content);
        const last = items.at(-1);
        if (last?.kind === kind && last.messageId === parsed.messageId) {
          items[items.length - 1] = { ...last, text: last.text + text };
        } else {
          items.push({ kind, id, messageId: parsed.messageId ?? undefined, text });
        }
        break;
      }
      case "tool_call":
      case "tool_call_update": {
        const existingIndex = toolIndexes.get(parsed.toolCallId);
        if (existingIndex === undefined) {
          const index = items.length;
          items.push(toolItem(parsed, id));
          toolIndexes.set(parsed.toolCallId, index);
        } else {
          const existing = items[existingIndex];
          if (existing?.kind === "tool") {
            items[existingIndex] = applyToolUpdate(existing, parsed);
          }
        }
        break;
      }
      case "plan": {
        const planItem: PlanTranscriptItem = {
          kind: "plan",
          id,
          entries: parsed.entries,
        };
        const last = items.at(-1);
        if (last?.kind === "plan") {
          items[items.length - 1] = planItem;
        } else {
          items.push(planItem);
        }
        break;
      }
      case "current_mode_update": {
        const modeItem: ModeTranscriptItem = {
          kind: "mode",
          id,
          modeId: parsed.currentModeId,
        };
        const last = items.at(-1);
        if (last?.kind === "mode") {
          items[items.length - 1] = modeItem;
        } else {
          items.push(modeItem);
        }
        break;
      }
      case "usage_update": {
        const usageItem: UsageTranscriptItem = {
          kind: "usage",
          id,
          used: parsed.used,
          size: parsed.size,
          costUsd: parsed.cost?.amount ?? undefined,
        };
        const last = items.at(-1);
        if (last?.kind === "usage") {
          items[items.length - 1] = usageItem;
        } else {
          items.push(usageItem);
        }
        break;
      }
      default:
        break;
    }
  }

  return items;
}

export function toolItemText(item: ToolTranscriptItem): string {
  return toolText(item.content);
}
