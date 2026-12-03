// SPDX-License-Identifier: AGPL-3.0-or-later

import type {
  ContentBlock,
  PlanEntry,
  SessionUpdate,
  ToolCall,
  ToolCallContent,
  ToolCallUpdate,
} from "@agentclientprotocol/sdk";
import { findLast } from "../../platform/find-last";
import type { AcpUpdate } from "@soramux/proto-ts";
import { m } from "../../paraglide/messages.js";

interface MessageTranscriptItem {
  readonly kind: "message" | "thought" | "user";
  readonly id: string;
  readonly messageId: string | undefined;
  readonly text: string;
  readonly attachments: readonly TranscriptAttachment[];
}

export interface TranscriptAttachment {
  readonly kind: "attachment" | "workspace";
  readonly id: string;
  readonly uri: string;
  readonly name: string;
  readonly mimeType: string | undefined;
  readonly sizeBytes: number | undefined;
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
      return m.transcript_image_fallback();
    case "audio":
      return m.transcript_audio_fallback();
    case "resource_link":
      return `[${content.name}](${content.uri})`;
    case "resource":
      return m.transcript_resource_fallback();
    default:
      return m.transcript_content_fallback();
  }
}

function transcriptAttachment(content: ContentBlock): TranscriptAttachment | undefined {
  if (content.type !== "resource_link") {
    return undefined;
  }
  if (content.uri.startsWith("soramux-attachment://")) {
    return {
      kind: "attachment",
      id: content.uri.slice("soramux-attachment://".length),
      uri: content.uri,
      name: content.name,
      mimeType: content.mimeType ?? undefined,
      sizeBytes: content.size ?? undefined,
    };
  }
  if (content.uri.startsWith("soramux-workspace://")) {
    return {
      kind: "workspace",
      id: content.uri.slice("soramux-workspace://".length),
      uri: content.uri,
      name: content.name,
      mimeType: content.mimeType ?? undefined,
      sizeBytes: content.size ?? undefined,
    };
  }
  return undefined;
}

function toolItem(update: ToolCall | ToolCallUpdate, id: string): ToolTranscriptItem {
  return {
    kind: "tool",
    id,
    toolCallId: update.toolCallId,
    title: update.title ?? m.transcript_tool_call_fallback(),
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
        const attachment = transcriptAttachment(parsed.content);
        const text = attachment === undefined ? contentText(parsed.content) : "";
        if (attachment !== undefined) {
          const existing = findLast(
            items,
            (item): item is MessageTranscriptItem =>
              item.kind === "user" && item.messageId === parsed.messageId,
          );
          if (existing !== undefined) {
            const index = items.lastIndexOf(existing);
            items[index] = {
              ...existing,
              attachments: [...existing.attachments, attachment],
            };
            break;
          }
        }
        const last = items.at(-1);
        if (last?.kind === kind && last.messageId === parsed.messageId) {
          items[items.length - 1] = {
            ...last,
            text: last.text + text,
            attachments:
              attachment === undefined ? last.attachments : [...last.attachments, attachment],
          };
        } else {
          items.push({
            kind,
            id,
            messageId: parsed.messageId ?? undefined,
            text,
            attachments: attachment === undefined ? [] : [attachment],
          });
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
