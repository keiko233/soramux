// SPDX-License-Identifier: AGPL-3.0-or-later

import { fromBinary } from "@bufbuild/protobuf";
import type { QueryClient } from "@tanstack/react-query";
import { DaemonEventSchema, type DaemonEvent } from "@soramux/proto-ts";
import { getActiveClusterId, isClusterQueryKey, subscribeActiveCluster } from "./cluster-selection";
import { EventHubBroker, type EventHubPortLike } from "./event-hub-core";
import { eventSessionId } from "./event-hub-filter";
import {
  EVENT_HUB_CHANNEL,
  EVENT_HUB_LEADER_LOCK,
  EVENT_HUB_STOP_GRACE_MS,
  EVENT_HUB_WORKER_NAME,
  isEventHubClientMessage,
  isEventHubRelayMessage,
  isEventHubServerMessage,
  shouldDeliverEvent,
  type EventHubClientMessage,
  type EventHubRelayMessage,
  type EventHubServerMessage,
  type EventHubSubscription,
} from "./event-hub-protocol";
import { patchQueryCache } from "./event-stream";
import { getEventHubTransport, readBearerToken } from "./transport";

export type EventHubListener = (event: DaemonEvent) => void;
export type EventHubResyncListener = () => void;
export type EventHubTransportMode = "shared-worker" | "broadcast-channel" | "direct";

export interface EventHubOptions {
  readonly queryClient?: QueryClient;
  readonly transportForCluster?: (
    clusterId: string,
    token: string,
  ) => ReturnType<typeof getEventHubTransport>;
  readonly sharedWorkerFactory?: () => SharedWorker | undefined;
  readonly channelFactory?: (name: string) => BroadcastChannel | undefined;
  readonly locks?: LockManager | undefined;
  readonly windowId?: string;
  readonly token?: () => string | undefined;
  readonly stopGraceMs?: number;
}

export interface EventHubHostHandles extends EventHubOptions {
  readonly queryClient?: QueryClient;
}

interface EventHubWindowState {
  readonly windowId: string;
  subscription: EventHubSubscription;
  readonly eventListeners: Set<EventHubListener>;
  readonly resyncListeners: Set<EventHubResyncListener>;
}

interface EventHubTransport {
  readonly mode: EventHubTransportMode;
  publish(message: EventHubClientMessage): void;
  close(): void;
}

function createId(prefix: string): string {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return `${prefix}-${globalThis.crypto.randomUUID()}`;
  }
  return `${prefix}-${Math.random().toString(36).slice(2)}`;
}

function normalizeSubscription(subscription: EventHubSubscription): EventHubSubscription {
  const sessionIds =
    subscription.sessionIds === undefined
      ? undefined
      : [...new Set(subscription.sessionIds.map((id) => id.trim()).filter((id) => id.length > 0))];
  return {
    ...(sessionIds === undefined ? {} : { sessionIds }),
    ...(subscription.includeAll === undefined ? {} : { includeAll: subscription.includeAll }),
  };
}

function parseDaemonEvent(payload: Uint8Array): DaemonEvent | undefined {
  try {
    return fromBinary(DaemonEventSchema, payload);
  } catch {
    return undefined;
  }
}

/**
 * Single-connection daemon event multiplexer for the whole browser origin.
 * Uses a `SharedWorker` when available, otherwise elects one BroadcastChannel
 * leader via `navigator.locks`, and finally falls back to a direct stream in
 * contexts that expose neither API. Every window keeps its own QueryClient
 * cache and subscription filter; the transport only carries encoded bytes and
 * resync signals.
 */
export class EventHubClient {
  readonly #queryClient: QueryClient | undefined;
  readonly #transportForCluster:
    ((clusterId: string, token: string) => ReturnType<typeof getEventHubTransport>) | undefined;
  readonly #sharedWorkerFactory: (() => SharedWorker | undefined) | undefined;
  readonly #channelFactory: ((name: string) => BroadcastChannel | undefined) | undefined;
  readonly #locks: LockManager | undefined;
  readonly #windowId: string;
  readonly #token: (() => string | undefined) | undefined;
  readonly #stopGraceMs: number;
  readonly #state: EventHubWindowState;
  readonly #tokenListeners = new Set<(token: string) => void>();
  #transport: EventHubTransport | undefined;
  #mode: EventHubTransportMode | undefined;
  #leaderBroker: EventHubBroker | undefined;
  #directBroker: EventHubBroker | undefined;
  #leaderAbort: AbortController | undefined;
  #lastSeqByCluster = new Map<string, bigint>();
  #currentTokenValue: string | undefined;
  readonly #seenEventKeys = new Set<string>();
  readonly #deferredPublish: EventHubClientMessage[] = [];
  #stopTimer: ReturnType<typeof setTimeout> | undefined;
  #unsubscribeCluster: (() => void) | undefined;
  #started = false;

  constructor(options: EventHubOptions = {}) {
    this.#queryClient = options.queryClient;
    this.#transportForCluster = options.transportForCluster;
    this.#sharedWorkerFactory = options.sharedWorkerFactory;
    this.#channelFactory = options.channelFactory;
    this.#locks = options.locks ?? globalThis.navigator?.locks;
    this.#windowId = options.windowId ?? createId("window");
    this.#token = options.token;
    this.#stopGraceMs = options.stopGraceMs ?? EVENT_HUB_STOP_GRACE_MS;
    this.#currentTokenValue = this.#optionalToken();
    this.#state = {
      windowId: this.#windowId,
      subscription: {},
      eventListeners: new Set(),
      resyncListeners: new Set(),
    };
  }

  get windowId(): string {
    return this.#windowId;
  }

  get mode(): EventHubTransportMode | undefined {
    return this.#mode;
  }

  /**
   * Called whenever a window receives or refreshes a bearer token (for
   * example over `WindowBridge` after a pop-out connects). The shared broker
   * then restarts `WatchEvents` with the new credential without exposing it
   * outside memory.
   */
  onToken(listener: (token: string) => void): () => void {
    this.#tokenListeners.add(listener);
    return () => {
      this.#tokenListeners.delete(listener);
    };
  }

  /** Attaches a listener and per-window filter to the shared stream. */
  subscribe(
    listener: EventHubListener,
    subscription: EventHubSubscription = {},
    onResync?: EventHubResyncListener,
  ): () => void {
    this.#ensureStarted();
    this.#cancelStop();
    this.#state.eventListeners.add(listener);
    if (onResync !== undefined) {
      this.#state.resyncListeners.add(onResync);
    }
    this.updateSubscription(subscription);
    return () => {
      this.#state.eventListeners.delete(listener);
      if (onResync !== undefined) {
        this.#state.resyncListeners.delete(onResync);
      }
      if (this.#state.eventListeners.size === 0 && this.#state.resyncListeners.size === 0) {
        this.#transport?.publish({ type: "hub:unsubscribe", windowId: this.#windowId });
        this.#scheduleStop();
      }
    };
  }

  /** Replaces this window's filter without dropping its port or cursor. */
  updateSubscription(subscription: EventHubSubscription): void {
    this.#ensureStarted();
    this.#state.subscription = normalizeSubscription(subscription);
    this.#transport?.publish({
      type: "hub:subscribe",
      windowId: this.#windowId,
      subscription: this.#state.subscription,
    });
  }

  /** Switches the shared stream to another cluster. */
  setCluster(clusterId: string): void {
    this.#ensureStarted();
    this.#currentTokenValue = this.#token?.() ?? readBearerToken();
    if (this.#currentTokenValue === undefined) {
      return;
    }
    this.#transport?.publish({
      type: "hub:cluster",
      windowId: this.#windowId,
      clusterId,
    });
  }

  /** Supplies a refreshed bearer token without logging or persisting it. */
  updateToken(token: string, clusterId = getActiveClusterId()): void {
    if (token.length === 0) {
      return;
    }
    this.#currentTokenValue = token;
    for (const listener of this.#tokenListeners) {
      listener(token);
    }
    this.#syncAuth(clusterId);
  }

  /** Requests a resync broadcast (for example after a reconnect). */
  requestResync(): void {
    this.#ensureStarted();
    if (this.#leaderBroker !== undefined) {
      this.#leaderBroker.dispatchResync(getActiveClusterId());
      return;
    }
    this.#transport?.publish({ type: "hub:resync-request", windowId: this.#windowId });
  }

  stop(): void {
    this.#started = false;
    this.#cancelStop();
    this.#unsubscribeCluster?.();
    this.#unsubscribeCluster = undefined;
    this.#transport?.close();
    this.#transport = undefined;
    this.#leaderAbort?.abort();
    this.#leaderAbort = undefined;
    this.#leaderBroker?.stop();
    this.#leaderBroker = undefined;
    this.#directBroker?.stop();
    this.#directBroker = undefined;
    this.#mode = undefined;
    this.#state.eventListeners.clear();
    this.#state.resyncListeners.clear();
  }

  #ensureStarted(): void {
    if (this.#started) {
      return;
    }
    this.#started = true;
    this.#unsubscribeCluster = subscribeActiveCluster(() => {
      if (this.#transport?.mode === "broadcast-channel") {
        this.#currentTokenValue = this.#token?.() ?? readBearerToken();
        this.#transport.publish({
          type: "hub:cluster",
          windowId: this.#windowId,
          clusterId: getActiveClusterId(),
        });
      }
      this.#syncAuth(getActiveClusterId());
    });
    this.#start();
  }

  #start(): void {
    const worker = this.#createSharedWorker();
    if (worker !== undefined) {
      this.#startSharedWorker(worker);
      return;
    }
    const channel = this.#createChannel();
    if (channel !== undefined) {
      this.#startBroadcastChannel(channel);
      return;
    }
    this.#startDirect();
  }

  #createSharedWorker(): SharedWorker | undefined {
    if (this.#sharedWorkerFactory !== undefined) {
      return this.#sharedWorkerFactory();
    }
    if (typeof globalThis.SharedWorker !== "function") {
      return undefined;
    }
    try {
      return new SharedWorker(new URL("./event-hub.worker.ts", import.meta.url), {
        type: "module",
        name: EVENT_HUB_WORKER_NAME,
      });
    } catch {
      return undefined;
    }
  }

  #createChannel(): BroadcastChannel | undefined {
    if (this.#channelFactory !== undefined) {
      return this.#channelFactory(EVENT_HUB_CHANNEL);
    }
    if (typeof globalThis.BroadcastChannel !== "function") {
      return undefined;
    }
    try {
      return new globalThis.BroadcastChannel(EVENT_HUB_CHANNEL);
    } catch {
      return undefined;
    }
  }

  #startSharedWorker(worker: SharedWorker): void {
    const port = worker.port;
    port.onmessage = (event) => {
      if (isEventHubServerMessage(event.data)) {
        this.#handleServerMessage(event.data);
      }
    };
    port.start();
    this.#mode = "shared-worker";
    this.#transport = {
      mode: "shared-worker",
      publish: (message) => port.postMessage(message),
      close: () => {
        port.postMessage({ type: "hub:unsubscribe", windowId: this.#windowId });
        port.close();
      },
    };
    this.#sendBootstrap();
  }

  #startBroadcastChannel(channel: BroadcastChannel): void {
    this.#mode = "broadcast-channel";
    channel.onmessage = (event) => {
      if (isEventHubServerMessage(event.data)) {
        if (this.#leaderBroker === undefined) {
          this.#handleServerMessage(event.data);
        }
      } else if (isEventHubClientMessage(event.data)) {
        const remoteWindowId = event.data.windowId;
        if (remoteWindowId === this.#windowId) {
          return;
        }
        const broker = this.#leaderBroker;
        if (broker !== undefined) {
          broker.attachRemote(remoteWindowId, (message) => channel.postMessage(message));
          broker.handleRemoteClientMessage(remoteWindowId, event.data);
        }
      } else if (isEventHubRelayMessage(event.data)) {
        this.#handleRelayMessage(event.data);
      }
    };
    this.#transport = {
      mode: "broadcast-channel",
      publish: (message) => {
        if (message.type === "hub:auth") {
          // Fallback auth stays inside every local broker instance; bearer
          // tokens never cross BroadcastChannel.
          if (this.#leaderBroker === undefined) {
            this.#deferredPublish.push(message);
            return;
          }
          this.#leaderBroker.setAuth(message.token, message.clusterId);
          return;
        }
        channel.postMessage(message);
        if (message.type === "hub:subscribe" && this.#leaderBroker !== undefined) {
          this.#leaderBroker.setLocalSubscription(message.subscription);
        } else if (message.type === "hub:cluster" && this.#leaderBroker !== undefined) {
          this.#leaderBroker.setCluster(message.clusterId);
        }
      },
      close: () => {
        channel.postMessage({ type: "hub:unsubscribe", windowId: this.#windowId });
        channel.close();
        this.#leaderBroker?.stop();
        this.#leaderBroker = undefined;
      },
    };
    channel.postMessage({ type: "relay:hello", windowId: this.#windowId });
    this.#acquireLeadership(channel);
  }

  #startDirect(): void {
    this.#mode = "direct";
    const broker = this.#createBroker(() => undefined);
    this.#directBroker = broker;
    const port: EventHubPortLike = {
      postMessage: () => undefined,
      onmessage: null,
    };
    broker.attach(port, this.#windowId, false);
    broker.setLocalState({
      subscription: this.#state.subscription,
      onEvent: (message) => this.#handleServerMessage(message),
      onResync: (clusterId) => this.#handleServerMessage({ type: "hub:resync", clusterId }),
    });
    this.#transport = {
      mode: "direct",
      publish: (message) => broker.handleClientMessage(this.#windowId, message),
      close: () => {
        broker.stop();
        this.#directBroker = undefined;
      },
    };
    this.#sendBootstrap();
  }

  #acquireLeadership(channel: BroadcastChannel): void {
    const locks = this.#locks;
    if (locks === undefined) {
      channel.onmessage = null;
      channel.close();
      this.#startDirect();
      return;
    }
    void locks
      .request(EVENT_HUB_LEADER_LOCK, { mode: "exclusive" }, () => {
        if (!this.#started) {
          return Promise.resolve();
        }
        const leaderAbort = new AbortController();
        this.#leaderAbort = leaderAbort;
        const broker = this.#createBroker((clusterId) => {
          channel.postMessage({ type: "hub:resync", clusterId } satisfies EventHubServerMessage);
          this.#handleServerMessage({ type: "hub:resync", clusterId });
        });
        for (const [clusterId, seq] of this.#lastSeqByCluster) {
          broker.setLastSeq(clusterId, seq);
        }
        this.#leaderBroker = broker;
        broker.attach(
          {
            postMessage: (message) => {
              channel.postMessage(message);
            },
            onmessage: null,
          },
          `broadcast:${this.#windowId}`,
          false,
        );
        broker.setLocalState({
          subscription: this.#state.subscription,
          onEvent: (message) => this.#handleServerMessage(message),
          onResync: (clusterId) => this.#handleServerMessage({ type: "hub:resync", clusterId }),
        });
        const token = this.#currentToken();
        if (token !== undefined) {
          broker.setAuth(token, getActiveClusterId());
        }
        for (const message of this.#deferredPublish.splice(0)) {
          this.#transport?.publish(message);
        }
        this.#sendBootstrap();
        channel.postMessage({
          type: "relay:leader-ready",
          leaderWindowId: this.#windowId,
          clusterId: getActiveClusterId(),
        } satisfies EventHubRelayMessage);
        const release = () => {
          leaderAbort.abort();
        };
        globalThis.addEventListener?.("pagehide", release, { once: true });
        globalThis.addEventListener?.("beforeunload", release, { once: true });
        return new Promise<void>((resolve) => {
          leaderAbort.signal.addEventListener("abort", () => resolve(), { once: true });
        });
      })
      .catch(() => {
        if (this.#mode === "broadcast-channel") {
          channel.onmessage = null;
          channel.close();
          this.#startDirect();
        }
      })
      .finally(() => {
        this.#leaderAbort = undefined;
        this.#leaderBroker?.stop();
        this.#leaderBroker = undefined;
      });
  }

  #createBroker(onResync: (clusterId: string) => void): EventHubBroker {
    const broker = new EventHubBroker({
      transportForCluster: this.#transportForCluster ?? getEventHubTransport,
      onResync,
    });
    broker.setStopGraceMs(this.#stopGraceMs);
    return broker;
  }

  #sendBootstrap(): void {
    this.#syncAuth(getActiveClusterId());
    this.#transport?.publish({
      type: "hub:subscribe",
      windowId: this.#windowId,
      subscription: this.#state.subscription,
    });
  }

  #syncAuth(clusterId: string): void {
    const token = this.#currentToken();
    if (token === undefined) {
      return;
    }
    this.#transport?.publish({
      type: "hub:auth",
      windowId: this.#windowId,
      token,
      clusterId,
    });
  }

  #handleServerMessage(message: EventHubServerMessage): void {
    switch (message.type) {
      case "hub:event": {
        if (message.clusterId !== getActiveClusterId()) {
          return;
        }
        const event = parseDaemonEvent(message.payload);
        if (event === undefined) {
          return;
        }
        const previousSeq = this.#lastSeqByCluster.get(message.clusterId) ?? 0n;
        if (event.seq > previousSeq) {
          this.#lastSeqByCluster.set(message.clusterId, event.seq);
        }
        const eventKey = `${message.clusterId}:${event.seq.toString()}`;
        if (this.#seenEventKeys.has(eventKey)) {
          return;
        }
        const sessionId = message.sessionId ?? eventSessionId(event);
        if (
          !shouldDeliverEvent(
            { windowId: this.#windowId, subscription: this.#state.subscription },
            sessionId,
          )
        ) {
          return;
        }
        this.#seenEventKeys.add(eventKey);
        if (this.#seenEventKeys.size > 2_000) {
          this.#seenEventKeys.clear();
          this.#seenEventKeys.add(eventKey);
        }
        if (this.#queryClient !== undefined) {
          patchQueryCache(this.#queryClient, event, message.clusterId);
        }
        for (const listener of this.#state.eventListeners) {
          listener(event);
        }
        break;
      }
      case "hub:resync": {
        if (message.clusterId !== getActiveClusterId()) {
          return;
        }
        if (this.#queryClient !== undefined) {
          void this.#queryClient.invalidateQueries({
            predicate: (query) => isClusterQueryKey(query.queryKey, message.clusterId),
          });
        }
        for (const listener of this.#state.resyncListeners) {
          listener();
        }
        break;
      }
      case "hub:ready":
      case "hub:pong":
        break;
    }
  }

  #handleRelayMessage(message: EventHubRelayMessage): void {
    if (message.type === "relay:leader-ready") {
      this.#sendBootstrap();
    }
  }

  #scheduleStop(): void {
    if (this.#stopTimer !== undefined) {
      clearTimeout(this.#stopTimer);
    }
    this.#stopTimer = setTimeout(() => {
      this.#stopTimer = undefined;
      if (this.#state.eventListeners.size === 0 && this.#state.resyncListeners.size === 0) {
        this.stop();
      }
    }, this.#stopGraceMs);
  }

  #cancelStop(): void {
    if (this.#stopTimer !== undefined) {
      clearTimeout(this.#stopTimer);
      this.#stopTimer = undefined;
    }
  }

  #currentToken(): string | undefined {
    return this.#currentTokenValue ?? this.#optionalToken();
  }

  #optionalToken(): string | undefined {
    return this.#token?.() ?? readBearerToken();
  }
}

let sharedHub: EventHubClient | undefined;

/** Returns the one EventHub client shared by this browsing context. */
export function getEventHub(): EventHubClient {
  if (sharedHub === undefined) {
    sharedHub = new EventHubClient();
  }
  return sharedHub;
}

/**
 * Configures the shared client with the active window's QueryClient and
 * transport overrides. Called by `useWindowLifecycle` before subscribing.
 */
export function configureEventHub(handles: EventHubHostHandles): EventHubClient {
  if (sharedHub === undefined) {
    sharedHub = new EventHubClient(handles);
  }
  return sharedHub;
}

/** Test-only reset of the shared EventHub instance. */
export function resetEventHubForTest(): void {
  sharedHub?.stop();
  sharedHub = undefined;
}
