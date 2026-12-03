// SPDX-License-Identifier: AGPL-3.0-or-later

import type { QueryInvalidationScope } from "../api/query-client";
import type { WindowKind } from "./window-spec";

const WINDOW_BUS_CHANNEL = "soramux-window-bus";
const POST_MESSAGE_ENVELOPE_TAG = "soramux:window-bus-envelope";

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
    }
  | {
      readonly type: "inspector:send-prompt";
      readonly sessionId: string;
      readonly text: string;
      readonly clusterId: string;
      readonly sourceId: string;
    }
  | {
      readonly type: "inspector:ready";
      readonly sourceId: string;
    }
  | {
      readonly type: "inspector:navigate";
      readonly sessionId: string;
      readonly sourceId: string;
    }
  | {
      readonly type: "session:open";
      readonly sessionId: string;
      readonly clusterId: string;
      readonly sourceId: string;
    }
  | {
      readonly type: "locale:changed";
      readonly locale: string;
      readonly sourceId: string;
    };

export type WindowBusListener = (message: WindowBusMessage) => void;

export interface ChannelLike {
  postMessage(message: unknown): void;
  close(): void;
  onmessage: ((event: MessageEvent<unknown>) => unknown) | null;
}

export type ChannelFactory = (name: string) => ChannelLike;

interface PostMessageEnvelope {
  readonly tag: typeof POST_MESSAGE_ENVELOPE_TAG;
  readonly message: WindowBusMessage;
}

function createSourceId(): string {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return globalThis.crypto.randomUUID();
  }
  return `win-${Math.random().toString(36).slice(2)}`;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isWindowKind(value: unknown): value is WindowKind {
  return value === "main" || value === "settings" || value === "inspector";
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
      return isWindowKind(value.kind);
    case "inspector:send-prompt":
      return (
        typeof value.sessionId === "string" &&
        value.sessionId.length > 0 &&
        typeof value.text === "string" &&
        value.text.length > 0 &&
        typeof value.clusterId === "string"
      );
    case "inspector:ready":
      return true;
    case "inspector:navigate":
      return typeof value.sessionId === "string" && value.sessionId.length > 0;
    case "session:open":
      return (
        typeof value.sessionId === "string" &&
        value.sessionId.length > 0 &&
        typeof value.clusterId === "string"
      );
    case "locale:changed":
      return typeof value.locale === "string" && value.locale.length > 0;
    default:
      return false;
  }
}

export function isWindowBusEnvelope(value: unknown): value is PostMessageEnvelope {
  return (
    isRecord(value) && value.tag === POST_MESSAGE_ENVELOPE_TAG && isWindowBusMessage(value.message)
  );
}

function defaultChannelFactory(name: string): ChannelLike | undefined {
  if (typeof globalThis.BroadcastChannel !== "function") {
    return undefined;
  }
  return new globalThis.BroadcastChannel(name);
}

/**
 * Cross-window event bus. On Web this wraps `BroadcastChannel` (falling back to
 * same-origin `postMessage` when embedded without `BroadcastChannel`); native
 * desktop clients swap in an OS/IPC transport with the exact same typed messages.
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
        if (!isWindowBusMessage(event.data)) {
          return;
        }
        this.receiveExternal(event.data);
      };
    }
  }

  publish(message: WindowBusMessage): void {
    if (this.#channel !== undefined) {
      this.#channel.postMessage(message);
      return;
    }
    if (
      typeof globalThis.window !== "undefined" &&
      typeof globalThis.location !== "undefined" &&
      globalThis.window.parent !== globalThis.window
    ) {
      const envelope: PostMessageEnvelope = {
        tag: POST_MESSAGE_ENVELOPE_TAG,
        message,
      };
      globalThis.window.parent.postMessage(envelope, globalThis.location.origin);
    }
  }

  /**
   * Delivers a validated message received over a fallback bridge (such as
   * same-origin `postMessage` from an embedded `WindowPane` iframe) into local
   * subscribers, ignoring self-echoes.
   */
  receiveExternal(message: WindowBusMessage): void {
    if (message.sourceId === this.sourceId) {
      return;
    }
    for (const listener of this.#listeners) {
      listener(message);
    }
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

/**
 * Messages that are point-to-point commands between an iframe pane and its
 * embedding host rather than broadcast state. They must never travel over
 * `BroadcastChannel`: with the same session open in two tabs, both hosts would
 * act on the command (e.g. sending a commit prompt twice).
 *
 * - Child → host: `inspector:send-prompt`, `inspector:ready`.
 * - Host → child: `inspector:navigate`.
 */
export type DirectedWindowMessage = Extract<
  WindowBusMessage,
  { type: "inspector:send-prompt" | "inspector:ready" | "inspector:navigate" }
>;

type ParentBoundMessage = Extract<
  DirectedWindowMessage,
  { type: "inspector:send-prompt" | "inspector:ready" }
>;
type ChildBoundMessage = Extract<DirectedWindowMessage, { type: "inspector:navigate" }>;

export function isDirectedWindowMessage(
  message: WindowBusMessage,
): message is DirectedWindowMessage {
  return (
    message.type === "inspector:send-prompt" ||
    message.type === "inspector:ready" ||
    message.type === "inspector:navigate"
  );
}

/**
 * Posts a directed command point-to-point to this window's embedding parent
 * (same origin only). Returns false when the window is not embedded, so the
 * caller can surface that the action has no host to act on it.
 */
export function postToParentWindow(message: ParentBoundMessage): boolean {
  if (
    typeof globalThis.window === "undefined" ||
    typeof globalThis.location === "undefined" ||
    globalThis.window.parent === globalThis.window
  ) {
    return false;
  }
  const envelope: PostMessageEnvelope = { tag: POST_MESSAGE_ENVELOPE_TAG, message };
  globalThis.window.parent.postMessage(envelope, globalThis.location.origin);
  return true;
}

/**
 * Posts a directed command point-to-point to one embedded child frame (same
 * origin only). Returns false when the frame has no window yet.
 */
export function postToChildWindow(
  frame: Window | null | undefined,
  message: ChildBoundMessage,
): boolean {
  if (!frame || typeof globalThis.location === "undefined") {
    return false;
  }
  const envelope: PostMessageEnvelope = { tag: POST_MESSAGE_ENVELOPE_TAG, message };
  frame.postMessage(envelope, globalThis.location.origin);
  return true;
}

let sharedBus: WindowBus | undefined;

export function getWindowBus(): WindowBus {
  if (sharedBus === undefined) {
    sharedBus = new WindowBus();
  }
  return sharedBus;
}
