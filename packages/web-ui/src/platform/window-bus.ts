// SPDX-License-Identifier: AGPL-3.0-or-later

import type { QueryInvalidationScope } from "../api/query-client";
import type { WindowKind } from "./window-spec";

const WINDOW_BUS_CHANNEL = "soramux-window-bus";

export type WindowBusMessage =
  | {
      readonly type: "cluster:changed";
      readonly clusterId: string;
      readonly sourceId: string;
    }
  | {
      readonly type: "queries:invalidate";
      readonly scope: QueryInvalidationScope;
      readonly clusterId: string;
      readonly sourceId: string;
    }
  | {
      readonly type: "window:close";
      readonly kind: WindowKind;
      readonly sourceId: string;
    };

export type WindowBusListener = (message: WindowBusMessage) => void;

export interface ChannelLike {
  postMessage(message: unknown): void;
  close(): void;
  onmessage: ((event: MessageEvent<unknown>) => unknown) | null;
}

export type ChannelFactory = (name: string) => ChannelLike;

function createSourceId(): string {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return globalThis.crypto.randomUUID();
  }
  return `win-${Math.random().toString(36).slice(2)}`;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isWindowBusMessage(value: unknown): value is WindowBusMessage {
  if (!isRecord(value) || typeof value.type !== "string" || typeof value.sourceId !== "string") {
    return false;
  }
  switch (value.type) {
    case "cluster:changed":
      return typeof value.clusterId === "string";
    case "queries:invalidate":
      return typeof value.scope === "string" && typeof value.clusterId === "string";
    case "window:close":
      return value.kind === "main" || value.kind === "settings";
    default:
      return false;
  }
}

function defaultChannelFactory(name: string): ChannelLike | undefined {
  if (typeof globalThis.BroadcastChannel !== "function") {
    return undefined;
  }
  return new globalThis.BroadcastChannel(name);
}

/**
 * Cross-window event bus. On Web this wraps `BroadcastChannel`; native desktop
 * clients swap in an OS/IPC transport with the exact same typed messages.
 */
export class WindowBus {
  readonly sourceId: string;
  readonly #channel: ChannelLike | undefined;
  readonly #listeners = new Set<WindowBusListener>();

  constructor(factory?: ChannelFactory, sourceId = createSourceId()) {
    this.sourceId = sourceId;
    this.#channel = factory
      ? factory(WINDOW_BUS_CHANNEL)
      : defaultChannelFactory(WINDOW_BUS_CHANNEL);
    if (this.#channel !== undefined) {
      this.#channel.onmessage = (event) => {
        if (!isWindowBusMessage(event.data) || event.data.sourceId === this.sourceId) {
          return;
        }
        for (const listener of this.#listeners) {
          listener(event.data);
        }
      };
    }
  }

  publish(message: WindowBusMessage): void {
    this.#channel?.postMessage(message);
  }

  subscribe(listener: WindowBusListener): () => void {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  }

  close(): void {
    this.#listeners.clear();
    if (this.#channel !== undefined) {
      this.#channel.onmessage = null;
      this.#channel.close();
    }
  }
}

let sharedBus: WindowBus | undefined;

export function getWindowBus(): WindowBus {
  if (sharedBus === undefined) {
    sharedBus = new WindowBus();
  }
  return sharedBus;
}
