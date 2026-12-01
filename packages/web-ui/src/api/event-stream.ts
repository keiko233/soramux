import { Code, ConnectError, createClient, type Transport } from "@connectrpc/connect";
import type { QueryClient } from "@tanstack/react-query";
import {
  ClusterService,
  PromptStopReason,
  SessionService,
  SessionStatus,
  type AcpUpdate,
  type AskRequest,
  type DaemonEvent,
  type GetTranscriptResponse,
  type ListPendingAsksResponse,
  type ListSessionsResponse,
  type QuotaSnapshot,
  type Session,
} from "@soramux/proto-ts";
import { backoffDelay } from "./backoff";

export type EventListener = (event: DaemonEvent) => void;
export type ResyncListener = () => void;

const SESSION_SERVICE = "soramux.v1.SessionService";
const COORDINATION_SERVICE = "soramux.v1.CoordinationService";
const ACCOUNT_SERVICE = "soramux.v1.AccountService";

interface ConnectQueryMeta {
  readonly serviceName?: string;
  readonly methodName?: string;
  readonly input?: Record<string, unknown>;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function findQueries(queryClient: QueryClient, serviceName: string, methodName: string) {
  return queryClient.getQueryCache().findAll({
    predicate: (query) => {
      const meta = query.queryKey[1];
      return (
        isRecord(meta) &&
        (meta as ConnectQueryMeta).serviceName === serviceName &&
        (meta as ConnectQueryMeta).methodName === methodName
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

function patchSessionCaches(queryClient: QueryClient, session: Session): void {
  for (const query of findQueries(queryClient, SESSION_SERVICE, "ListSessions")) {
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
  for (const query of findQueries(queryClient, SESSION_SERVICE, "GetSession")) {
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
): void {
  const update = (session: Session): Session =>
    session.sessionId === sessionId ? { ...session, status, updatedUnixMs } : session;
  for (const query of findQueries(queryClient, SESSION_SERVICE, "ListSessions")) {
    queryClient.setQueryData<ListSessionsResponse>(query.queryKey, (previous) =>
      previous === undefined
        ? previous
        : { ...previous, sessions: previous.sessions.map((session) => update(session)) },
    );
  }
  for (const query of findQueries(queryClient, SESSION_SERVICE, "GetSession")) {
    if (queryInput(query.queryKey).sessionId !== sessionId) {
      continue;
    }
    queryClient.setQueryData<Session>(query.queryKey, (previous) =>
      previous === undefined ? previous : update(previous),
    );
  }
}

function patchAskCreated(queryClient: QueryClient, ask: AskRequest): void {
  for (const query of findQueries(queryClient, COORDINATION_SERVICE, "ListPendingAsks")) {
    queryClient.setQueryData<ListPendingAsksResponse>(query.queryKey, (previous) => {
      if (previous === undefined) {
        return previous;
      }
      return { ...previous, asks: upsertById(previous.asks, ask, (item) => item.askId) };
    });
  }
}

function patchAskResolved(queryClient: QueryClient, askId: string): void {
  for (const query of findQueries(queryClient, COORDINATION_SERVICE, "ListPendingAsks")) {
    queryClient.setQueryData<ListPendingAsksResponse>(query.queryKey, (previous) =>
      previous === undefined
        ? previous
        : { ...previous, asks: previous.asks.filter((ask) => ask.askId !== askId) },
    );
  }
}

function patchQuotaUpdated(queryClient: QueryClient, snapshot: QuotaSnapshot): void {
  for (const query of findQueries(queryClient, ACCOUNT_SERVICE, "GetQuotaSnapshots")) {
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

function patchTranscriptUpdate(queryClient: QueryClient, update: AcpUpdate): void {
  for (const query of findQueries(queryClient, SESSION_SERVICE, "GetTranscript")) {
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

function patchSessionRemoved(queryClient: QueryClient, sessionId: string): void {
  for (const query of findQueries(queryClient, SESSION_SERVICE, "ListSessions")) {
    queryClient.setQueryData<ListSessionsResponse>(query.queryKey, (previous) =>
      previous === undefined
        ? previous
        : {
            ...previous,
            sessions: previous.sessions.filter((session) => session.sessionId !== sessionId),
          },
    );
  }
  for (const query of findQueries(queryClient, SESSION_SERVICE, "GetSession")) {
    if (queryInput(query.queryKey).sessionId === sessionId) {
      queryClient.removeQueries({ queryKey: query.queryKey, exact: true });
    }
  }
}

/**
 * Applies one daemon event to the connect-query cache. Exported for focused
 * unit tests; `EventStreamManager` is the production caller.
 */
export function patchQueryCache(queryClient: QueryClient, event: DaemonEvent): void {
  switch (event.payload.case) {
    case "sessionUpserted":
      patchSessionCaches(queryClient, event.payload.value);
      break;
    case "sessionRemovedId":
      patchSessionRemoved(queryClient, event.payload.value);
      break;
    case "askCreated":
      patchAskCreated(queryClient, event.payload.value);
      break;
    case "askResolved":
      patchAskResolved(queryClient, event.payload.value.askId);
      break;
    case "quotaUpdated":
      patchQuotaUpdated(queryClient, event.payload.value);
      break;
    case "acpUpdate":
      patchTranscriptUpdate(queryClient, event.payload.value);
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
      );
      break;
    }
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
  readonly #client;
  readonly #clusterClient;
  readonly #queryClient: QueryClient;
  readonly #listeners = new Set<EventListener>();
  readonly #resyncListeners = new Set<ResyncListener>();
  #lastSeq = 0n;
  #attempt = 0;
  #running = false;
  #controller: AbortController | undefined;
  #sleepTimer: ReturnType<typeof setTimeout> | undefined;
  #sleepResolve: (() => void) | undefined;

  constructor(transport: Transport, queryClient: QueryClient) {
    this.#queryClient = queryClient;
    this.#client = createClient(SessionService, transport);
    this.#clusterClient = createClient(ClusterService, transport);
  }

  get lastSeq(): bigint {
    return this.#lastSeq;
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
    this.#controller?.abort();
    if (this.#sleepTimer !== undefined) {
      clearTimeout(this.#sleepTimer);
      this.#sleepTimer = undefined;
    }
    this.#sleepResolve?.();
    this.#sleepResolve = undefined;
  }

  async #run(): Promise<void> {
    while (this.#running) {
      this.#controller = new AbortController();
      const signal = this.#controller.signal;
      try {
        const stream = this.#client.watchEvents({ afterSeq: this.#lastSeq }, { signal });
        for await (const event of stream) {
          if (!shouldApplyEvent(this.#lastSeq, event.seq)) {
            continue;
          }
          this.#lastSeq = event.seq;
          this.#attempt = 0;
          patchQueryCache(this.#queryClient, event);
          for (const listener of this.#listeners) {
            listener(event);
          }
        }
      } catch (error) {
        if (ConnectError.from(error).code === Code.OutOfRange) {
          // Cursor too old: re-snapshot, then resume from the daemon's latest seq.
          await this.#queryClient.invalidateQueries({ queryKey: ["connect-query"] });
          for (const listener of this.#resyncListeners) {
            listener();
          }
          try {
            const info = await this.#clusterClient.getClusterInfo({});
            this.#lastSeq = info.latestEventSeq;
          } catch {
            this.#lastSeq = 0n;
          }
          if (!this.#running) {
            return;
          }
          // Never hot-loop if the daemon keeps reporting a stale cursor.
          await this.#sleep(backoffDelay(this.#attempt));
          this.#attempt += 1;
          continue;
        }
        // Network error or abort: fall through to the backoff below.
      }
      if (!this.#running) {
        return;
      }
      await this.#sleep(backoffDelay(this.#attempt));
      this.#attempt += 1;
    }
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
