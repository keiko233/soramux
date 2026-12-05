// SPDX-License-Identifier: AGPL-3.0-or-later

/**
 * Wire protocol shared by `event-hub.ts`, the `SharedWorker`, and the
 * BroadcastChannel leader-election fallback. Daemon events travel as
 * protobuf `toBinary` bytes so they are decoded once per interested window
 * instead of once per broadcast subscriber.
 */

export const EVENT_HUB_WORKER_NAME = "soramux-event-hub";
export const EVENT_HUB_CHANNEL = "soramux-event-hub-v1";
export const EVENT_HUB_LEADER_LOCK = "soramux:event-hub-leader";
export const EVENT_HUB_STOP_GRACE_MS = 2_000;
export const EVENT_HUB_PROTOCOL_VERSION = 1;

export interface EventHubSubscription {
  readonly sessionIds?: readonly string[];
  readonly includeAll?: boolean;
}

export type EventHubClientMessage =
  | {
      readonly type: "hub:auth";
      readonly windowId: string;
      readonly token: string;
      readonly clusterId: string;
    }
  | {
      readonly type: "hub:subscribe";
      readonly windowId: string;
      readonly subscription: EventHubSubscription;
    }
  | {
      readonly type: "hub:cluster";
      readonly windowId: string;
      readonly clusterId: string;
    }
  | {
      readonly type: "hub:unsubscribe";
      readonly windowId: string;
    }
  | {
      readonly type: "hub:resync-request";
      readonly windowId: string;
    }
  | {
      readonly type: "hub:ping";
      readonly windowId: string;
      readonly nonce: number;
    };

export type EventHubServerMessage =
  | {
      readonly type: "hub:ready";
      readonly protocolVersion: number;
    }
  | {
      readonly type: "hub:event";
      readonly clusterId: string;
      readonly payload: Uint8Array;
      readonly sessionId?: string;
    }
  | {
      readonly type: "hub:resync";
      readonly clusterId: string;
      readonly windowId?: string;
    }
  | {
      readonly type: "hub:pong";
      readonly windowId: string;
      readonly nonce: number;
    };

export type EventHubRelayMessage =
  | {
      readonly type: "relay:hello";
      readonly windowId: string;
    }
  | {
      readonly type: "relay:leader-ready";
      readonly leaderWindowId: string;
      readonly clusterId: string;
    };

export interface EventHubSubscriptionState {
  readonly windowId: string;
  readonly subscription: EventHubSubscription;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isEventHubSubscription(value: unknown): value is EventHubSubscription {
  if (!isRecord(value)) {
    return false;
  }
  const sessionIds = value["sessionIds"];
  const includeAll = value["includeAll"];
  if (
    sessionIds !== undefined &&
    (!Array.isArray(sessionIds) ||
      !sessionIds.every((item) => typeof item === "string" && item.length > 0))
  ) {
    return false;
  }
  return includeAll === undefined || typeof includeAll === "boolean";
}

export function isEventHubClientMessage(value: unknown): value is EventHubClientMessage {
  if (!isRecord(value) || typeof value["type"] !== "string") {
    return false;
  }
  switch (value["type"]) {
    case "hub:auth":
      return (
        typeof value["windowId"] === "string" &&
        value["windowId"].length > 0 &&
        typeof value["token"] === "string" &&
        typeof value["clusterId"] === "string" &&
        value["clusterId"].length > 0
      );
    case "hub:subscribe":
      return (
        typeof value["windowId"] === "string" &&
        value["windowId"].length > 0 &&
        isEventHubSubscription(value["subscription"])
      );
    case "hub:cluster":
      return (
        typeof value["windowId"] === "string" &&
        value["windowId"].length > 0 &&
        typeof value["clusterId"] === "string" &&
        value["clusterId"].length > 0
      );
    case "hub:unsubscribe":
    case "hub:resync-request":
      return typeof value["windowId"] === "string" && value["windowId"].length > 0;
    case "hub:ping":
      return (
        typeof value["windowId"] === "string" &&
        value["windowId"].length > 0 &&
        typeof value["nonce"] === "number"
      );
    default:
      return false;
  }
}

export function isEventHubServerMessage(value: unknown): value is EventHubServerMessage {
  if (!isRecord(value) || typeof value["type"] !== "string") {
    return false;
  }
  switch (value["type"]) {
    case "hub:ready":
      return typeof value["protocolVersion"] === "number";
    case "hub:event":
      return (
        typeof value["clusterId"] === "string" &&
        value["clusterId"].length > 0 &&
        value["payload"] instanceof Uint8Array &&
        (value["sessionId"] === undefined || typeof value["sessionId"] === "string")
      );
    case "hub:resync":
      return typeof value["clusterId"] === "string" && value["clusterId"].length > 0;
    case "hub:pong":
      return (
        typeof value["windowId"] === "string" &&
        value["windowId"].length > 0 &&
        typeof value["nonce"] === "number"
      );
    default:
      return false;
  }
}

export function isEventHubRelayMessage(value: unknown): value is EventHubRelayMessage {
  if (!isRecord(value) || typeof value["type"] !== "string") {
    return false;
  }
  switch (value["type"]) {
    case "relay:hello":
      return typeof value["windowId"] === "string" && value["windowId"].length > 0;
    case "relay:leader-ready":
      return (
        typeof value["leaderWindowId"] === "string" &&
        value["leaderWindowId"].length > 0 &&
        typeof value["clusterId"] === "string" &&
        value["clusterId"].length > 0
      );
    default:
      return false;
  }
}

/**
 * Per-window filtering. Cluster-scoped events (no session id) reach every
 * subscriber. A window with no explicit session filter receives all sessions;
 * `sessionIds` narrows it, while a non-empty id outside the list is dropped.
 */
export function shouldDeliverEvent(
  subscription: EventHubSubscriptionState | undefined,
  sessionId: string | undefined,
): boolean {
  if (subscription === undefined) {
    return false;
  }
  if (subscription.subscription.includeAll === true) {
    return true;
  }
  if (sessionId === undefined) {
    return true;
  }
  if (sessionId.length === 0) {
    return false;
  }
  const sessionIds = subscription.subscription.sessionIds;
  return sessionIds === undefined || sessionIds.includes(sessionId);
}
