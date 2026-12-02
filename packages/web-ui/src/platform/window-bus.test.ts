// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { WindowBus, type ChannelLike } from "./window-bus";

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

  it("ignores malformed messages", () => {
    const peers = new Set<MockChannel>();
    const sender = new MockChannel(peers);
    const receiver = new WindowBus(() => new MockChannel(peers), "receiver");
    const listener = vi.fn();
    receiver.subscribe(listener);

    sender.postMessage({ type: "unknown", sourceId: "x" });
    sender.postMessage({ type: "cluster:changed" });
    sender.postMessage(null);

    expect(listener).not.toHaveBeenCalled();
    receiver.close();
    sender.close();
  });
});
