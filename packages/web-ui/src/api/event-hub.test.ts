// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import type { Transport } from "@connectrpc/connect";
import { QueryClient } from "@tanstack/react-query";
import { DaemonEventSchema, SessionSchema } from "@soramux/proto-ts";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LOCAL_CLUSTER_ID, setActiveClusterId } from "./cluster-selection";
import { EventHubClient, resetEventHubForTest, type EventHubOptions } from "./event-hub";

class MockBroadcastChannel {
  static readonly peers = new Map<string, Set<MockBroadcastChannel>>();
  readonly #name: string;
  #listener: ((event: MessageEvent<unknown>) => void) | null = null;

  constructor(name: string) {
    this.#name = name;
    const peers = MockBroadcastChannel.peers.get(name) ?? new Set<MockBroadcastChannel>();
    peers.add(this);
    MockBroadcastChannel.peers.set(name, peers);
  }

  set onmessage(listener: ((event: MessageEvent<unknown>) => void) | null) {
    this.#listener = listener;
  }

  postMessage(message: unknown): void {
    for (const peer of MockBroadcastChannel.peers.get(this.#name) ?? []) {
      if (peer !== this) {
        peer.#listener?.({ data: message } as MessageEvent<unknown>);
      }
    }
  }

  close(): void {
    MockBroadcastChannel.peers.get(this.#name)?.delete(this);
  }
}

class MockLocks {
  readonly #waiters: (() => void)[] = [];
  #held = false;
  #failNext = false;

  failNext(): void {
    this.#failNext = true;
  }

  request(name: string, _options: unknown, callback: () => Promise<void>): Promise<void> {
    if (name !== "soramux:event-hub-leader") {
      return Promise.resolve();
    }
    if (this.#failNext) {
      this.#failNext = false;
      return Promise.reject(new Error("locks unavailable"));
    }
    return new Promise((resolve) => {
      const run = () => {
        this.#held = true;
        void callback().finally(() => {
          this.#held = false;
          resolve();
          this.#waiters.shift()?.();
        });
      };
      if (this.#held) {
        this.#waiters.push(run);
      } else {
        run();
      }
    });
  }
}

function queryClient(): QueryClient {
  return new QueryClient({ defaultOptions: { queries: { retry: false } } });
}

function daemonEvent(seq: bigint, sessionId: string) {
  return create(DaemonEventSchema, {
    seq,
    payload: {
      case: "sessionUpserted",
      value: create(SessionSchema, { sessionId, title: sessionId }),
    },
  });
}

function transportWithEvents(events: readonly unknown[], onStream: () => void): Transport {
  return {
    async stream() {
      onStream();
      return {
        stream: true as const,
        method: {},
        header: new Headers(),
        trailer: new Headers(),
        message: (async function* () {
          yield* events;
          await new Promise(() => undefined);
        })(),
      };
    },
    async unary() {
      throw new Error("unexpected unary call");
    },
  } as unknown as Transport;
}

function options(
  events: readonly unknown[],
  onStream: () => void,
  overrides: Partial<EventHubOptions> = {},
): EventHubOptions {
  return {
    queryClient: queryClient(),
    windowId: "window-a",
    token: () => "token-a",
    transportForCluster: () => transportWithEvents(events, onStream),
    ...overrides,
  };
}

beforeEach(() => {
  MockBroadcastChannel.peers.clear();
  vi.stubGlobal("BroadcastChannel", MockBroadcastChannel as unknown as typeof BroadcastChannel);
  vi.stubGlobal("SharedWorker", undefined);
  vi.spyOn(Math, "random").mockReturnValue(0.5);
  setActiveClusterId(LOCAL_CLUSTER_ID);
});

afterEach(() => {
  resetEventHubForTest();
  MockBroadcastChannel.peers.clear();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("EventHubClient fallback leader multiplexing", () => {
  it("runs one WatchEvents stream for two windows and broadcasts encoded events", async () => {
    const locks = new MockLocks();
    const streams: string[] = [];
    const leader = new EventHubClient(
      options(
        [daemonEvent(1n, "s1")],
        () => {
          streams.push("leader");
        },
        {
          locks: locks as unknown as LockManager,
          channelFactory: (name) => new MockBroadcastChannel(name) as unknown as BroadcastChannel,
          windowId: "leader",
        },
      ),
    );
    const follower = new EventHubClient(
      options([], () => undefined, {
        locks: locks as unknown as LockManager,
        channelFactory: (name) => new MockBroadcastChannel(name) as unknown as BroadcastChannel,
        windowId: "follower",
      }),
    );
    const seen: bigint[] = [];
    leader.subscribe(() => undefined);
    follower.subscribe((event) => seen.push(event.seq));

    await vi.waitFor(() => expect(streams).toHaveLength(1));
    await vi.waitFor(() => expect(seen).toEqual([1n]));
    expect(leader.mode).toBe("broadcast-channel");
    expect(follower.mode).toBe("broadcast-channel");

    leader.stop();
    follower.stop();
  });

  it("only delivers events matching a window's session filter", async () => {
    const locks = new MockLocks();
    const leader = new EventHubClient(
      options([daemonEvent(1n, "s1"), daemonEvent(2n, "s2")], () => undefined, {
        locks: locks as unknown as LockManager,
        channelFactory: (name) => new MockBroadcastChannel(name) as unknown as BroadcastChannel,
        windowId: "leader",
      }),
    );
    const follower = new EventHubClient(
      options([], () => undefined, {
        locks: locks as unknown as LockManager,
        channelFactory: (name) => new MockBroadcastChannel(name) as unknown as BroadcastChannel,
        windowId: "follower",
      }),
    );
    const sessions: string[] = [];
    leader.subscribe(() => undefined);
    follower.subscribe(
      (event) => {
        if (event.payload.case === "sessionUpserted") {
          sessions.push(event.payload.value.sessionId);
        }
      },
      { sessionIds: ["s2"] },
    );

    await vi.waitFor(() => expect(sessions).toEqual(["s2"]));
    leader.stop();
    follower.stop();
  });

  it("propagates full resync signals to every window", async () => {
    const locks = new MockLocks();
    const leader = new EventHubClient(
      options([], () => undefined, {
        locks: locks as unknown as LockManager,
        channelFactory: (name) => new MockBroadcastChannel(name) as unknown as BroadcastChannel,
        windowId: "leader",
      }),
    );
    const follower = new EventHubClient(
      options([], () => undefined, {
        locks: locks as unknown as LockManager,
        channelFactory: (name) => new MockBroadcastChannel(name) as unknown as BroadcastChannel,
        windowId: "follower",
      }),
    );
    const resyncs: string[] = [];
    leader.subscribe(
      () => undefined,
      {},
      () => resyncs.push("leader"),
    );
    follower.subscribe(
      () => undefined,
      {},
      () => resyncs.push("follower"),
    );

    leader.requestResync();
    await vi.waitFor(() => expect(resyncs).toEqual(expect.arrayContaining(["leader", "follower"])));
    leader.stop();
    follower.stop();
  });

  it("falls back to a direct stream when both worker and channel APIs are absent", async () => {
    vi.stubGlobal("BroadcastChannel", undefined);
    const seen: bigint[] = [];
    const client = new EventHubClient(
      options([daemonEvent(5n, "s1")], () => undefined, { windowId: "direct" }),
    );
    client.subscribe((event) => seen.push(event.seq));
    await vi.waitFor(() => expect(seen).toEqual([5n]));
    expect(client.mode).toBe("direct");
    client.stop();
  });

  it("restarts one stream on cluster switch through the hub cluster message", async () => {
    const locks = new MockLocks();
    const clusters: string[] = [];
    const client = new EventHubClient(
      options([], () => undefined, {
        locks: locks as unknown as LockManager,
        channelFactory: (name) => new MockBroadcastChannel(name) as unknown as BroadcastChannel,
        windowId: "switcher",
        transportForCluster: (clusterId) => {
          clusters.push(clusterId);
          return transportWithEvents([], () => undefined);
        },
      }),
    );
    client.subscribe(() => undefined);
    await vi.waitFor(() => expect(clusters).toEqual(["local"]));
    client.setCluster("peer-a");
    await vi.waitFor(() => expect(clusters).toEqual(["local", "peer-a"]));
    client.stop();
  });

  it("discovers navigator.locks when no explicit lock manager is injected", async () => {
    const locks = new MockLocks();
    vi.stubGlobal("navigator", { locks });
    const client = new EventHubClient(
      options([daemonEvent(4n, "s1")], () => undefined, {
        locks: undefined,
        channelFactory: (name) => new MockBroadcastChannel(name) as unknown as BroadcastChannel,
        windowId: "auto-lock",
      }),
    );
    const seen: bigint[] = [];
    client.subscribe((event) => seen.push(event.seq));
    await vi.waitFor(() => expect(seen).toEqual([4n]));
    expect(client.mode).toBe("broadcast-channel");
    client.stop();
  });

  it("promotes a follower after the leader closes", async () => {
    const locks = new MockLocks();
    const followerStreams: string[] = [];
    const leader = new EventHubClient(
      options([daemonEvent(7n, "s1")], () => undefined, {
        locks: locks as unknown as LockManager,
        channelFactory: (name) => new MockBroadcastChannel(name) as unknown as BroadcastChannel,
        windowId: "leader",
        transportForCluster: () =>
          ({
            async stream() {
              return {
                stream: true as const,
                method: {},
                header: new Headers(),
                trailer: new Headers(),
                message: (async function* () {
                  yield* [daemonEvent(7n, "s1")];
                  await new Promise(() => undefined);
                })(),
              };
            },
            async unary() {
              throw new Error("unexpected unary call");
            },
          }) as unknown as Transport,
      }),
    );
    const follower = new EventHubClient(
      options([], () => undefined, {
        locks: locks as unknown as LockManager,
        channelFactory: (name) => new MockBroadcastChannel(name) as unknown as BroadcastChannel,
        windowId: "follower",
        transportForCluster: () => {
          followerStreams.push("follower");
          return transportWithEvents([daemonEvent(8n, "s1")], () => undefined);
        },
      }),
    );
    const seen: bigint[] = [];
    leader.subscribe(() => undefined);
    follower.subscribe((event) => seen.push(event.seq));
    await vi.waitFor(() => expect(seen).toEqual([7n]));

    leader.stop();
    await vi.waitFor(() => expect(seen).toEqual([7n, 8n]));
    expect(followerStreams).toHaveLength(1);
    follower.stop();
  });
});
