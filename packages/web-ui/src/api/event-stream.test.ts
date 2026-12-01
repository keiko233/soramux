// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import type { Transport } from "@connectrpc/connect";
import { QueryClient } from "@tanstack/react-query";
import {
  AcpUpdateSchema,
  AskRequestSchema,
  DaemonEventSchema,
  GetTranscriptResponseSchema,
  ListPendingAsksResponseSchema,
  ListSessionsResponseSchema,
  PromptStopReason,
  QuotaSnapshotSchema,
  SessionSchema,
  SessionStatus,
} from "@soramux/proto-ts";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { LOCAL_CLUSTER_ID, clusterTransportKey, setActiveClusterId } from "./cluster-selection";
import { EventStreamManager, patchQueryCache, shouldApplyEvent } from "./event-stream";

function queryKey(serviceName: string, methodName: string, input: Record<string, unknown> = {}) {
  return [
    "connect-query",
    {
      serviceName,
      methodName,
      input,
      cardinality: "finite",
      transport: clusterTransportKey("local"),
    },
  ];
}

function queryClient(): QueryClient {
  return new QueryClient({ defaultOptions: { queries: { retry: false } } });
}

beforeEach(() => {
  setActiveClusterId(LOCAL_CLUSTER_ID);
});

describe("shouldApplyEvent", () => {
  it("accepts only strictly newer sequences", () => {
    expect(shouldApplyEvent(4n, 5n)).toBe(true);
    expect(shouldApplyEvent(5n, 5n)).toBe(false);
    expect(shouldApplyEvent(5n, 4n)).toBe(false);
  });
});

describe("EventStreamManager", () => {
  it("applies a stream once, deduplicating redelivered seq values", async () => {
    const client = queryClient();
    const key = queryKey("soramux.v1.SessionService", "ListSessions", { includeStopped: true });
    client.setQueryData(
      key,
      create(ListSessionsResponseSchema, {
        sessions: [create(SessionSchema, { sessionId: "s1", title: "before" })],
      }),
    );
    const event = create(DaemonEventSchema, {
      seq: 1n,
      payload: {
        case: "sessionUpserted",
        value: create(SessionSchema, { sessionId: "s1", title: "after" }),
      },
    });
    const transport = {
      async stream() {
        return {
          stream: true as const,
          method: {},
          header: new Headers(),
          trailer: new Headers(),
          message: (async function* () {
            yield event;
            yield event;
          })(),
        };
      },
      async unary() {
        throw new Error("unexpected unary call");
      },
    } as unknown as Transport;
    const manager = new EventStreamManager(transport, client);
    const seen: bigint[] = [];
    manager.subscribe((received) => seen.push(received.seq));
    manager.start();
    await vi.waitFor(() => expect(seen).toHaveLength(1));
    manager.stop();
    expect(manager.lastSeq).toBe(1n);
    expect(client.getQueryData<{ sessions: { title: string }[] }>(key)?.sessions[0]?.title).toBe(
      "after",
    );
  });

  it("reconnects WatchEvents against the newly selected cluster", async () => {
    const client = queryClient();
    const requestedClusters: string[] = [];
    const manager = new EventStreamManager((clusterId) => {
      requestedClusters.push(clusterId);
      return {
        async stream(
          method: unknown,
          _signal: unknown,
          _timeoutMs: unknown,
          _headers: unknown,
          _input: unknown,
        ) {
          return {
            stream: true as const,
            method,
            header: new Headers(),
            trailer: new Headers(),
            message: (async function* () {
              yield* [];
              await new Promise(() => undefined);
            })(),
          };
        },
        async unary() {
          throw new Error("unexpected unary call");
        },
      } as unknown as Transport;
    }, client);
    manager.start();
    await vi.waitFor(() => expect(requestedClusters.length).toBeGreaterThan(0));
    expect(requestedClusters[0]).toBe("local");

    setActiveClusterId("peer-a");
    await vi.waitFor(() => expect(requestedClusters).toContain("peer-a"));
    expect(requestedClusters[requestedClusters.length - 1]).toBe("peer-a");
    expect(manager.lastSeq).toBe(0n);
    manager.stop();
    setActiveClusterId(LOCAL_CLUSTER_ID);
  });
});

describe("patchQueryCache", () => {
  it("upserts a session in list and get-session caches", () => {
    const client = queryClient();
    const listKey = queryKey("soramux.v1.SessionService", "ListSessions", {
      includeStopped: true,
    });
    const getKey = queryKey("soramux.v1.SessionService", "GetSession", { sessionId: "s1" });
    const session = create(SessionSchema, {
      sessionId: "s1",
      title: "old",
      status: SessionStatus.RUNNING,
    });
    client.setQueryData(listKey, create(ListSessionsResponseSchema, { sessions: [session] }));
    client.setQueryData(getKey, session);

    const updated = create(SessionSchema, {
      sessionId: "s1",
      title: "new",
      status: SessionStatus.IDLE,
    });
    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 2n,
        payload: { case: "sessionUpserted", value: updated },
      }),
    );

    expect(
      client.getQueryData<{ sessions: { title: string }[] }>(listKey)?.sessions[0]?.title,
    ).toBe("new");
    expect(client.getQueryData<{ title: string }>(getKey)?.title).toBe("new");
  });

  it("adds and resolves pending asks", () => {
    const client = queryClient();
    const key = queryKey("soramux.v1.CoordinationService", "ListPendingAsks");
    client.setQueryData(key, create(ListPendingAsksResponseSchema, { asks: [] }));
    const ask = create(AskRequestSchema, { askId: "a1", sessionId: "s1", question: "Allow?" });

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 1n,
        payload: { case: "askCreated", value: ask },
      }),
    );
    expect(client.getQueryData<{ asks: { askId: string }[] }>(key)?.asks).toHaveLength(1);

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 2n,
        payload: {
          case: "askResolved",
          value: {
            askId: "a1",
            answer: "",
            resolvedUnixMs: 0n,
            selectedOptionId: "",
            cancelled: false,
          },
        },
      }),
    );
    expect(client.getQueryData<{ asks: unknown[] }>(key)?.asks).toHaveLength(0);
  });

  it("upserts quota snapshots", () => {
    const client = queryClient();
    const key = queryKey("soramux.v1.AccountService", "GetQuotaSnapshots");
    client.setQueryData(key, { snapshots: [] });
    const snapshot = create(QuotaSnapshotSchema, { profileId: "p1", rateLimited: false });
    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 1n,
        payload: { case: "quotaUpdated", value: snapshot },
      }),
    );
    expect(
      client.getQueryData<{ snapshots: { profileId: string }[] }>(key)?.snapshots[0]?.profileId,
    ).toBe("p1");
  });

  it("appends transcript updates once and deduplicates by index", () => {
    const client = queryClient();
    const key = queryKey("soramux.v1.SessionService", "GetTranscript", { sessionId: "s1" });
    client.setQueryData(
      key,
      create(GetTranscriptResponseSchema, { updates: [], nextIndex: 0n, hasMore: false }),
    );
    const update = create(AcpUpdateSchema, {
      sessionId: "s1",
      index: 2n,
      updateJson: '{"sessionUpdate":"agent_message_chunk"}',
    });
    const event = create(DaemonEventSchema, {
      seq: 5n,
      payload: { case: "acpUpdate", value: update },
    });
    patchQueryCache(client, event);
    patchQueryCache(client, event);
    const data = client.getQueryData<{ updates: unknown[]; nextIndex: bigint }>(key);
    expect(data?.updates).toHaveLength(1);
    expect(data?.nextIndex).toBe(2n);
  });

  it("patches session status from turnEnded", () => {
    const client = queryClient();
    const key = queryKey("soramux.v1.SessionService", "ListSessions", { includeStopped: true });
    client.setQueryData(
      key,
      create(ListSessionsResponseSchema, {
        sessions: [create(SessionSchema, { sessionId: "s1", status: SessionStatus.RUNNING })],
      }),
    );
    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 9n,
        unixMs: 42n,
        payload: {
          case: "turnEnded",
          value: {
            sessionId: "s1",
            stopReason: PromptStopReason.CANCELLED,
            errorMessage: "",
            unixMs: 42n,
          },
        },
      }),
    );
    expect(
      client.getQueryData<{ sessions: { status: SessionStatus }[] }>(key)?.sessions[0]?.status,
    ).toBe(SessionStatus.IDLE);
  });
});
