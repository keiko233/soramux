// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import type { Transport } from "@connectrpc/connect";
import { QueryClient } from "@tanstack/react-query";
import {
  AccountAuthState,
  AccountProfileSchema,
  AccountStatusSchema,
  AcpUpdateSchema,
  AdapterInstallEventSchema,
  AgentCapabilitySchema,
  AgentProvider,
  AskRequestSchema,
  AdapterInstallState,
  DaemonEventSchema,
  DelegatedTaskSchema,
  GetTranscriptResponseSchema,
  ListPendingAsksResponseSchema,
  ListAccountsResponseSchema,
  ListSessionsResponseSchema,
  ListWorkspaceLayoutsResponseSchema,
  PromptStopReason,
  QuotaSnapshotSchema,
  SessionSchema,
  SessionStatus,
  TaskWorkState,
  AutomationRunSchema,
  ListAutomationRunsResponseSchema,
  ListCheckpointsResponseSchema,
  ListPreviewEndpointsResponseSchema,
  ListRaceGroupsResponseSchema,
  ListTaskSpecsResponseSchema,
  PreviewEndpointSchema,
  PreviewEndpointUpdatedSchema,
  PromptQueueStateSchema,
  QueuedPromptItemSchema,
  QuotaFailoverTriggeredSchema,
  RaceGroupSchema,
  SessionCheckpointSchema,
  TaskSpecSchema,
  WorkspaceLayoutChangedSchema,
  WorkspaceLayoutPresetSchema,
  type WorkspaceLayoutPreset,
} from "@soramux/proto-ts";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { LOCAL_CLUSTER_ID, clusterTransportKey, setActiveClusterId } from "./cluster-selection";
import { adapterInstallJob } from "./adapter-installs";
import { EventStreamManager, patchQueryCache, shouldApplyEvent } from "./event-stream";

function queryKey(serviceName: string, methodName: string, input: Record<string, unknown> = {}) {
  const serializedInput = Object.fromEntries(
    Object.entries(input).filter(([, value]) => value !== ""),
  );
  return [
    "connect-query",
    {
      serviceName,
      methodName,
      input: serializedInput,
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

describe("accountStatusUpdated", () => {
  it("patches the cached profile status and authReady across list queries", () => {
    const client = queryClient();
    const key = queryKey("soramux.v1.AccountService", "ListAccounts");
    client.setQueryData(
      key,
      create(ListAccountsResponseSchema, {
        accounts: [
          create(AccountProfileSchema, {
            profileId: "profile-1",
            name: "Codex",
            authReady: false,
          }),
        ],
      }),
    );
    const status = create(AccountStatusSchema, {
      profileId: "profile-1",
      authState: AccountAuthState.AUTHENTICATED,
      identityLabel: "user@example.com",
      binaryVersion: "v0.173.0",
      lastCheckedUnixMs: 1234n,
    });
    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 7n,
        payload: { case: "accountStatusUpdated", value: status },
      }),
      "local",
    );
    const cached = client.getQueryData<{
      accounts: {
        authReady: boolean;
        status?: { identityLabel: string; binaryVersion: string };
      }[];
    }>(key);
    expect(cached?.accounts[0]?.authReady).toBe(true);
    expect(cached?.accounts[0]?.status?.identityLabel).toBe("user@example.com");
    expect(cached?.accounts[0]?.status?.binaryVersion).toBe("v0.173.0");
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

  it("patches only quota caches whose profile filter includes the snapshot", () => {
    const client = queryClient();
    const allKey = queryKey("soramux.v1.AccountService", "GetQuotaSnapshots");
    const p1Key = queryKey("soramux.v1.AccountService", "GetQuotaSnapshots", {
      profileIds: ["p1"],
    });
    const p2Key = queryKey("soramux.v1.AccountService", "GetQuotaSnapshots", {
      profileIds: ["p2"],
    });
    client.setQueryData(allKey, { snapshots: [] });
    client.setQueryData(p1Key, { snapshots: [] });
    client.setQueryData(p2Key, { snapshots: [] });

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 2n,
        payload: {
          case: "quotaUpdated",
          value: create(QuotaSnapshotSchema, { profileId: "p1", source: "claude-oauth" }),
        },
      }),
    );

    expect(client.getQueryData<{ snapshots: unknown[] }>(allKey)?.snapshots).toHaveLength(1);
    expect(client.getQueryData<{ snapshots: unknown[] }>(p1Key)?.snapshots).toHaveLength(1);
    expect(client.getQueryData<{ snapshots: unknown[] }>(p2Key)?.snapshots).toHaveLength(0);
  });

  it("upserts delegated tasks in the matching parent subagent cache", () => {
    const client = queryClient();
    const matchingKey = queryKey("soramux.v1.CoordinationService", "ListSubagents", {
      sessionId: "s1",
      includeFinished: true,
    });
    const otherKey = queryKey("soramux.v1.CoordinationService", "ListSubagents", {
      sessionId: "s2",
      includeFinished: true,
    });
    client.setQueryData(matchingKey, { tasks: [] });
    client.setQueryData(otherKey, { tasks: [] });

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 3n,
        payload: {
          case: "delegatedTaskUpdated",
          value: create(DelegatedTaskSchema, {
            taskId: "t1",
            parentSessionId: "s1",
            childSessionId: "c1",
            workState: TaskWorkState.WORKING,
          }),
        },
      }),
    );
    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 4n,
        payload: {
          case: "delegatedTaskUpdated",
          value: create(DelegatedTaskSchema, {
            taskId: "t1",
            parentSessionId: "s1",
            childSessionId: "c1",
            workState: TaskWorkState.RESULT_AVAILABLE,
            summary: "done",
          }),
        },
      }),
    );

    const tasks = client.getQueryData<{ tasks: { taskId: string; summary: string }[] }>(
      matchingKey,
    )?.tasks;
    expect(tasks).toHaveLength(1);
    expect(tasks?.[0]?.summary).toBe("done");
    expect(client.getQueryData<{ tasks: unknown[] }>(otherKey)?.tasks).toHaveLength(0);
  });

  it("removes terminal delegated tasks from unfiltered subagent caches", () => {
    const client = queryClient();
    const key = queryKey("soramux.v1.CoordinationService", "ListSubagents", {
      sessionId: "s1",
      includeFinished: false,
    });
    client.setQueryData(key, {
      tasks: [{ taskId: "t1", parentSessionId: "s1", workState: TaskWorkState.WORKING }],
    });

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 5n,
        payload: {
          case: "delegatedTaskUpdated",
          value: create(DelegatedTaskSchema, {
            taskId: "t1",
            parentSessionId: "s1",
            workState: TaskWorkState.FAILED,
          }),
        },
      }),
    );

    expect(client.getQueryData<{ tasks: unknown[] }>(key)?.tasks).toHaveLength(0);
  });

  it("patches profile-scoped capabilities by provider and profile", () => {
    const client = queryClient();
    const matchingKey = queryKey("soramux.v1.ClusterService", "GetProfileCapabilities", {
      provider: AgentProvider.CODEX,
      profileId: "p1",
    });
    const otherProfileKey = queryKey("soramux.v1.ClusterService", "GetProfileCapabilities", {
      provider: AgentProvider.CODEX,
      profileId: "p2",
    });
    const otherProviderKey = queryKey("soramux.v1.ClusterService", "GetProfileCapabilities", {
      provider: AgentProvider.CLAUDE_CODE,
      profileId: "p1",
    });
    for (const key of [matchingKey, otherProfileKey, otherProviderKey]) {
      client.setQueryData(key, { agents: [] });
    }

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 3n,
        payload: {
          case: "capabilityUpdated",
          value: create(AgentCapabilitySchema, {
            provider: AgentProvider.CODEX,
            profileId: "p1",
            displayName: "Codex",
            inFlight: true,
          }),
        },
      }),
    );

    expect(
      client.getQueryData<{ agents: { profileId: string }[] }>(matchingKey)?.agents[0]?.profileId,
    ).toBe("p1");
    expect(client.getQueryData<{ agents: unknown[] }>(otherProfileKey)?.agents).toHaveLength(0);
    expect(client.getQueryData<{ agents: unknown[] }>(otherProviderKey)?.agents).toHaveLength(0);
  });

  it("patches an empty-profile query once its default profile is resolved", () => {
    const client = queryClient();
    const key = queryKey("soramux.v1.ClusterService", "GetProfileCapabilities", {
      provider: AgentProvider.CODEX,
      profileId: "",
    });
    client.setQueryData(key, {
      agents: [create(AgentCapabilitySchema, { provider: AgentProvider.CODEX, profileId: "p1" })],
    });

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 4n,
        payload: {
          case: "capabilityUpdated",
          value: create(AgentCapabilitySchema, {
            provider: AgentProvider.CODEX,
            profileId: "p1",
            displayName: "Codex",
          }),
        },
      }),
    );

    expect(
      client.getQueryData<{ agents: { displayName: string }[] }>(key)?.agents[0]?.displayName,
    ).toBe("Codex");
  });

  it("leaves an empty-profile query for another profile untouched", () => {
    const client = queryClient();
    const key = queryKey("soramux.v1.ClusterService", "GetProfileCapabilities", {
      provider: AgentProvider.CODEX,
      profileId: "",
    });
    client.setQueryData(key, {
      agents: [create(AgentCapabilitySchema, { provider: AgentProvider.CODEX, profileId: "p2" })],
    });

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 4n,
        payload: {
          case: "capabilityUpdated",
          value: create(AgentCapabilitySchema, {
            provider: AgentProvider.CODEX,
            profileId: "p1",
            displayName: "Other profile",
          }),
        },
      }),
    );

    expect(
      client.getQueryData<{ agents: { profileId: string }[] }>(key)?.agents[0]?.profileId,
    ).toBe("p2");
  });

  it("invalidates an unresolved empty-profile capability query", () => {
    const client = queryClient();
    const key = queryKey("soramux.v1.ClusterService", "GetProfileCapabilities", {
      provider: AgentProvider.CODEX,
      profileId: "",
    });
    client.setQueryData(key, { agents: [] });

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 4n,
        payload: {
          case: "capabilityUpdated",
          value: create(AgentCapabilitySchema, {
            provider: AgentProvider.CODEX,
            profileId: "p1",
          }),
        },
      }),
    );

    expect(client.getQueryData<{ agents: unknown[] }>(key)?.agents).toHaveLength(0);
    expect(client.getQueryCache().find({ queryKey: key, exact: true })?.state.isInvalidated).toBe(
      true,
    );
  });

  it("patches the legacy provider list only for its resolved profile", () => {
    const client = queryClient();
    const key = queryKey("soramux.v1.ClusterService", "ListAgentCapabilities");
    client.setQueryData(key, {
      agents: [create(AgentCapabilitySchema, { provider: AgentProvider.CODEX, profileId: "p1" })],
    });

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 5n,
        payload: {
          case: "capabilityUpdated",
          value: create(AgentCapabilitySchema, {
            provider: AgentProvider.CODEX,
            profileId: "p1",
            displayName: "Codex",
          }),
        },
      }),
    );
    expect(
      client.getQueryData<{ agents: { displayName: string }[] }>(key)?.agents[0]?.displayName,
    ).toBe("Codex");

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 6n,
        payload: {
          case: "capabilityUpdated",
          value: create(AgentCapabilitySchema, {
            provider: AgentProvider.CODEX,
            profileId: "p2",
            displayName: "Other profile",
          }),
        },
      }),
    );
    expect(
      client.getQueryData<{ agents: { profileId: string }[] }>(key)?.agents[0]?.profileId,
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

  it("records adapter install progress outside the query cache", () => {
    const client = queryClient();
    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 10n,
        payload: {
          case: "adapterInstallUpdated",
          value: create(AdapterInstallEventSchema, {
            jobId: "job-1",
            agentId: "claude_code",
            state: AdapterInstallState.DOWNLOADING,
            message: "fetching",
          }),
        },
      }),
      LOCAL_CLUSTER_ID,
    );
    expect(adapterInstallJob("claude_code")?.state).toBe(AdapterInstallState.DOWNLOADING);
    expect(adapterInstallJob("claude_code")?.message).toBe("fetching");
  });

  it("scopes provider-id capability patches to the exact catalog row", () => {
    const client = queryClient();
    const gooseKey = queryKey("soramux.v1.ClusterService", "GetProfileCapabilities", {
      provider: AgentProvider.CUSTOM,
      providerId: "registry:goose",
      profileId: "p1",
    });
    const clineKey = queryKey("soramux.v1.ClusterService", "GetProfileCapabilities", {
      provider: AgentProvider.CUSTOM,
      providerId: "registry:cline",
      profileId: "p1",
    });
    client.setQueryData(gooseKey, { agents: [] });
    client.setQueryData(clineKey, { agents: [] });

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 11n,
        payload: {
          case: "capabilityUpdated",
          value: create(AgentCapabilitySchema, {
            provider: AgentProvider.CUSTOM,
            providerId: "registry:goose",
            profileId: "p1",
            displayName: "Goose",
          }),
        },
      }),
    );

    expect(
      client.getQueryData<{ agents: { displayName: string }[] }>(gooseKey)?.agents[0]?.displayName,
    ).toBe("Goose");
    expect(client.getQueryData<{ agents: unknown[] }>(clineKey)?.agents).toHaveLength(0);
  });

  it("upserts and removes workspace layout presets in matching list caches", () => {
    const client = queryClient();
    const webKey = queryKey("soramux.v1.WorkspaceService", "ListWorkspaceLayouts", {
      scope: "global",
      clientKind: "web",
    });
    const nativeKey = queryKey("soramux.v1.WorkspaceService", "ListWorkspaceLayouts", {
      scope: "global",
      clientKind: "native",
    });
    client.setQueryData(webKey, create(ListWorkspaceLayoutsResponseSchema, { presets: [] }));
    client.setQueryData(nativeKey, create(ListWorkspaceLayoutsResponseSchema, { presets: [] }));
    const preset = create(WorkspaceLayoutPresetSchema, {
      presetId: "review-layout",
      name: "Review layout",
      scope: "global",
      clientKind: "web",
      schemaVersion: 1,
      layoutJson: "{}",
      updatedUnixMs: 1_760_000_000_000n,
    });
    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 12n,
        payload: {
          case: "workspaceLayoutChanged",
          value: create(WorkspaceLayoutChangedSchema, {
            presetId: "review-layout",
            scope: "global",
            clientKind: "web",
            deleted: false,
            preset,
          }),
        },
      }),
      "local",
    );
    expect(
      client
        .getQueryData<{ presets: WorkspaceLayoutPreset[] }>(webKey)
        ?.presets.map((item) => item.presetId),
    ).toEqual(["review-layout"]);
    expect(
      client.getQueryData<{ presets: WorkspaceLayoutPreset[] }>(nativeKey)?.presets,
    ).toHaveLength(0);

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 13n,
        payload: {
          case: "workspaceLayoutChanged",
          value: create(WorkspaceLayoutChangedSchema, {
            presetId: "review-layout",
            deleted: true,
          }),
        },
      }),
      "local",
    );
    expect(client.getQueryData<{ presets: WorkspaceLayoutPreset[] }>(webKey)?.presets).toHaveLength(
      0,
    );
  });

  it("patches checkpoints, prompt queues, preview endpoints, and quota failover across ADR 0017-0019 events", () => {
    const client = queryClient();
    const cpKey = queryKey("soramux.v1.SessionService", "ListCheckpoints", { sessionId: "s1" });
    const pqKey = queryKey("soramux.v1.SessionService", "GetPromptQueue", { sessionId: "s1" });
    const pvKey = queryKey("soramux.v1.WorkspaceService", "ListPreviewEndpoints", {
      sessionId: "s1",
    });
    const sessKey = queryKey("soramux.v1.SessionService", "GetSession", { sessionId: "s1" });

    client.setQueryData(cpKey, create(ListCheckpointsResponseSchema, { checkpoints: [] }));
    client.setQueryData(pqKey, create(PromptQueueStateSchema, { sessionId: "s1", items: [] }));
    client.setQueryData(pvKey, create(ListPreviewEndpointsResponseSchema, { endpoints: [] }));
    client.setQueryData(
      sessKey,
      create(SessionSchema, { sessionId: "s1", profileId: "claude-personal" }),
    );

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 20n,
        payload: {
          case: "checkpointCreated",
          value: create(SessionCheckpointSchema, {
            checkpointId: "cp-1",
            sessionId: "s1",
            turnNumber: 1,
            createdUnixMs: 100n,
          }),
        },
      }),
      "local",
    );
    expect(
      client
        .getQueryData<{ checkpoints: { checkpointId: string }[] }>(cpKey)
        ?.checkpoints.map((item) => item.checkpointId),
    ).toEqual(["cp-1"]);

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 21n,
        payload: {
          case: "promptQueueUpdated",
          value: create(PromptQueueStateSchema, {
            sessionId: "s1",
            items: [
              create(QueuedPromptItemSchema, {
                queueId: "q-1",
                sessionId: "s1",
                position: 0,
                text: "Fix flaky tests",
              }),
            ],
          }),
        },
      }),
      "local",
    );
    expect(client.getQueryData<{ items: { text: string }[] }>(pqKey)?.items[0]?.text).toBe(
      "Fix flaky tests",
    );

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 22n,
        payload: {
          case: "previewEndpointUpdated",
          value: create(PreviewEndpointUpdatedSchema, {
            sessionId: "s1",
            endpoints: [
              create(PreviewEndpointSchema, {
                tunnelId: "tun-1",
                sessionId: "s1",
                targetPort: 5173,
              }),
            ],
          }),
        },
      }),
      "local",
    );
    expect(
      client.getQueryData<{ endpoints: { targetPort: number }[] }>(pvKey)?.endpoints[0]?.targetPort,
    ).toBe(5173);

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 23n,
        payload: {
          case: "quotaFailoverTriggered",
          value: create(QuotaFailoverTriggeredSchema, {
            sessionId: "s1",
            fromProfileId: "claude-personal",
            toProfileId: "claude-work",
          }),
        },
      }),
      "local",
    );
    expect(client.getQueryData<{ profileId: string }>(sessKey)?.profileId).toBe("claude-work");
  });

  it("upserts automation runs, TaskSpecs, and RaceGroups from ADR 0020 events respecting project/bot filters", () => {
    const client = queryClient();
    const allRunsKey = queryKey("soramux.v1.AutomationService", "ListAutomationRuns", {
      botId: "",
    });
    const botBKey = queryKey("soramux.v1.AutomationService", "ListAutomationRuns", {
      botId: "bot-b",
    });
    const specsKey = queryKey("soramux.v1.CoordinationService", "ListTaskSpecs", {
      projectId: "proj-1",
    });
    const racesKey = queryKey("soramux.v1.CoordinationService", "ListRaceGroups", {
      projectId: "proj-1",
    });

    client.setQueryData(allRunsKey, create(ListAutomationRunsResponseSchema, { runs: [] }));
    client.setQueryData(botBKey, create(ListAutomationRunsResponseSchema, { runs: [] }));
    client.setQueryData(specsKey, create(ListTaskSpecsResponseSchema, { specs: [] }));
    client.setQueryData(racesKey, create(ListRaceGroupsResponseSchema, { races: [] }));

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 24n,
        payload: {
          case: "automationRunUpdated",
          value: create(AutomationRunSchema, {
            runId: "run-1",
            botId: "bot-a",
            status: "running",
          }),
        },
      }),
      "local",
    );
    expect(
      client.getQueryData<{ runs: { runId: string }[] }>(allRunsKey)?.runs.map((r) => r.runId),
    ).toEqual(["run-1"]);
    expect(client.getQueryData<{ runs: unknown[] }>(botBKey)?.runs).toHaveLength(0);

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 25n,
        payload: {
          case: "taskSpecUpdated",
          value: create(TaskSpecSchema, {
            specId: "spec-1",
            projectId: "proj-1",
            title: "Unified diff review",
          }),
        },
      }),
      "local",
    );
    expect(
      client.getQueryData<{ specs: { specId: string }[] }>(specsKey)?.specs.map((s) => s.specId),
    ).toEqual(["spec-1"]);

    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 26n,
        payload: {
          case: "raceGroupUpdated",
          value: create(RaceGroupSchema, {
            raceId: "race-1",
            projectId: "proj-1",
            prompt: "Optimize SQLite queries",
          }),
        },
      }),
      "local",
    );
    expect(
      client.getQueryData<{ races: { raceId: string }[] }>(racesKey)?.races.map((r) => r.raceId),
    ).toEqual(["race-1"]);
  });
});
