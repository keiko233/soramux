import { Code, ConnectError, createClient, type Transport } from "@connectrpc/connect";
import type { QueryClient } from "@tanstack/react-query";
import {
  ClusterService,
  PromptStopReason,
  SessionService,
  SessionStatus,
  TaskWorkState,
  type AcpUpdate,
  type AgentCapability,
  type AskRequest,
  type AutomationRun,
  type DaemonEvent,
  type DelegatedTask,
  type GetTranscriptResponse,
  type ListAutomationRunsResponse,
  type ListCheckpointsResponse,
  type ListPendingAsksResponse,
  type ListPreviewEndpointsResponse,
  type ListRaceGroupsResponse,
  type ListSessionsResponse,
  type ListTaskSpecsResponse,
  type PreviewEndpointUpdated,
  type PromptQueueState,
  type QuotaFailoverTriggered,
  type QuotaSnapshot,
  type RaceGroup,
  type Session,
  type SessionCheckpoint,
  type TaskSpec,
} from "@soramux/proto-ts";
import { backoffDelay } from "./backoff";
import { recordAdapterInstallEvent } from "./adapter-installs";
import { patchCachedAccountStatus } from "./accounts";
import { applyWorkspaceLayoutChange } from "./workspace-layouts";
import {
  clusterTransportKey,
  getActiveClusterId,
  isClusterQueryKey,
  subscribeActiveCluster,
} from "./cluster-selection";

export type EventListener = (event: DaemonEvent) => void;
export type ResyncListener = () => void;

const SESSION_SERVICE = "soramux.v1.SessionService";
const COORDINATION_SERVICE = "soramux.v1.CoordinationService";
const ACCOUNT_SERVICE = "soramux.v1.AccountService";
const CLUSTER_SERVICE = "soramux.v1.ClusterService";
const WORKSPACE_SERVICE = "soramux.v1.WorkspaceService";
const AUTOMATION_SERVICE = "soramux.v1.AutomationService";

interface ConnectQueryMeta {
  readonly serviceName?: string;
  readonly methodName?: string;
  readonly input?: Record<string, unknown>;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function findQueries(
  queryClient: QueryClient,
  serviceName: string,
  methodName: string,
  clusterId?: string,
) {
  return queryClient.getQueryCache().findAll({
    predicate: (query) => {
      const meta = query.queryKey[1];
      return (
        isRecord(meta) &&
        (meta as ConnectQueryMeta).serviceName === serviceName &&
        (meta as ConnectQueryMeta).methodName === methodName &&
        (clusterId === undefined || meta.transport === clusterTransportKey(clusterId))
      );
    },
  });
}

function queryInput(queryKey: readonly unknown[]): Record<string, unknown> {
  const meta = queryKey[1];
  if (!isRecord(meta)) {
    return {};
  }
  const input = (meta as ConnectQueryMeta).input;
  return isRecord(input) ? input : {};
}

function upsertById<T>(items: readonly T[], next: T, id: (item: T) => string): T[] {
  const nextId = id(next);
  const index = items.findIndex((item) => id(item) === nextId);
  if (index === -1) {
    return [...items, next];
  }
  return items.map((item, itemIndex) => (itemIndex === index ? next : item));
}

function patchSessionCaches(queryClient: QueryClient, session: Session, clusterId?: string): void {
  for (const query of findQueries(queryClient, SESSION_SERVICE, "ListSessions", clusterId)) {
    const includeStopped = queryInput(query.queryKey).includeStopped === true;
    queryClient.setQueryData<ListSessionsResponse>(query.queryKey, (previous) => {
      if (previous === undefined) {
        return previous;
      }
      if (session.status === SessionStatus.STOPPED && !includeStopped) {
        return {
          ...previous,
          sessions: previous.sessions.filter((item) => item.sessionId !== session.sessionId),
        };
      }
      return {
        ...previous,
        sessions: upsertById(previous.sessions, session, (item) => item.sessionId),
      };
    });
  }
  for (const query of findQueries(queryClient, SESSION_SERVICE, "GetSession", clusterId)) {
    if (queryInput(query.queryKey).sessionId !== session.sessionId) {
      continue;
    }
    queryClient.setQueryData<Session>(query.queryKey, session);
  }
}

function patchSessionStatus(
  queryClient: QueryClient,
  sessionId: string,
  status: SessionStatus,
  updatedUnixMs: bigint,
  clusterId?: string,
): void {
  const update = (session: Session): Session =>
    session.sessionId === sessionId ? { ...session, status, updatedUnixMs } : session;
  for (const query of findQueries(queryClient, SESSION_SERVICE, "ListSessions", clusterId)) {
    queryClient.setQueryData<ListSessionsResponse>(query.queryKey, (previous) =>
      previous === undefined
        ? previous
        : { ...previous, sessions: previous.sessions.map((session) => update(session)) },
    );
  }
  for (const query of findQueries(queryClient, SESSION_SERVICE, "GetSession", clusterId)) {
    if (queryInput(query.queryKey).sessionId !== sessionId) {
      continue;
    }
    queryClient.setQueryData<Session>(query.queryKey, (previous) =>
      previous === undefined ? previous : update(previous),
    );
  }
}

function patchAskCreated(queryClient: QueryClient, ask: AskRequest, clusterId?: string): void {
  for (const query of findQueries(
    queryClient,
    COORDINATION_SERVICE,
    "ListPendingAsks",
    clusterId,
  )) {
    queryClient.setQueryData<ListPendingAsksResponse>(query.queryKey, (previous) => {
      if (previous === undefined) {
        return previous;
      }
      return { ...previous, asks: upsertById(previous.asks, ask, (item) => item.askId) };
    });
  }
}

function patchAskResolved(queryClient: QueryClient, askId: string, clusterId?: string): void {
  for (const query of findQueries(
    queryClient,
    COORDINATION_SERVICE,
    "ListPendingAsks",
    clusterId,
  )) {
    queryClient.setQueryData<ListPendingAsksResponse>(query.queryKey, (previous) =>
      previous === undefined
        ? previous
        : { ...previous, asks: previous.asks.filter((ask) => ask.askId !== askId) },
    );
  }
}

function patchQuotaUpdated(
  queryClient: QueryClient,
  snapshot: QuotaSnapshot,
  clusterId?: string,
): void {
  for (const query of findQueries(queryClient, ACCOUNT_SERVICE, "GetQuotaSnapshots", clusterId)) {
    const profileIds = queryInput(query.queryKey).profileIds;
    if (
      Array.isArray(profileIds) &&
      profileIds.length > 0 &&
      !profileIds.includes(snapshot.profileId)
    ) {
      continue;
    }
    queryClient.setQueryData(query.queryKey, (previous: unknown) => {
      if (!isRecord(previous) || !Array.isArray(previous.snapshots)) {
        return previous;
      }
      const response = previous as unknown as { snapshots: QuotaSnapshot[] };
      return {
        ...response,
        snapshots: upsertById(response.snapshots, snapshot, (item) => item.profileId),
      };
    });
  }
}

function patchDelegatedTaskUpdated(
  queryClient: QueryClient,
  task: DelegatedTask,
  clusterId?: string,
): void {
  for (const query of findQueries(queryClient, COORDINATION_SERVICE, "ListSubagents", clusterId)) {
    const input = queryInput(query.queryKey);
    if (input.sessionId !== task.parentSessionId) {
      continue;
    }
    const includeFinished = input.includeFinished === true;
    queryClient.setQueryData(query.queryKey, (previous: unknown) => {
      if (!isRecord(previous) || !Array.isArray(previous.tasks)) {
        return previous;
      }
      const response = previous as unknown as { tasks: DelegatedTask[] };
      const terminal =
        task.workState === TaskWorkState.RESULT_AVAILABLE ||
        task.workState === TaskWorkState.FAILED ||
        task.workState === TaskWorkState.CANCELLED;
      if (!includeFinished && terminal) {
        return {
          ...response,
          tasks: response.tasks.filter((item) => item.taskId !== task.taskId),
        };
      }
      const index = response.tasks.findIndex((item) => item.taskId === task.taskId);
      const tasks =
        index === -1
          ? [...response.tasks, task]
          : response.tasks.map((item, itemIndex) => (itemIndex === index ? task : item));
      return { ...response, tasks };
    });
  }
}

function capabilityMatchesProvider(
  input: Record<string, unknown>,
  capability: AgentCapability,
): boolean {
  const requestedProviderId = typeof input.providerId === "string" ? input.providerId.trim() : "";
  if (requestedProviderId.length > 0) {
    return requestedProviderId === capability.providerId;
  }
  return input.provider === undefined || input.provider === capability.provider;
}

function capabilityIdentity(capability: AgentCapability): string {
  return capability.providerId.length > 0
    ? capability.providerId
    : `enum:${capability.provider.toString()}`;
}

function cachedCapabilityForProvider(
  queryClient: QueryClient,
  queryKey: readonly unknown[],
  capability: AgentCapability,
): AgentCapability | undefined {
  const previous = queryClient.getQueryData<{ agents: AgentCapability[] }>(queryKey);
  const identity = capabilityIdentity(capability);
  return previous?.agents.find((agent) => capabilityIdentity(agent) === identity);
}

function upsertCapability(
  queryClient: QueryClient,
  queryKey: readonly unknown[],
  capability: AgentCapability,
  identity: (item: AgentCapability) => string,
): void {
  queryClient.setQueryData(queryKey, (previous: unknown) => {
    if (!isRecord(previous) || !Array.isArray(previous.agents)) {
      return previous;
    }
    const response = previous as unknown as { agents: AgentCapability[] };
    return {
      ...response,
      agents: upsertById(response.agents, capability, identity),
    };
  });
}

function patchCapabilityUpdated(
  queryClient: QueryClient,
  capability: AgentCapability,
  clusterId?: string,
): void {
  for (const query of findQueries(
    queryClient,
    CLUSTER_SERVICE,
    "GetProfileCapabilities",
    clusterId,
  )) {
    const input = queryInput(query.queryKey);
    if (!capabilityMatchesProvider(input, capability)) {
      continue;
    }
    const requestProfile = typeof input.profileId === "string" ? input.profileId : "";
    if (requestProfile.length > 0) {
      if (requestProfile !== capability.profileId) {
        continue;
      }
    } else {
      // An empty profile id resolves to the provider's default profile. The
      // event does not say which profile is the default, so only patch once the
      // cache has resolved it; otherwise refetch to learn the mapping.
      const cached = cachedCapabilityForProvider(queryClient, query.queryKey, capability);
      if (cached === undefined) {
        void queryClient.invalidateQueries({ queryKey: query.queryKey, exact: true });
        continue;
      }
      if (cached.profileId !== capability.profileId) {
        continue;
      }
    }
    upsertCapability(queryClient, query.queryKey, capability, capabilityIdentity);
  }
  for (const query of findQueries(
    queryClient,
    CLUSTER_SERVICE,
    "ListAgentCapabilities",
    clusterId,
  )) {
    // The legacy list has one entry per catalog row; only replace it when the
    // event describes the same profile that entry already represents.
    const cached = cachedCapabilityForProvider(queryClient, query.queryKey, capability);
    if (
      cached !== undefined &&
      cached.profileId.length > 0 &&
      cached.profileId !== capability.profileId
    ) {
      continue;
    }
    upsertCapability(queryClient, query.queryKey, capability, capabilityIdentity);
  }
}

function patchTranscriptUpdate(
  queryClient: QueryClient,
  update: AcpUpdate,
  clusterId?: string,
): void {
  for (const query of findQueries(queryClient, SESSION_SERVICE, "GetTranscript", clusterId)) {
    if (queryInput(query.queryKey).sessionId !== update.sessionId) {
      continue;
    }
    queryClient.setQueryData<GetTranscriptResponse>(query.queryKey, (previous) => {
      if (previous === undefined) {
        return previous;
      }
      if (
        previous.updates.some(
          (item) => item.sessionId === update.sessionId && item.index === update.index,
        )
      ) {
        return previous;
      }
      const updates = [...previous.updates, update].sort((left, right) =>
        left.index < right.index ? -1 : left.index > right.index ? 1 : 0,
      );
      const nextIndex = previous.nextIndex > update.index ? previous.nextIndex : update.index;
      return { ...previous, updates, nextIndex };
    });
  }
}

function patchSessionRemoved(
  queryClient: QueryClient,
  sessionId: string,
  clusterId?: string,
): void {
  for (const query of findQueries(queryClient, SESSION_SERVICE, "ListSessions", clusterId)) {
    queryClient.setQueryData<ListSessionsResponse>(query.queryKey, (previous) =>
      previous === undefined
        ? previous
        : {
            ...previous,
            sessions: previous.sessions.filter((session) => session.sessionId !== sessionId),
          },
    );
  }
  for (const query of findQueries(queryClient, SESSION_SERVICE, "GetSession", clusterId)) {
    if (queryInput(query.queryKey).sessionId === sessionId) {
      queryClient.removeQueries({ queryKey: query.queryKey, exact: true });
    }
  }
}

function patchCheckpointCreated(
  queryClient: QueryClient,
  checkpoint: SessionCheckpoint,
  clusterId?: string,
): void {
  for (const query of findQueries(queryClient, SESSION_SERVICE, "ListCheckpoints", clusterId)) {
    if (queryInput(query.queryKey).sessionId !== checkpoint.sessionId) {
      continue;
    }
    queryClient.setQueryData<ListCheckpointsResponse>(query.queryKey, (previous) => {
      if (previous === undefined) {
        return previous;
      }
      const next = upsertById(previous.checkpoints, checkpoint, (item) => item.checkpointId).sort(
        (left, right) => {
          if (left.createdUnixMs !== right.createdUnixMs) {
            return left.createdUnixMs < right.createdUnixMs ? -1 : 1;
          }
          return left.turnNumber - right.turnNumber;
        },
      );
      return { ...previous, checkpoints: next };
    });
  }
}

function patchPromptQueueUpdated(
  queryClient: QueryClient,
  state: PromptQueueState,
  clusterId?: string,
): void {
  for (const query of findQueries(queryClient, SESSION_SERVICE, "GetPromptQueue", clusterId)) {
    if (queryInput(query.queryKey).sessionId !== state.sessionId) {
      continue;
    }
    queryClient.setQueryData<PromptQueueState>(query.queryKey, state);
  }
}

function patchPreviewEndpointUpdated(
  queryClient: QueryClient,
  update: PreviewEndpointUpdated,
  clusterId?: string,
): void {
  for (const query of findQueries(
    queryClient,
    WORKSPACE_SERVICE,
    "ListPreviewEndpoints",
    clusterId,
  )) {
    if (queryInput(query.queryKey).sessionId !== update.sessionId) {
      continue;
    }
    queryClient.setQueryData<ListPreviewEndpointsResponse>(query.queryKey, (previous) =>
      previous === undefined ? previous : { ...previous, endpoints: [...update.endpoints] },
    );
  }
}

function patchProjectActionUpdated(queryClient: QueryClient, clusterId?: string): void {
  for (const query of findQueries(queryClient, WORKSPACE_SERVICE, "ListProjects", clusterId)) {
    void queryClient.invalidateQueries({ queryKey: query.queryKey, exact: true });
  }
}

function patchQuotaFailoverTriggered(
  queryClient: QueryClient,
  failover: QuotaFailoverTriggered,
  clusterId?: string,
): void {
  if (failover.toProfileId.length > 0) {
    const updateSession = (session: Session): Session =>
      session.sessionId === failover.sessionId
        ? { ...session, profileId: failover.toProfileId }
        : session;
    for (const query of findQueries(queryClient, SESSION_SERVICE, "ListSessions", clusterId)) {
      queryClient.setQueryData<ListSessionsResponse>(query.queryKey, (previous) =>
        previous === undefined
          ? previous
          : { ...previous, sessions: previous.sessions.map((item) => updateSession(item)) },
      );
    }
    for (const query of findQueries(queryClient, SESSION_SERVICE, "GetSession", clusterId)) {
      if (queryInput(query.queryKey).sessionId === failover.sessionId) {
        queryClient.setQueryData<Session>(query.queryKey, (previous) =>
          previous === undefined ? previous : updateSession(previous),
        );
      }
    }
  }
  for (const query of findQueries(
    queryClient,
    ACCOUNT_SERVICE,
    "GetAccountFailoverPolicies",
    clusterId,
  )) {
    void queryClient.invalidateQueries({ queryKey: query.queryKey, exact: true });
  }
}

function patchAutomationRunUpdated(
  queryClient: QueryClient,
  run: AutomationRun,
  clusterId?: string,
): void {
  for (const query of findQueries(
    queryClient,
    AUTOMATION_SERVICE,
    "ListAutomationRuns",
    clusterId,
  )) {
    const filterBotId = queryInput(query.queryKey).botId;
    if (typeof filterBotId === "string" && filterBotId.length > 0 && filterBotId !== run.botId) {
      continue;
    }
    queryClient.setQueryData<ListAutomationRunsResponse>(query.queryKey, (previous) =>
      previous === undefined
        ? previous
        : { ...previous, runs: upsertById(previous.runs, run, (item) => item.runId) },
    );
  }
  for (const query of findQueries(queryClient, AUTOMATION_SERVICE, "ListBots", clusterId)) {
    void queryClient.invalidateQueries({ queryKey: query.queryKey, exact: true });
  }
}

function patchTaskSpecUpdated(queryClient: QueryClient, spec: TaskSpec, clusterId?: string): void {
  for (const query of findQueries(queryClient, COORDINATION_SERVICE, "ListTaskSpecs", clusterId)) {
    const filterProjectId = queryInput(query.queryKey).projectId;
    if (
      typeof filterProjectId === "string" &&
      filterProjectId.length > 0 &&
      filterProjectId !== spec.projectId
    ) {
      continue;
    }
    queryClient.setQueryData<ListTaskSpecsResponse>(query.queryKey, (previous) =>
      previous === undefined
        ? previous
        : { ...previous, specs: upsertById(previous.specs, spec, (item) => item.specId) },
    );
  }
}

function patchRaceGroupUpdated(
  queryClient: QueryClient,
  race: RaceGroup,
  clusterId?: string,
): void {
  for (const query of findQueries(queryClient, COORDINATION_SERVICE, "ListRaceGroups", clusterId)) {
    const filterProjectId = queryInput(query.queryKey).projectId;
    if (
      typeof filterProjectId === "string" &&
      filterProjectId.length > 0 &&
      filterProjectId !== race.projectId
    ) {
      continue;
    }
    queryClient.setQueryData<ListRaceGroupsResponse>(query.queryKey, (previous) =>
      previous === undefined
        ? previous
        : { ...previous, races: upsertById(previous.races, race, (item) => item.raceId) },
    );
  }
}

/**
 * Applies one daemon event to the connect-query cache. Exported for focused
 * unit tests; `EventStreamManager` is the production caller.
 */
export function patchQueryCache(
  queryClient: QueryClient,
  event: DaemonEvent,
  clusterId?: string,
): void {
  switch (event.payload.case) {
    case "sessionUpserted":
      patchSessionCaches(queryClient, event.payload.value, clusterId);
      break;
    case "sessionRemovedId":
      patchSessionRemoved(queryClient, event.payload.value, clusterId);
      break;
    case "askCreated":
      patchAskCreated(queryClient, event.payload.value, clusterId);
      break;
    case "askResolved":
      patchAskResolved(queryClient, event.payload.value.askId, clusterId);
      break;
    case "quotaUpdated":
      patchQuotaUpdated(queryClient, event.payload.value, clusterId);
      break;
    case "delegatedTaskUpdated":
      patchDelegatedTaskUpdated(queryClient, event.payload.value, clusterId);
      break;
    case "acpUpdate":
      patchTranscriptUpdate(queryClient, event.payload.value, clusterId);
      break;
    case "capabilityUpdated":
      patchCapabilityUpdated(queryClient, event.payload.value, clusterId);
      break;
    case "adapterInstallUpdated":
      recordAdapterInstallEvent(event.payload.value, clusterId);
      break;
    case "accountStatusUpdated":
      patchCachedAccountStatus(queryClient, event.payload.value, clusterId);
      break;
    case "workspaceLayoutChanged":
      applyWorkspaceLayoutChange(queryClient, event.payload.value, clusterId);
      break;
    case "turnEnded": {
      const status =
        event.payload.value.stopReason === PromptStopReason.ERROR
          ? SessionStatus.FAILED
          : SessionStatus.IDLE;
      patchSessionStatus(
        queryClient,
        event.payload.value.sessionId,
        status,
        event.payload.value.unixMs,
        clusterId,
      );
      break;
    }
    case "checkpointCreated":
      patchCheckpointCreated(queryClient, event.payload.value, clusterId);
      break;
    case "promptQueueUpdated":
      patchPromptQueueUpdated(queryClient, event.payload.value, clusterId);
      break;
    case "previewEndpointUpdated":
      patchPreviewEndpointUpdated(queryClient, event.payload.value, clusterId);
      break;
    case "projectActionUpdated":
      patchProjectActionUpdated(queryClient, clusterId);
      break;
    case "quotaFailoverTriggered":
      patchQuotaFailoverTriggered(queryClient, event.payload.value, clusterId);
      break;
    case "automationRunUpdated":
      patchAutomationRunUpdated(queryClient, event.payload.value, clusterId);
      break;
    case "taskSpecUpdated":
      patchTaskSpecUpdated(queryClient, event.payload.value, clusterId);
      break;
    case "raceGroupUpdated":
      patchRaceGroupUpdated(queryClient, event.payload.value, clusterId);
      break;
    default:
      break;
  }
}

/** A stream may redeliver an already-applied event; seq equality is a duplicate. */
export function shouldApplyEvent(lastSeq: bigint, nextSeq: bigint): boolean {
  return nextSeq > lastSeq;
}

/**
 * Owns the single `WatchEvents` server stream. It tracks the last sequence
 * number, reconnects with jittered exponential backoff, patches the
 * connect-query cache, and fans events out to subscribers. This is the only
 * place in `src/` allowed to hold the raw `WatchEvents` client.
 */
export class EventStreamManager {
  readonly #transportForCluster: (clusterId: string) => Transport;
  readonly #queryClient: QueryClient;
  readonly #listeners = new Set<EventListener>();
  readonly #resyncListeners = new Set<ResyncListener>();
  readonly #lastSeqByCluster = new Map<string, bigint>();
  #attempt = 0;
  #running = false;
  #controller: AbortController | undefined;
  #sleepTimer: ReturnType<typeof setTimeout> | undefined;
  #sleepResolve: (() => void) | undefined;
  readonly #unsubscribeCluster: () => void;
  #observedClusterId: string = getActiveClusterId();

  constructor(transport: Transport | ((clusterId: string) => Transport), queryClient: QueryClient) {
    this.#queryClient = queryClient;
    this.#transportForCluster = typeof transport === "function" ? transport : () => transport;
    this.#unsubscribeCluster = subscribeActiveCluster(() => {
      const nextClusterId = getActiveClusterId();
      const previousClusterId = this.#observedClusterId;
      this.#observedClusterId = nextClusterId;
      this.#restartForCluster(previousClusterId, nextClusterId);
    });
  }

  get lastSeq(): bigint {
    return this.#lastSeqByCluster.get(this.#activeClusterId) ?? 0n;
  }

  get #activeClusterId(): string {
    return getActiveClusterId();
  }

  subscribe(listener: EventListener): () => void {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  }

  /**
   * Called when the cursor fell out of the daemon's retained window
   * (`out_of_range`): callers may reset component-local state after the snapshots refetch.
   */
  onResync(listener: ResyncListener): () => void {
    this.#resyncListeners.add(listener);
    return () => {
      this.#resyncListeners.delete(listener);
    };
  }

  start(): void {
    if (this.#running) {
      return;
    }
    this.#running = true;
    void this.#run();
  }

  stop(): void {
    this.#running = false;
    this.#unsubscribeCluster();
    this.#controller?.abort();
    this.#controller = undefined;
    this.#clearSleep();
  }

  #restartForCluster(previousClusterId: string, nextClusterId: string): void {
    this.#attempt = 0;
    this.#controller?.abort();
    this.#controller = undefined;
    this.#clearSleep();
    if (!this.#running) {
      return;
    }
    void this.#queryClient
      .cancelQueries({ predicate: (query) => isClusterQueryKey(query.queryKey, previousClusterId) })
      .finally(() => {
        if (this.#observedClusterId === nextClusterId) {
          this.#queryClient.removeQueries({
            predicate: (query) => isClusterQueryKey(query.queryKey, previousClusterId),
          });
        }
      });
    void this.#run();
  }

  async #run(): Promise<void> {
    while (this.#running) {
      const clusterId = this.#activeClusterId;
      const client = createClient(SessionService, this.#transportForCluster(clusterId));
      const clusterClient = createClient(ClusterService, this.#transportForCluster(clusterId));
      this.#controller = new AbortController();
      const signal = this.#controller.signal;
      try {
        const stream = client.watchEvents(
          { afterSeq: this.#lastSeqByCluster.get(clusterId) ?? 0n },
          { signal },
        );
        for await (const event of stream) {
          if (clusterId !== this.#activeClusterId) {
            return;
          }
          const lastSeq = this.#lastSeqByCluster.get(clusterId) ?? 0n;
          if (!shouldApplyEvent(lastSeq, event.seq)) {
            continue;
          }
          this.#lastSeqByCluster.set(clusterId, event.seq);
          this.#attempt = 0;
          patchQueryCache(this.#queryClient, event, clusterId);
          for (const listener of this.#listeners) {
            listener(event);
          }
        }
      } catch (error) {
        if (ConnectError.from(error).code === Code.OutOfRange) {
          // Cursor too old: re-snapshot, then resume from the daemon's latest seq.
          await this.#queryClient.invalidateQueries({
            predicate: (query) => isClusterQueryKey(query.queryKey, clusterId),
          });
          for (const listener of this.#resyncListeners) {
            listener();
          }
          try {
            const info = await clusterClient.getClusterInfo({});
            this.#lastSeqByCluster.set(clusterId, info.latestEventSeq);
          } catch {
            this.#lastSeqByCluster.set(clusterId, 0n);
          }
          if (!this.#running || clusterId !== this.#activeClusterId) {
            return;
          }
          // Never hot-loop if the daemon keeps reporting a stale cursor.
          await this.#sleep(backoffDelay(this.#attempt));
          this.#attempt += 1;
          continue;
        }
        // Network error or abort: fall through to the backoff below.
      }
      if (!this.#running || clusterId !== this.#activeClusterId) {
        return;
      }
      await this.#sleep(backoffDelay(this.#attempt));
      this.#attempt += 1;
    }
  }

  #clearSleep(): void {
    if (this.#sleepTimer !== undefined) {
      clearTimeout(this.#sleepTimer);
      this.#sleepTimer = undefined;
    }
    this.#sleepResolve?.();
    this.#sleepResolve = undefined;
  }

  #sleep(ms: number): Promise<void> {
    return new Promise((resolve) => {
      this.#sleepResolve = resolve;
      this.#sleepTimer = setTimeout(() => {
        this.#sleepTimer = undefined;
        this.#sleepResolve = undefined;
        resolve();
      }, ms);
    });
  }
}
