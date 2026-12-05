// SPDX-License-Identifier: AGPL-3.0-or-later

import { Code, ConnectError, createClient, type Transport } from "@connectrpc/connect";
import { toBinary } from "@bufbuild/protobuf";
import {
  ClusterService,
  DaemonEventSchema,
  SessionService,
  type DaemonEvent,
} from "@soramux/proto-ts";
import { backoffDelay } from "./backoff";
import { eventSessionId } from "./event-hub-filter";
import {
  EVENT_HUB_PROTOCOL_VERSION,
  EVENT_HUB_STOP_GRACE_MS,
  isEventHubClientMessage,
  shouldDeliverEvent,
  type EventHubClientMessage,
  type EventHubServerMessage,
  type EventHubSubscription,
  type EventHubSubscriptionState,
} from "./event-hub-protocol";

export interface EventHubPortLike {
  postMessage(message: unknown): void;
  close?(): void;
  onmessage: ((event: { readonly data: unknown }) => void) | null;
}

export interface EventHubLocalState {
  readonly subscription: EventHubSubscription;
  readonly onEvent: (message: EventHubServerMessage, sessionId: string | undefined) => void;
  readonly onResync: (clusterId: string) => void;
}

export interface EventHubBrokerOptions {
  /** Resolves an authenticated transport for a cluster at stream-start time. */
  readonly transportForCluster: (clusterId: string, token: string) => Transport;
  /** Called when a stream cursor falls out of range so clients can resnapshot. */
  readonly onResync?: (clusterId: string) => void;
  /** Called once `2000 ms` after the last attached port detached. */
  readonly onIdleStop?: () => void;
}

interface ConnectedPort {
  readonly port: EventHubPortLike;
  windowId: string;
  subscription: EventHubSubscriptionState["subscription"];
}

interface RelayPeers {
  readonly port: EventHubPortLike;
  readonly followers: Set<string>;
}

/**
 * Owns one `WatchEvents` stream per active cluster and fans encoded
 * `DaemonEvent` bytes to subscribed ports. The same class runs inside the
 * `SharedWorker` and inside the elected BroadcastChannel leader so primary and
 * fallback modes share reconnect, filtering, and resync semantics.
 */
export class EventHubBroker {
  readonly #transportForCluster: (clusterId: string, token: string) => Transport;
  readonly #onResync: ((clusterId: string) => void) | undefined;
  readonly #onIdleStop: (() => void) | undefined;
  readonly #ports = new Map<string, ConnectedPort>();
  #relay: RelayPeers | undefined;
  readonly #lastSeqByCluster = new Map<string, bigint>();
  #authToken: string | undefined;
  #clusterId: string | undefined;
  #attempt = 0;
  #controller: AbortController | undefined;
  #running = false;
  #stopped = false;
  #stopTimer: ReturnType<typeof setTimeout> | undefined;
  #stopGraceMs: number;
  #local: EventHubLocalState | undefined;
  #pendingLocalSubscription: EventHubSubscription | undefined;

  constructor(options: EventHubBrokerOptions) {
    this.#transportForCluster = options.transportForCluster;
    this.#onResync = options.onResync;
    this.#onIdleStop = options.onIdleStop;
    this.#stopGraceMs = EVENT_HUB_STOP_GRACE_MS;
  }

  get clusterId(): string | undefined {
    return this.#clusterId;
  }

  get lastSeq(): bigint {
    const clusterId = this.#clusterId;
    return clusterId === undefined ? 0n : (this.#lastSeqByCluster.get(clusterId) ?? 0n);
  }

  get portCount(): number {
    return this.#ports.size + (this.#relay?.followers.size ?? 0);
  }

  hasPort(windowId: string): boolean {
    return this.#ports.has(windowId) || (this.#relay?.followers.has(windowId) ?? false);
  }

  /**
   * Registers one BroadcastChannel relay. Followers are tracked separately
   * from message ports so one follower's unsubscribe cannot detach the shared
   * channel; filtering stays local in each follower.
   */
  attachRemote(windowId: string, postMessage: (message: EventHubServerMessage) => void): void {
    this.#cancelStop();
    const relay = this.#relay;
    if (relay === undefined) {
      this.#relay = {
        port: { postMessage, onmessage: null },
        followers: new Set([windowId]),
      };
    } else {
      relay.followers.add(windowId);
    }
  }

  setStopGraceMs(ms: number): void {
    this.#stopGraceMs = ms;
  }

  setLocalState(local: EventHubLocalState): void {
    this.#local = {
      ...local,
      subscription: this.#pendingLocalSubscription ?? local.subscription,
    };
    this.#pendingLocalSubscription = undefined;
  }

  setLocalSubscription(subscription: EventHubSubscriptionState["subscription"]): void {
    if (this.#local !== undefined) {
      this.#local = { ...this.#local, subscription };
    } else {
      this.#pendingLocalSubscription = subscription;
    }
  }

  setAuth(token: string, clusterId: string): void {
    this.#authToken = token;
    if (clusterId !== this.#clusterId) {
      this.#restartForCluster(clusterId);
    } else {
      this.#ensureRunning();
    }
  }

  attach(port: EventHubPortLike, windowId: string, receiveMessages = true): void {
    if (this.#stopped) {
      return;
    }
    this.#cancelStop();
    const connected: ConnectedPort = {
      port,
      windowId,
      subscription: {},
    };
    this.#ports.set(windowId, connected);
    port.onmessage = receiveMessages
      ? (event) => {
          this.#handleConnectedMessage(connected, event.data, connected.windowId);
        }
      : null;
    this.#post(port, { type: "hub:ready", protocolVersion: EVENT_HUB_PROTOCOL_VERSION });
    this.#ensureRunning();
  }

  detach(windowId: string): void {
    if (this.#relay?.followers.delete(windowId) === true) {
      if (this.#relay.followers.size === 0) {
        this.#relay = undefined;
      }
      if (this.#ports.size === 0) {
        this.#scheduleStop();
      }
      return;
    }
    const connected = this.#ports.get(windowId);
    if (connected === undefined) {
      return;
    }
    connected.port.onmessage = null;
    this.#ports.delete(windowId);
    if (this.#ports.size === 0) {
      this.#scheduleStop();
    }
  }

  bindWindowId(windowId: string, nextWindowId: string): void {
    const connected = this.#ports.get(windowId);
    if (connected === undefined || windowId === nextWindowId) {
      return;
    }
    this.#ports.delete(windowId);
    connected.windowId = nextWindowId;
    this.#ports.set(nextWindowId, connected);
  }

  stop(): void {
    this.#cancelStop();
    this.#controller?.abort();
    this.#controller = undefined;
    this.#running = false;
    this.#attempt = 0;
    this.#stopped = true;
    this.#relay = undefined;
    for (const connected of this.#ports.values()) {
      connected.port.onmessage = null;
    }
    this.#ports.clear();
  }

  dispatchEvent(clusterId: string, event: DaemonEvent): void {
    if (clusterId !== this.#clusterId) {
      return;
    }
    const lastSeq = this.#lastSeqByCluster.get(clusterId) ?? 0n;
    if (event.seq <= lastSeq) {
      return;
    }
    this.#lastSeqByCluster.set(clusterId, event.seq);
    this.#attempt = 0;
    const payload = toBinary(DaemonEventSchema, event);
    const sessionId = eventSessionId(event);
    const message: EventHubServerMessage =
      sessionId === undefined
        ? { type: "hub:event", clusterId, payload }
        : { type: "hub:event", clusterId, payload, sessionId };
    for (const connected of this.#ports.values()) {
      if (
        shouldDeliverEvent(
          { windowId: connected.windowId, subscription: connected.subscription },
          sessionId,
        )
      ) {
        this.#post(connected.port, message);
      }
    }
    if (this.#relay !== undefined) {
      this.#post(this.#relay.port, message);
    }
    if (
      this.#local !== undefined &&
      shouldDeliverEvent({ windowId: "local", subscription: this.#local.subscription }, sessionId)
    ) {
      this.#local.onEvent(message, sessionId);
    }
  }

  dispatchResync(clusterId: string, windowId?: string): void {
    for (const connected of this.#ports.values()) {
      if (windowId === undefined || connected.windowId === windowId) {
        this.#post(connected.port, {
          type: "hub:resync",
          clusterId,
          ...(windowId === undefined ? {} : { windowId }),
        });
      }
    }
    if (windowId === undefined && this.#relay !== undefined) {
      this.#post(this.#relay.port, {
        type: "hub:resync",
        clusterId,
      });
    }
    if (windowId === undefined) {
      this.#local?.onResync(clusterId);
    }
  }

  handleClientMessage(windowId: string, data: unknown): void {
    this.#handleConnectedMessage(this.#ports.get(windowId), data, windowId);
  }

  /**
   * Handles a message sent by a BroadcastChannel follower. Followers receive
   * every event and apply their own subscription filters, so only auth,
   * cluster, resync and liveness messages need leader-side handling.
   */
  handleRemoteClientMessage(windowId: string, data: unknown): void {
    if (!isEventHubClientMessage(data)) {
      return;
    }
    this.#cancelStop();
    if (this.#relay !== undefined) {
      this.#relay.followers.add(windowId);
    }
    switch (data.type) {
      case "hub:auth":
        this.#authToken = data.token;
        if (data.clusterId !== this.#clusterId) {
          this.#restartForCluster(data.clusterId);
        } else {
          this.#ensureRunning();
        }
        break;
      case "hub:cluster":
        if (data.clusterId !== this.#clusterId) {
          this.#restartForCluster(data.clusterId);
        }
        break;
      case "hub:unsubscribe":
        this.detach(data.windowId);
        break;
      case "hub:resync-request":
        if (this.#clusterId !== undefined) {
          this.dispatchResync(this.#clusterId);
        }
        break;
      case "hub:ping":
        if (this.#relay !== undefined) {
          this.#post(this.#relay.port, {
            type: "hub:pong",
            windowId: data.windowId,
            nonce: data.nonce,
          });
        }
        break;
      case "hub:subscribe":
        // Filtering is per receiving window; the leader only fans out bytes.
        break;
    }
  }

  /** Seeds the reconnect cursor after a leader handover. */
  setLastSeq(clusterId: string, seq: bigint): void {
    const current = this.#lastSeqByCluster.get(clusterId) ?? 0n;
    if (seq > current) {
      this.#lastSeqByCluster.set(clusterId, seq);
    }
  }

  setCluster(clusterId: string): void {
    if (clusterId !== this.#clusterId) {
      this.#restartForCluster(clusterId);
    }
  }

  #handleConnectedMessage(
    connected: ConnectedPort | undefined,
    data: unknown,
    senderWindowId: string,
  ): void {
    if (connected === undefined || !isEventHubClientMessage(data)) {
      return;
    }
    this.#handleClientMessage(connected, data, senderWindowId);
  }

  #handleClientMessage(
    connected: ConnectedPort,
    message: EventHubClientMessage,
    senderWindowId: string,
  ): void {
    switch (message.type) {
      case "hub:auth":
        this.bindWindowId(connected.windowId, senderWindowId);
        this.#authToken = message.token;
        if (message.clusterId !== this.#clusterId) {
          this.#restartForCluster(message.clusterId);
        } else {
          this.#ensureRunning();
        }
        break;
      case "hub:cluster":
        this.bindWindowId(connected.windowId, senderWindowId);
        if (message.clusterId !== this.#clusterId) {
          this.#restartForCluster(message.clusterId);
        }
        break;
      case "hub:subscribe": {
        this.bindWindowId(connected.windowId, senderWindowId);
        connected.subscription = message.subscription;
        break;
      }
      case "hub:unsubscribe":
        this.detach(connected.windowId);
        break;
      case "hub:resync-request":
        if (this.#clusterId !== undefined) {
          this.dispatchResync(this.#clusterId);
        }
        break;
      case "hub:ping": {
        this.#post(connected.port, {
          type: "hub:pong",
          windowId: connected.windowId,
          nonce: message.nonce,
        });
        break;
      }
    }
  }

  #restartForCluster(nextClusterId: string): void {
    this.#clusterId = nextClusterId;
    this.#attempt = 0;
    this.#controller?.abort();
    this.#controller = undefined;
    this.#running = false;
    this.#ensureRunning();
  }

  #ensureRunning(): void {
    if (this.#authToken === undefined || this.#clusterId === undefined || this.#running) {
      return;
    }
    this.#running = true;
    void this.#run();
  }

  async #run(): Promise<void> {
    while (this.#running && !this.#stopped) {
      const clusterId = this.#clusterId;
      const token = this.#authToken;
      if (clusterId === undefined || token === undefined) {
        this.#running = false;
        return;
      }
      const transport = this.#transportForCluster(clusterId, token);
      const client = createClient(SessionService, transport);
      const clusterClient = createClient(ClusterService, transport);
      this.#controller = new AbortController();
      const signal = this.#controller.signal;
      try {
        const stream = client.watchEvents(
          { afterSeq: this.#lastSeqByCluster.get(clusterId) ?? 0n, sessionIds: [] },
          { signal },
        );
        for await (const event of stream) {
          if (clusterId !== this.#clusterId || !this.#running) {
            return;
          }
          this.dispatchEvent(clusterId, event);
        }
      } catch (error) {
        if (ConnectError.from(error).code === Code.OutOfRange) {
          try {
            const info = await clusterClient.getClusterInfo({}, { signal });
            this.#lastSeqByCluster.set(clusterId, info.latestEventSeq);
          } catch {
            this.#lastSeqByCluster.set(clusterId, 0n);
          }
          this.dispatchResync(clusterId);
          this.#onResync?.(clusterId);
          if (!this.#running || clusterId !== this.#clusterId) {
            return;
          }
          await this.#sleep(backoffDelay(this.#attempt));
          this.#attempt += 1;
          continue;
        }
        if (!this.#running) {
          return;
        }
      }
      if (!this.#running || clusterId !== this.#clusterId) {
        return;
      }
      await this.#sleep(backoffDelay(this.#attempt));
      this.#attempt += 1;
    }
  }

  #sleep(ms: number): Promise<void> {
    return new Promise((resolve) => {
      const timer = setTimeout(resolve, ms);
      this.#controller?.signal.addEventListener(
        "abort",
        () => {
          clearTimeout(timer);
          resolve();
        },
        { once: true },
      );
    });
  }

  #scheduleStop(): void {
    this.#cancelStop();
    this.#stopTimer = setTimeout(() => {
      this.#stopTimer = undefined;
      if (this.#ports.size === 0 && (this.#relay?.followers.size ?? 0) === 0) {
        this.#onIdleStop?.();
        this.#suspend();
      }
    }, this.#stopGraceMs);
  }

  #suspend(): void {
    this.#controller?.abort();
    this.#controller = undefined;
    this.#running = false;
    this.#attempt = 0;
  }

  #cancelStop(): void {
    if (this.#stopTimer !== undefined) {
      clearTimeout(this.#stopTimer);
      this.#stopTimer = undefined;
    }
  }

  #post(port: EventHubPortLike, message: EventHubServerMessage): void {
    try {
      port.postMessage(message);
    } catch {
      port.onmessage = null;
    }
  }
}
