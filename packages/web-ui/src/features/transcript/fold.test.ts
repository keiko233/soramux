// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import { AcpUpdateSchema, type AcpUpdate } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import { foldTranscript, parseSessionUpdate } from "./fold";

function update(index: number, value: unknown): AcpUpdate {
  return create(AcpUpdateSchema, {
    sessionId: "session-1",
    index: BigInt(index),
    kind: "",
    updateJson: typeof value === "string" ? value : JSON.stringify(value),
    acpProtocolVersion: 1,
    unixMs: BigInt(index),
  });
}

describe("parseSessionUpdate", () => {
  it("returns undefined for malformed JSON and unknown updates", () => {
    expect(parseSessionUpdate("{not json")).toBeUndefined();
    expect(parseSessionUpdate(JSON.stringify({ sessionUpdate: "mystery" }))).toBeUndefined();
  });

  it("parses an agent message chunk", () => {
    const parsed = parseSessionUpdate(
      JSON.stringify({
        sessionUpdate: "agent_message_chunk",
        content: { type: "text", text: "hello" },
      }),
    );
    expect(parsed?.sessionUpdate).toBe("agent_message_chunk");
  });
});

describe("foldTranscript", () => {
  it("coalesces consecutive message chunks and thought chunks separately", () => {
    const items = foldTranscript([
      update(1, {
        sessionUpdate: "agent_message_chunk",
        messageId: "m1",
        content: { type: "text", text: "Hello " },
      }),
      update(2, {
        sessionUpdate: "agent_message_chunk",
        messageId: "m1",
        content: { type: "text", text: "world" },
      }),
      update(3, {
        sessionUpdate: "agent_thought_chunk",
        content: { type: "text", text: "Thinking" },
      }),
    ]);
    expect(items).toHaveLength(2);
    expect(items[0]).toMatchObject({ kind: "message", text: "Hello world" });
    expect(items[1]).toMatchObject({ kind: "thought", text: "Thinking" });
  });

  it("folds tool_call_update onto tool_call by toolCallId", () => {
    const items = foldTranscript([
      update(1, {
        sessionUpdate: "tool_call",
        toolCallId: "tool-1",
        title: "Read file",
        kind: "read",
        status: "pending",
        content: [],
      }),
      update(2, {
        sessionUpdate: "tool_call_update",
        toolCallId: "tool-1",
        title: "Read README.md",
        status: "completed",
      }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({
      kind: "tool",
      toolCallId: "tool-1",
      title: "Read README.md",
      status: "completed",
    });
  });

  it("starts a new message when a chunk omits the previous message id", () => {
    const items = foldTranscript([
      update(1, {
        sessionUpdate: "agent_message_chunk",
        messageId: "m1",
        content: { type: "text", text: "First" },
      }),
      update(2, {
        sessionUpdate: "agent_message_chunk",
        content: { type: "text", text: "Second" },
      }),
    ]);
    expect(items).toHaveLength(2);
    expect(items[0]).toMatchObject({ kind: "message", messageId: "m1", text: "First" });
    expect(items[1]).toMatchObject({ kind: "message", messageId: undefined, text: "Second" });
  });

  it("renders user_message_chunk as a right-aligned user item", () => {
    const items = foldTranscript([
      update(1, {
        sessionUpdate: "user_message_chunk",
        messageId: "u1",
        content: { type: "text", text: "Build the thing" },
      }),
      update(2, {
        sessionUpdate: "agent_message_chunk",
        messageId: "a1",
        content: { type: "text", text: "On it" },
      }),
    ]);
    expect(items).toHaveLength(2);
    expect(items[0]).toMatchObject({ kind: "user", text: "Build the thing" });
    expect(items[1]).toMatchObject({ kind: "message", text: "On it" });
  });

  it("collects soramux attachment and workspace resource links onto the user item", () => {
    const id = "att_0199c0de-0000-7000-8000-000000000001";
    const items = foldTranscript([
      update(1, {
        sessionUpdate: "user_message_chunk",
        messageId: "u1",
        content: { type: "text", text: "Inspect these" },
      }),
      update(2, {
        sessionUpdate: "user_message_chunk",
        messageId: "u1",
        content: {
          type: "resource_link",
          uri: `soramux-attachment://${id}`,
          name: "screen.png",
          mimeType: "image/png",
          size: 2048,
        },
      }),
      update(3, {
        sessionUpdate: "user_message_chunk",
        messageId: "u1",
        content: {
          type: "resource_link",
          uri: "soramux-workspace://src/main.rs",
          name: "main.rs",
        },
      }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({
      kind: "user",
      text: "Inspect these",
      attachments: [
        {
          kind: "attachment",
          id,
          uri: `soramux-attachment://${id}`,
          name: "screen.png",
          mimeType: "image/png",
          sizeBytes: 2048,
        },
        {
          kind: "workspace",
          id: "src/main.rs",
          uri: "soramux-workspace://src/main.rs",
          name: "main.rs",
        },
      ],
    });
  });

  it("creates an attachment-only user item when the daemon sent no text chunk", () => {
    const id = "att_0199c0de-0000-7000-8000-000000000002";
    const items = foldTranscript([
      update(1, {
        sessionUpdate: "user_message_chunk",
        messageId: "u2",
        content: {
          type: "resource_link",
          uri: `soramux-attachment://${id}`,
          name: "spec.pdf",
          mimeType: "application/pdf",
        },
      }),
    ]);
    expect(items[0]).toMatchObject({
      kind: "user",
      text: "",
      attachments: [{ kind: "attachment", id, name: "spec.pdf" }],
    });
  });

  it("handles a tool_call_update arriving before its tool_call", () => {
    const items = foldTranscript([
      update(1, {
        sessionUpdate: "tool_call_update",
        toolCallId: "tool-1",
        status: "in_progress",
      }),
      update(2, {
        sessionUpdate: "tool_call",
        toolCallId: "tool-1",
        title: "Search",
        kind: "search",
        status: "pending",
      }),
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({ kind: "tool", title: "Search", status: "pending" });
  });

  it("replaces the latest plan and usage items", () => {
    const items = foldTranscript([
      update(1, {
        sessionUpdate: "plan",
        entries: [{ content: "First", priority: "high", status: "pending" }],
      }),
      update(2, {
        sessionUpdate: "plan",
        entries: [{ content: "First", priority: "high", status: "completed" }],
      }),
      update(3, {
        sessionUpdate: "usage_update",
        used: 100,
        size: 1000,
        cost: { amount: 0.25, currency: "USD" },
      }),
      update(4, { sessionUpdate: "usage_update", used: 200, size: 1000 }),
    ]);
    expect(items).toHaveLength(2);
    expect(items[0]).toMatchObject({
      kind: "plan",
      entries: [{ content: "First", status: "completed" }],
    });
    expect(items[1]).toMatchObject({ kind: "usage", used: 200, costUsd: undefined });
  });

  it("ignores malformed JSON without throwing", () => {
    expect(foldTranscript([update(1, "{broken"), update(2, "")])).toEqual([]);
  });
});
