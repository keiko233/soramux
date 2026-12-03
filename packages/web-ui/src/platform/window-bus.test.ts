// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import {
  isDirectedWindowMessage,
  isWindowBusEnvelope,
  postToParentWindow,
  WindowBus,
  type ChannelLike,
} from "./window-bus";

class MockChannel implements ChannelLike {
  onmessage: ((event: MessageEvent<unknown>) => unknown) | null = null;
  readonly #peers: Set<MockChannel>;

  constructor(peers: Set<MockChannel>) {
    this.#peers = peers;
    peers.add(this);
  }

  postMessage(message: unknown): void {
    for (const peer of this.#peers) {
      if (peer !== this) {
        peer.onmessage?.({ data: message } as MessageEvent<unknown>);
      }
    }
  }

  close(): void {
    this.#peers.delete(this);
  }
}

describe("WindowBus", () => {
  it("delivers typed messages between windows and ignores self-echoes", () => {
    const peers = new Set<MockChannel>();
    const mainBus = new WindowBus(() => new MockChannel(peers), "main-win");
    const settingsBus = new WindowBus(() => new MockChannel(peers), "settings-win");

    const mainListener = vi.fn();
    const settingsListener = vi.fn();
    mainBus.subscribe(mainListener);
    settingsBus.subscribe(settingsListener);

    settingsBus.publish({
      type: "cluster:changed",
      clusterId: "peer-east",
      sourceId: settingsBus.sourceId,
    });

    expect(mainListener).toHaveBeenCalledTimes(1);
    expect(mainListener).toHaveBeenCalledWith({
      type: "cluster:changed",
      clusterId: "peer-east",
      sourceId: "settings-win",
    });
    expect(settingsListener).not.toHaveBeenCalled();

    mainBus.close();
    settingsBus.close();
  });

  it("delivers inspector:send-prompt and inspector window:close messages", () => {
    const peers = new Set<MockChannel>();
    const mainBus = new WindowBus(() => new MockChannel(peers), "main-win");
    const inspectorBus = new WindowBus(() => new MockChannel(peers), "inspector-win");

    const mainListener = vi.fn();
    mainBus.subscribe(mainListener);

    inspectorBus.publish({
      type: "inspector:send-prompt",
      sessionId: "sess-1",
      text: "Commit the current changes",
      clusterId: "local",
      sourceId: inspectorBus.sourceId,
    });
    inspectorBus.publish({
      type: "window:close",
      kind: "inspector",
      sourceId: inspectorBus.sourceId,
    });

    expect(mainListener).toHaveBeenCalledTimes(2);
    expect(mainListener).toHaveBeenNthCalledWith(1, {
      type: "inspector:send-prompt",
      sessionId: "sess-1",
      text: "Commit the current changes",
      clusterId: "local",
      sourceId: "inspector-win",
    });
    expect(mainListener).toHaveBeenNthCalledWith(2, {
      type: "window:close",
      kind: "inspector",
      sourceId: "inspector-win",
    });

    mainBus.close();
    inspectorBus.close();
  });

  it("validates postMessage envelopes and ignores self-echoes in receiveExternal", () => {
    const peers = new Set<MockChannel>();
    const mainBus = new WindowBus(() => new MockChannel(peers), "main-win");
    const listener = vi.fn();
    mainBus.subscribe(listener);

    const validEnvelope = {
      tag: "soramux:window-bus-envelope",
      message: {
        type: "inspector:send-prompt",
        sessionId: "sess-9",
        text: "Open a pull request",
        clusterId: "local",
        sourceId: "inspector-win",
      },
    };
    expect(isWindowBusEnvelope(validEnvelope)).toBe(true);
    expect(
      isWindowBusEnvelope({
        tag: "soramux:window-bus-envelope",
        message: { type: "inspector:send-prompt", sessionId: "", text: "x", clusterId: "local" },
      }),
    ).toBe(false);
    expect(
      isWindowBusEnvelope({
        tag: "soramux:window-bus-envelope",
        message: { type: "session:open", sessionId: "sess-9", clusterId: "local", sourceId: "s" },
      }),
    ).toBe(true);
    expect(
      isWindowBusEnvelope({
        tag: "soramux:window-bus-envelope",
        message: { type: "session:open", sessionId: "", clusterId: "local", sourceId: "s" },
      }),
    ).toBe(false);

    if (isWindowBusEnvelope(validEnvelope)) {
      mainBus.receiveExternal(validEnvelope.message);
    }
    mainBus.receiveExternal({
      type: "window:close",
      kind: "inspector",
      sourceId: "main-win",
    });

    expect(listener).toHaveBeenCalledTimes(1);
    mainBus.close();
  });

  it("ignores malformed messages", () => {
    const peers = new Set<MockChannel>();
    const sender = new MockChannel(peers);
    const receiver = new WindowBus(() => new MockChannel(peers), "receiver");
    const listener = vi.fn();
    receiver.subscribe(listener);

    sender.postMessage({ type: "unknown", sourceId: "x" });
    sender.postMessage({ type: "cluster:changed" });
    sender.postMessage({
      type: "inspector:send-prompt",
      sessionId: "",
      text: "hi",
      clusterId: "local",
      sourceId: "x",
    });
    sender.postMessage({
      type: "inspector:send-prompt",
      sessionId: "s1",
      text: "",
      clusterId: "local",
      sourceId: "x",
    });
    sender.postMessage({ type: "window:close", kind: "unknown", sourceId: "x" });
    sender.postMessage({ type: "locale:changed", locale: "", sourceId: "x" });
    sender.postMessage(null);

    expect(listener).not.toHaveBeenCalled();
    receiver.close();
    sender.close();
  });

  it("delivers locale:changed messages between windows", () => {
    const peers = new Set<MockChannel>();
    const mainBus = new WindowBus(() => new MockChannel(peers), "main-win");
    const settingsBus = new WindowBus(() => new MockChannel(peers), "settings-win");

    const mainListener = vi.fn();
    mainBus.subscribe(mainListener);

    settingsBus.publish({
      type: "locale:changed",
      locale: "zh",
      sourceId: settingsBus.sourceId,
    });

    expect(mainListener).toHaveBeenCalledTimes(1);
    expect(mainListener).toHaveBeenCalledWith({
      type: "locale:changed",
      locale: "zh",
      sourceId: "settings-win",
    });

    mainBus.close();
    settingsBus.close();
  });
});

describe("directed window messages", () => {
  const prompt = {
    type: "inspector:send-prompt",
    sessionId: "s1",
    text: "Commit the changes",
    clusterId: "c1",
    sourceId: "inspector-1",
  } as const;

  it("classifies inspector prompts as directed, not broadcast", () => {
    expect(isDirectedWindowMessage(prompt)).toBe(true);
    expect(
      isDirectedWindowMessage({ type: "cluster:changed", clusterId: "c1", sourceId: "x" }),
    ).toBe(false);
  });

  it("refuses to post when there is no embedding parent window", () => {
    expect(postToParentWindow(prompt)).toBe(false);
  });
});
